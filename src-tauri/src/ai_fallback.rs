#[path = "../ai-transport/model.rs"]
mod model;
use model::AiFallbackConfig;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
type Result<T> = std::result::Result<T, String>;
const STATE: &str = "qiwo_ai_bridge.json";
const PATCH: &str = "qiwo_ai_enabled.yaml";
const ACTIVE: &str = "patch:\n  __include: qiwo_ai:/components\n";
impl AiFallbackConfig {
    fn view(&self) -> Value {
        let mut v = serde_json::to_value(self).expect("config serializable");
        v.as_object_mut().unwrap().remove("api_key");
        v["has_api_key"] = (!self.api_key.is_empty()).into();
        v
    }
}
fn config_path() -> Result<PathBuf> {
    Ok(dirs::config_dir()
        .ok_or("找不到用户配置目录")?
        .join("qiwo-companion/ai-fallback.json"))
}
fn load(path: &Path) -> Result<AiFallbackConfig> {
    match fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).map_err(|_| "AI 配置格式无效".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Default::default()),
        Err(_) => Err("无法读取 AI 配置".into()),
    }
}
fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or("无效目标目录")?;
    fs::create_dir_all(dir).map_err(|_| "无法创建目录")?;
    let mut f = tempfile::NamedTempFile::new_in(dir).map_err(|_| "无法创建私有文件")?;
    #[cfg(windows)]
    if path.extension() != Some(std::ffi::OsStr::new("dll")) {
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new("icacls")
            .arg(f.path())
            .args(["/inheritance:r", "/grant:r", "*S-1-3-4:F"])
            .creation_flags(0x08000000)
            .output()
            .map_err(|_| "无法设置文件权限")?;
        if !status.status.success() {
            return Err("无法限制文件权限".into());
        }
    }
    f.write_all(bytes)
        .and_then(|_| f.as_file().sync_all())
        .map_err(|_| "保存失败")?;
    f.persist(path).map_err(|_| "无法替换私有文件")?;
    Ok(())
}
fn sync_bridge(path: &Path, dir: &Path, c: &AiFallbackConfig) -> Result<()> {
    if !c.enabled {
        remove(&dir.join(STATE))?;
        return remove(&dir.join(PATCH));
    }
    c.validate()?;
    let binary = include_bytes!(concat!(env!("OUT_DIR"), "/qiwo_ai_transport"));
    let digest = format!("{:x}", Sha256::digest(binary));
    let file = format!(
        "qiwo_ai_transport_{}.{}",
        &digest[..12],
        std::env::consts::DLL_EXTENSION
    );
    let native = dir.join(&file);
    if fs::read(&native).ok().as_deref() != Some(binary) {
        private_write(&native, binary)?;
    }
    let state = json!({"enabled":true,"mode":"direct","config_path":path,"transport_file":file,
        "timeout_ms":c.timeout_ms,"auto_long_sentence":c.auto_long_sentence,"auto_min_length":c.auto_min_length});
    let bytes = serde_json::to_vec(&state).unwrap();
    for (file, body) in [(STATE, bytes.as_slice()), (PATCH, ACTIVE.as_bytes())] {
        let dest = dir.join(file);
        if previous(&dest)?.as_deref() != Some(body) {
            private_write(&dest, body)?;
        }
    }
    // Publish first. A loaded Windows DLL may remain locked until the next login.
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let old = entry.path();
            if old == native
                || !matches!(
                    old.extension().and_then(|e| e.to_str()),
                    Some("dll" | "so" | "dylib")
                )
            {
                continue;
            }
            let stem = old.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            if stem == "qiwo_ai_transport"
                || stem
                    .strip_prefix("qiwo_ai_transport_")
                    .is_some_and(|h| h.len() == 12 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                let _ = fs::remove_file(old);
            }
        }
    }
    Ok(())
}
fn claim(path: &Path) -> Result<fs::File> {
    fs::create_dir_all(path.parent().ok_or("无效配置路径")?).map_err(|_| "无法创建配置目录")?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(|_| "无法打开 AI 状态锁")?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| "AI 设置正在另一个助手窗口中使用")?;
    Ok(file)
}
async fn restore() -> Result<()> {
    let path = config_path()?;
    if load(&path)?.enabled {
        let dir = PathBuf::from(super::rime_dir_display().await?);
        let _owner = claim(&path)?;
        let config = load(&path)?;
        if config.enabled {
            sync_bridge(&path, &dir, &config)?;
        }
    }
    Ok(())
}
static START_ERROR: Mutex<Option<String>> = Mutex::new(None);
pub fn initialize() {
    *START_ERROR.lock().unwrap() = tauri::async_runtime::block_on(restore()).err();
}
#[tauri::command]
pub fn ai_fallback_get_config() -> Result<Value> {
    let mut view = load(&config_path()?)?.view();
    view["startup_error"] = serde_json::to_value(START_ERROR.lock().unwrap().as_ref()).unwrap();
    Ok(view)
}
fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("无法移除 AI 桥接文件".into()),
    }
}
fn previous(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("无法读取原有 AI 文件".into()),
    }
}
fn save(path: &Path, dir: &Path, mut config: AiFallbackConfig) -> Result<()> {
    let _owner = claim(path)?;
    let old = load(path)?;
    if config.api_key.is_empty()
        && config.base_url.trim_end_matches('/') == old.base_url.trim_end_matches('/')
    {
        config.api_key = old.api_key;
    } else if config.enabled
        && config.api_key.is_empty()
        && !old.api_key.is_empty()
        && config.provider_preset != "ollama"
    {
        return Err("更改接口地址时请重新输入 Key".into());
    }
    config.validate()?;
    let patch = dir.join(PATCH);
    let state = dir.join(STATE);
    let previous_patch = previous(&patch)?;
    let previous_state = previous(&state)?;

    let previous_config = previous(path)?;
    private_write(path, &serde_json::to_vec(&config).unwrap())?;
    if let Err(e) = sync_bridge(path, dir, &config) {
        for (file, bytes) in [
            (path.to_owned(), previous_config),
            (patch, previous_patch),
            (state, previous_state),
        ] {
            match bytes {
                Some(b) => private_write(&file, &b)?,
                None => remove(&file)?,
            }
        }
        return Err(e);
    }
    Ok(())
}
#[tauri::command]
pub async fn ai_fallback_save_config(config: AiFallbackConfig) -> Result<Option<String>> {
    let dir = PathBuf::from(super::rime_dir_display().await?);
    save(&config_path()?, &dir, config)?;
    *START_ERROR.lock().unwrap() = None;
    let summary = super::redeploy().await;
    if !summary.ok {
        return Ok(Some(format!(
            "设置已保存，请重新部署输入法：{}",
            summary.text
        )));
    }

    Ok(None)
}
#[tauri::command]
pub async fn ai_fallback_test_connection() -> Result<()> {
    ai_fallback_rewrite("nihao".into()).await.map(|_| ())
}
#[tauri::command]
pub async fn ai_fallback_rewrite(input: String) -> Result<String> {
    let config = load(&config_path()?)?;
    tauri::async_runtime::spawn_blocking(move || {
        model::request(&config, &input, None, model::Mode::Rewrite)
    })
    .await
    .map_err(|_| "AI 请求失败")?
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_settings_and_disable() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        let path = config_dir.path().join("ai-fallback.json");
        let mut cfg = AiFallbackConfig {
            enabled: true,
            api_key: "fixture-secret".into(),
            auto_min_length: 4,
            ..Default::default()
        };
        save(&path, dir.path(), cfg.clone()).unwrap();
        let view = load(&path).unwrap().view();
        assert!(view["has_api_key"] == true && view.get("api_key").is_none());
        let state_path = dir.path().join(STATE);
        let bytes = fs::read_to_string(&state_path).unwrap();
        assert!(!bytes.contains(&cfg.api_key));
        let state: Value = serde_json::from_str(&bytes).unwrap();
        assert!(state["enabled"] == true && state["auto_min_length"] == 4);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for file in [&state_path, &path] {
                assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o077, 0)
            }
        }

        assert_eq!(state["mode"], "direct");
        assert_eq!(state["config_path"], json!(path));
        assert_eq!(state.as_object().unwrap().len(), 7);
        let file = state["transport_file"].as_str().unwrap();
        let native = dir.path().join(file);
        let hash = format!("{:x}", Sha256::digest(fs::read(&native).unwrap()));
        assert_eq!(
            file,
            format!(
                "qiwo_ai_transport_{}.{}",
                &hash[..12],
                std::env::consts::DLL_EXTENSION
            )
        );
        let legacy = dir.path().join("qiwo_ai_transport.dll");
        let stale = dir.path().join("qiwo_ai_transport_abcdef012345.so");
        let unrelated = dir.path().join("qiwo_ai_transport_notes.so");
        for f in [&legacy, &stale, &unrelated] {
            fs::write(f, b"old").unwrap();
        }
        let before = fs::metadata(&native).unwrap().modified().unwrap();
        sync_bridge(&path, dir.path(), &cfg).unwrap();
        assert_eq!(before, fs::metadata(&native).unwrap().modified().unwrap());
        assert!(!legacy.exists() && !stale.exists() && unrelated.exists());
        assert!(dir.path().join(PATCH).exists());
        cfg.api_key.clear();
        save(&path, dir.path(), cfg.clone()).unwrap();
        assert!(!load(&path).unwrap().api_key.is_empty());
        cfg.enabled = false;
        save(&path, dir.path(), cfg).unwrap();
        assert!(!load(&path).unwrap().enabled);
        assert!(!state_path.exists() && !dir.path().join(PATCH).exists());
    }
}
