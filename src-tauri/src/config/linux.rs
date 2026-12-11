/// GKeyFile（glib）格式的最小实现，只覆盖 qiwo-ibus 用到的部分：单个组、
/// 字符串值、glib 的转义规则。
///
/// 不做成 Linux 专属是为了能在任何平台上跑单元测试——这块要和 qiwo-ibus 的
/// `qiwo_webdav_config.c` 逐字对齐，写错的后果是「在助手里配了、引擎看不见」，
/// 而那种故障只在真机上才暴露。
// 只有 Linux 的配置层会调用它，但刻意不加 cfg——这块要跟 C 侧逐字对齐，
// 得让单元测试在任何开发机上都能跑，而不是只在 Linux 上。
#[allow(dead_code)]
mod keyfile {
    use std::collections::HashMap;

    /// glib 的 `g_key_file_parse_value_as_string` 的逆运算。
    fn unescape(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len());
        let mut chars = raw.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('s') => out.push(' '),
                Some('\\') => out.push('\\'),
                // glib 对未知转义是保留反斜杠后的字符，不报错
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        }
        out
    }

    /// glib 的 `g_key_file_set_string`：转义控制字符与反斜杠，行首空格写成 \s
    /// （否则再读回来会被当成分隔空白吃掉）。
    fn escape(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        for c in value.chars() {
            match c {
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '\r' => out.push_str("\\r"),
                '\\' => out.push_str("\\\\"),
                _ => out.push(c),
            }
        }
        if out.starts_with(' ') {
            out.replace_range(0..1, "\\s");
        }
        out
    }

    /// 读出指定组下的全部键值。组外的键忽略。
    pub fn parse(text: &str, group: &str) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let mut in_group = false;
        for line in text.lines() {
            let line = line.trim_start();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix('[') {
                in_group = rest.strip_suffix(']').map(str::trim) == Some(group);
                continue;
            }
            if !in_group {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                out.insert(key.trim().to_string(), unescape(value.trim_start()));
            }
        }
        out
    }

    /// 写出一个组。空值不落键——与 C 侧的 set_string_if_present 一致，
    /// 免得引擎把空串当成「用户显式设了空」。
    pub fn serialize(group: &str, entries: &[(&str, String)]) -> String {
        let mut out = format!("[{group}]\n");
        for (key, value) in entries {
            if value.is_empty() {
                continue;
            }
            out.push_str(&format!("{key}={}\n", escape(value)));
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reads_only_the_requested_group() {
            let text = "[other]\nurl=nope\n[webdav]\nurl=https://example.com\n";
            let m = parse(text, "webdav");
            assert_eq!(
                m.get("url").map(String::as_str),
                Some("https://example.com")
            );
        }

        #[test]
        fn skips_comments_and_blank_lines() {
            let m = parse("[webdav]\n\n# 注释\nusername=bob\n", "webdav");
            assert_eq!(m.len(), 1);
            assert_eq!(m.get("username").map(String::as_str), Some("bob"));
        }

        #[test]
        fn roundtrips_glib_escapes() {
            // 密码里出现反斜杠和空格是完全可能的，转义错了就是「密码对不上」
            for raw in [
                "p@ss word",
                " leading",
                "back\\slash",
                "tab\there",
                "line\nbreak",
                "trailing ",
            ] {
                let text = serialize("webdav", &[("password", raw.to_string())]);
                let back = parse(&text, "webdav");
                assert_eq!(
                    back.get("password").map(String::as_str),
                    Some(raw),
                    "raw={raw:?}"
                );
            }
        }

        #[test]
        fn omits_empty_values() {
            let text = serialize(
                "webdav",
                &[("url", String::new()), ("username", "bob".into())],
            );
            assert!(!text.contains("url="), "{text}");
            assert!(text.contains("username=bob"), "{text}");
        }

        #[test]
        fn escaped_forms_match_glib() {
            // 逐字对齐 glib：换行/制表/回车/反斜杠用双字符转义，行首空格用 \s
            let text = serialize("webdav", &[("k", " a\\b\tc\nd".to_string())]);
            // \s 是把行首那个空格「替换」掉，不是加在它前面
            assert!(text.contains("k=\\sa\\\\b\\tc\\nd\n"), "{text}");
        }
    }
}

/// Linux 的配置层：直接读写 qiwo-ibus 引擎那份 `webdav.conf`，密码走
/// Secret Service（GNOME Keyring / KWallet）。
///
/// 此前助手在 Linux 上用的是自己的 `<Rime 用户目录>/.qiwo-sync/webdav.ini`，
/// 而引擎（面板的「同步」与「WebDAV 设置」）读的是
/// `$XDG_CONFIG_HOME/qiwo/webdav.conf` —— 两套互不相干的配置，在一边配了
/// 另一边看不见。Windows 上助手是跟着 QiwoDeployer 的 ini + DPAPI 走的，
/// macOS 上是跟着 Qiwo.app 的 plist + 钥匙串走的，Linux 是唯一没对齐的。
#[cfg(all(unix, not(target_os = "macos")))]
mod linux_config {
    use super::super::*;
    use super::keyfile;
    use std::fs;

    const GROUP: &str = "webdav";

    /// 与 C 侧 `qiwo_webdav_config_get_file_path` 同一口径：
    /// `$XDG_CONFIG_HOME/qiwo/webdav.conf`，未设时回落到 `~/.config`。
    /// `dirs::config_dir()` 在 Linux 上正是这个语义。
    fn conf_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("qiwo")
            .join("webdav.conf")
    }

    /// Secret Service 里的那一条，属性必须与 qiwo-ibus 的 SecretSchema 完全一致。
    ///
    /// libsecret 的 `secret_password_store_sync` 除了 schema 里声明的属性，还会
    /// 把 schema 名字作为 `xdg:schema` 属性一起写进去（我们这个 schema 用的是
    /// SECRET_SCHEMA_NONE，即参与名字匹配）。少写这一条属性，引擎就查不到。
    mod secret {
        use secret_service::blocking::SecretService;
        use secret_service::EncryptionType;
        use std::collections::HashMap;

        const LABEL: &str = "Qiwo WebDAV password";

        fn attrs() -> HashMap<&'static str, &'static str> {
            HashMap::from([("service", "qiwo-webdav"), ("xdg:schema", "im.qiwo.webdav")])
        }

        // 三个入口都写成 `?` 早退的内层函数，不是为了好看：Item 借用
        // Collection、Collection 借用 SecretService，把调用链直接当尾表达式
        // 会让临时值活过这些局部变量，借用检查器不放行（E0597）。
        fn load_inner() -> Result<Option<String>, secret_service::Error> {
            let ss = SecretService::connect(EncryptionType::Dh)?;
            let found = ss.search_items(attrs())?;
            let Some(item) = found.unlocked.first().or_else(|| found.locked.first()) else {
                return Ok(None);
            };
            item.ensure_unlocked()?;
            let bytes = item.get_secret()?;
            Ok(String::from_utf8(bytes).ok().filter(|s| !s.is_empty()))
        }

        pub fn load() -> Option<String> {
            load_inner().ok().flatten()
        }

        /// 存成功返回 true；没有可用的 Secret Service（无 D-Bus、无钥匙环守护
        /// 进程、用户拒绝解锁）时返回 false，由调用方回落到写文件——与 C 侧的
        /// try_store_secret_password 行为一致。
        fn store_inner(password: &str) -> Result<(), secret_service::Error> {
            let ss = SecretService::connect(EncryptionType::Dh)?;
            let collection = ss.get_default_collection()?;
            collection.ensure_unlocked()?;
            collection.create_item(LABEL, attrs(), password.as_bytes(), true, "text/plain")?;
            Ok(())
        }

        pub fn store(password: &str) -> bool {
            store_inner(password).is_ok()
        }
    }

    pub fn platform_load() -> WebDavConfig {
        let mut config = WebDavConfig {
            remote_path: "qiwo-rime-sync".into(),
            ..Default::default()
        };
        let path = conf_path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            // 还没有 webdav.conf：可能是老用户，配置还留在助手自己那份 ini 里。
            // 迁过来一次，让两边从此看的是同一份。
            Err(_) => match migrate_from_legacy_ini() {
                Some(text) => text,
                None => {
                    config.device_id = default_device_id();
                    return config;
                }
            },
        };

        let entries = keyfile::parse(&text, GROUP);
        let take = |k: &str| entries.get(k).cloned().unwrap_or_default();
        config.server_url = take("url");
        let remote_path = take("remote_path");
        if !remote_path.is_empty() {
            config.remote_path = remote_path;
        }
        config.username = take("username");
        config.device_id = take("device_id");
        config.auto_sync_minutes = take("auto_sync_interval_minutes").parse().unwrap_or(0);

        // 与 C 侧 qiwo_webdav_config_load 同序：文件里的明文优先，
        // 没有才查钥匙环。顺序反了会让「刚存进钥匙环」的密码被旧明文盖掉。
        config.password = take("password");
        if config.password.is_empty() {
            config.password = secret::load().unwrap_or_default();
        }

        if config.device_id.trim().is_empty() {
            config.device_id = default_device_id();
        }
        config
    }

    pub fn platform_save(config: &WebDavConfig) -> Result<(), String> {
        let path = conf_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            restrict_permissions(parent, 0o700);
        }

        let mut entries: Vec<(&str, String)> = vec![
            ("url", config.server_url.clone()),
            ("remote_path", config.remote_path.clone()),
            ("username", config.username.clone()),
            ("device_id", config.device_id.clone()),
            (
                "auto_sync_interval_minutes",
                config.auto_sync_minutes.to_string(),
            ),
        ];

        // 密码为空时整块跳过——与 C 侧 qiwo_webdav_config_save 一致（那边的
        // 删除是单独的 qiwo_webdav_config_delete_password，不走保存路径）。
        //
        // 这里原本调了 secret::delete()，是个静默丢数据的坑：钥匙环若处于锁定
        // 状态，platform_load 读不到密码，界面密码框就是空的，用户随手点一下
        // 保存，钥匙环里那条就没了。助手也没有「清除密码」这个动作，没有谁需要
        // 这个删除。
        if !config.password.is_empty() {
            if secret::store(&config.password) {
                entries.push(("password_storage_mode", "secret-service".into()));
            } else {
                // 没有可用钥匙环时才落明文，并照 C 侧的写法标注出来，
                // 让「WebDAV 设置」对话框能如实显示密码存在哪。
                entries.push(("password", config.password.clone()));
                entries.push(("password_storage_mode", "local-file".into()));
            }
        }

        if config.password.is_empty() {
            let previous = match fs::read_to_string(&path) {
                Ok(text) => keyfile::parse(&text, GROUP),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
                Err(e) => return Err(e.to_string()),
            };
            for key in ["password", "password_storage_mode"] {
                if let Some(value) = previous.get(key) {
                    entries.push((key, value.clone()));
                }
            }
        }
        atomic_config(&path, keyfile::serialize(GROUP, &entries).as_bytes())
    }

    fn restrict_permissions(path: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }

    /// 老助手写在 `<Rime 用户目录>/.qiwo-sync/webdav.ini` 里的配置，一次性搬到
    /// `webdav.conf`（密码顺带进钥匙环），并把 ini 里的明文密码键抹掉。
    ///
    /// 返回搬完之后 webdav.conf 的内容，省得调用方再读一次盘。
    fn migrate_from_legacy_ini() -> Option<String> {
        let legacy = webdav_ini_path();
        let text = fs::read_to_string(&legacy).ok()?;
        // 老 ini 是用 format!("{key}={value}") 直接写的，没有 GKeyFile 转义，
        // 所以这里不能用 keyfile::parse——它会把密码里的反斜杠序列当转义还原，
        // 把 pa\sss 这种密码迁移成带空格的错值。
        let mut entries: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('[') || line.starts_with('#') {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                entries.insert(key.trim().to_string(), value.trim().to_string());
            }
        }
        if entries.is_empty() {
            return None;
        }
        let take = |k: &str| entries.get(k).cloned().unwrap_or_default();
        let auto_sync_on = take("auto_sync").parse::<i64>().unwrap_or(0) != 0;
        let interval: u32 = take("sync_interval_minutes").parse().unwrap_or(60);
        let config = WebDavConfig {
            server_url: take("server_url"),
            remote_path: take("remote_path"),
            username: take("username"),
            password: take("password"),
            device_id: take("device_id"),
            auto_sync_minutes: if auto_sync_on { interval } else { 0 },
        };
        platform_save(&config).ok()?;

        // 明文密码已经转移，ini 里那份不留。整个文件不删——万一还有别的东西
        // 在读它，删掉的代价比留一个没有密码的空壳大。
        let stripped: Vec<&str> = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("password="))
            .collect();
        atomic_config(&legacy, (stripped.join("\n") + "\n").as_bytes()).ok()?;

        fs::read_to_string(conf_path()).ok()
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) use linux_config::{platform_load, platform_save};
