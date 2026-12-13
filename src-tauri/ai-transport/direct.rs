use crate::model::{self, AiFallbackConfig, Mode};
use lru::LruCache;
use serde_json::{json, Value};
use std::{
    fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime},
};

type Key = (String, model::AiContext, Mode);
struct Session {
    path: PathBuf,
    stamp: (SystemTime, u64),
    config: AiFallbackConfig,
    cache: Mutex<LruCache<Key, String>>,
}
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}
impl Session {
    fn load(path: &Path) -> Option<Arc<Self>> {
        static CURRENT: Mutex<Option<Arc<Session>>> = Mutex::new(None);
        let mut current = CURRENT.lock().ok()?;
        let stamp = stamp(path)?;
        if let Some(s) = current
            .as_ref()
            .filter(|s| s.path == path && s.stamp == stamp)
        {
            return Some(s.clone());
        }
        *current = None;
        if stamp.1 > 1024 * 1024 {
            return None;
        }
        let config: AiFallbackConfig = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        config.validate().ok()?;
        if !config.enabled {
            return None;
        }
        let session = Arc::new(Self {
            path: path.into(),
            stamp,
            config,
            cache: Mutex::new(LruCache::new(NonZeroUsize::new(128)?)),
        });
        *current = Some(session.clone());
        Some(session)
    }
    fn fetch(&self, input: &Key) -> Option<String> {
        if stamp(&self.path)? != self.stamp {
            return None;
        }
        let text = model::request(&self.config, &input.0, Some(&input.1), input.2).ok()?;
        if stamp(&self.path)? != self.stamp {
            return None;
        }
        self.cache.lock().ok()?.put(input.clone(), text.clone());
        Some(text)
    }
}
struct Job {
    session: Arc<Session>,
    input: Key,
    due: Instant,
}
impl Job {
    fn matches(&self, s: &Arc<Session>, input: &Key) -> bool {
        Arc::ptr_eq(&self.session, s) && &self.input == input
    }
}
#[derive(Default)]
struct Queue {
    next: Option<Job>,
    running: Option<Job>,
}
static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    next: None,
    running: None,
});
static WAKE: Condvar = Condvar::new();

fn worker() {
    let mut q = QUEUE.lock().unwrap();
    loop {
        let Some(job) = &q.next else {
            q = WAKE.wait(q).unwrap();
            continue;
        };
        if let Some(delay) = job.due.checked_duration_since(Instant::now()) {
            q = WAKE.wait_timeout(q, delay).unwrap().0;
            continue;
        }
        let s = job.session.clone();
        let input = job.input.clone();
        q.running = q.next.take();
        drop(q);
        if !s.cache.lock().unwrap().contains(&input) {
            let _ = s.fetch(&input);
        }
        q = QUEUE.lock().unwrap();
        q.running = None;
    }
}

pub fn query(path: &Path, route: &str, input: &str, context: model::AiContext) -> Option<Value> {
    if !model::valid_input(input) || !matches!(route, "rewrite" | "async_query") {
        return None;
    }
    let s = Session::load(path)?;
    let automatic = route == "async_query";
    if automatic && (!s.config.auto_long_sentence || input.len() < s.config.auto_min_length) {
        return None;
    }
    let mode = if automatic { Mode::Auto } else { Mode::Rewrite };
    let key = (input.to_owned(), context, mode);
    let input = &key;
    let ready = |text: String| json!({"status":"ready","candidate":text});
    let mut q = QUEUE.lock().ok()?;
    if q.next
        .as_ref()
        .is_some_and(|j| !j.matches(&s, input) || !automatic)
    {
        q.next = None;
    }
    if let Some(text) = s.cache.lock().ok()?.get(input).cloned() {
        return Some(ready(text));
    }
    if !automatic {
        drop(q);
        return s.fetch(input).map(ready);
    }
    static STARTED: OnceLock<bool> = OnceLock::new();
    if !*STARTED.get_or_init(|| {
        thread::Builder::new()
            .name("qiwo-ai".into())
            .spawn(worker)
            .is_ok()
    }) {
        return None;
    }
    if q.next.is_none() && !q.running.as_ref().is_some_and(|j| j.matches(&s, input)) {
        let due = Instant::now() + Duration::from_millis(s.config.auto_debounce_ms);
        q.next = Some(Job {
            session: s,
            input: key,
            due,
        });
        WAKE.notify_one();
    }
    Some(json!({"status":"pending"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn context_is_optional_bounded_and_part_of_identity() {
        use model::AiContext;
        for raw in [None, Some("{"), Some(r#"{"candidates":123}"#)] {
            assert!(AiContext::parse(raw) == AiContext::default());
        }
        let raw = json!({"preedit":"音".repeat(400),"candidates":["你\n好","你好","", "拟好","字".repeat(140),"溢出"]});
        let ctx = AiContext::parse(Some(&raw.to_string()));
        assert_eq!(ctx.preedit.as_ref().unwrap().chars().count(), 384);
        assert_eq!(ctx.candidates, ["你好", "拟好", &"字".repeat(128)]);
        let mut cache = LruCache::<Key, _>::new(NonZeroUsize::new(128).unwrap());
        cache.put(("nihao".into(), ctx.clone(), Mode::Rewrite), 1);
        let mut changed = ctx.clone();
        changed.candidates.reverse();
        assert!(!cache.contains(&("nihao".into(), changed, Mode::Rewrite)));
        assert_eq!(cache.get(&("nihao".into(), ctx, Mode::Rewrite)), Some(&1));
    }

    #[test]
    fn rejects_chat_and_overlong_output() {
        use model::sanitize_ai_candidate as clean;
        for raw in [
            "<think>你好",
            "Hello",
            "Hi all",
            "请问",
            "抱歉",
            "不知道",
            "好好好好好好",
            "好123456789",
        ] {
            assert!(clean(raw, "nihao").is_none());
        }
        assert_eq!(
            clean("<think>分析\n</think>**“你好？”**。", "nihao").as_deref(),
            Some("你好？")
        );
        assert_eq!(clean("useState", "`useState`").as_deref(), Some("useState"));
        assert!(clean("好好", "a---").is_none());
        assert!(clean(&"好".repeat(257), &"a".repeat(256)).is_none());
    }

    #[test]
    fn validation_and_cleaning() {
        let mut cfg = AiFallbackConfig::default();
        assert!(!cfg.enabled && !cfg.auto_long_sentence);
        cfg.enabled = true;
        cfg.base_url = "https://example.org/v1".into();
        assert!(cfg.validate().is_err());
        cfg.api_key = "fixture".into();
        assert!(cfg.validate().is_ok());
        cfg.base_url = "http://example.org/v1".into();
        assert!(cfg.validate().is_err());
        for s in [
            "**你好**",
            "“你好”",
            "\x60\x60\x60text\n你好\n\x60\x60\x60",
            "你好。",
        ] {
            assert_eq!(
                model::sanitize_ai_candidate(s, "nihao").as_deref(),
                Some("你好")
            );
        }
        for s in [
            "",
            "解释：你好",
            "回答\n你好",
            "以下是你的句子",
            &"好".repeat(32),
        ] {
            assert!(model::sanitize_ai_candidate(s, "nihao").is_none());
        }
    }

    #[test]
    fn rewrite_debounce_lru_reload_and_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut cfg = AiFallbackConfig {
            enabled: true,
            auto_long_sentence: true,
            auto_min_length: 4,
            auto_debounce_ms: 80,
            timeout_ms: 500,
            model: "你好".into(),
            base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
            ..Default::default()
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let server = thread::spawn(move || {
            for stream in listener.incoming().take(6) {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(&stream);
                let mut size = 0;
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with("POST /v1/chat/completions "));
                for line in reader.by_ref().lines() {
                    let line = line.unwrap();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        size = n.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; size];
                reader.read_exact(&mut body).unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["messages"][0]["role"], "system");
                assert_eq!(body["max_tokens"], 128);
                assert_eq!(body["temperature"], 0);
                let messages = body["messages"].as_array().unwrap();
                let expected = if count.load(Ordering::SeqCst) == 1 {
                    10
                } else {
                    14
                };
                assert_eq!(messages.len(), expected);
                for i in 1..expected {
                    assert_eq!(
                        body["messages"][i]["role"],
                        if i % 2 == 0 { "assistant" } else { "user" }
                    );
                }
                count.fetch_add(1, Ordering::SeqCst);
                match messages.last().unwrap()["content"]
                    .as_str()
                    .unwrap()
                    .lines()
                    .next()
                    .unwrap()
                    .strip_prefix("拼音: ")
                    .unwrap()
                {
                    "slow" => thread::sleep(Duration::from_millis(750)),
                    "changju" => thread::sleep(Duration::from_millis(180)),
                    "stale" => panic!("debounce failed"),
                    _ => {}
                }
                let reply = json!({"choices":[{"message":{"content":body["model"]}}]}).to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.len(),
                    reply
                );
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ai-fallback.json");
        let save = |c: &AiFallbackConfig| fs::write(&path, serde_json::to_vec(c).unwrap()).unwrap();
        save(&cfg);
        let rewrite = |input| query(&path, "rewrite", input, Default::default());
        let auto = |input| query(&path, "async_query", input, Default::default()).unwrap();
        for _ in 0..2 {
            assert_eq!(rewrite("nihao").unwrap()["candidate"], "你好");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let start = Instant::now();
        for code in ["stale", "changju", "changju"] {
            assert_eq!(auto(code)["status"], "pending");
        }
        assert!(start.elapsed() < Duration::from_millis(150));
        while auto("changju")["status"] != "ready" {
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // A manual retry must bypass even a warm automatic result for the same context.
        assert_eq!(rewrite("changju").unwrap()["candidate"], "你好");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let s = Session::load(&path).unwrap();
        {
            let mut cache = s.cache.lock().unwrap();
            assert_eq!(cache.cap().get(), 128);
            cache.get(&("nihao".into(), Default::default(), Mode::Rewrite));
            cache.resize(NonZeroUsize::new(2).unwrap());
            cache.put(
                ("third".into(), Default::default(), Mode::Rewrite),
                "第三".into(),
            );
        }
        assert_eq!(rewrite("changju").unwrap()["candidate"], "你好");
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        cfg.model = "新模型".into();
        save(&cfg);
        assert_eq!(rewrite("nihao").unwrap()["candidate"], "新模型");
        assert!(rewrite("slow").is_none());
        cfg.enabled = false;
        save(&cfg);
        assert!(rewrite("nihao").is_none());
        server.join().unwrap();
    }
}
