// Qiwo desktop companion — 齐我输入法桌面伴随应用
// WebDAV 同步配置 + 手动/自动同步 + 托盘常驻 + 更新检查。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use qiwo_sync::sync_engine::SyncEngine;
use qiwo_sync::types::{Frontend, SyncMode, SyncRequest};
use serde::{Deserialize, Serialize};

mod cleanup;
#[cfg(all(unix, not(target_os = "macos")))]
mod fcitx;
#[cfg(all(unix, not(target_os = "macos")))]
mod fcitx_update;
mod native_management;

static FRONTEND_FCITX: OnceLock<bool> = OnceLock::new();

fn is_fcitx() -> bool {
    *FRONTEND_FCITX.get_or_init(|| false)
}

fn select_frontend(args: &[String]) -> Result<bool, &'static str> {
    let selectors: Vec<_> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| a.starts_with("--frontend"))
        .collect();
    if selectors.is_empty() {
        return Ok(false);
    }
    if selectors.len() == 1
        && selectors[0].1 == "--frontend"
        && args.get(selectors[0].0 + 1).map(String::as_str) == Some("fcitx5-rime")
        && cfg!(all(unix, not(target_os = "macos")))
    {
        return Ok(true);
    }
    Err("不支持的输入法启动参数")
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn fcitx_work<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|_| "fcitx5 助手任务异常".into())
}

#[tauri::command]
async fn frontend_info() -> Result<serde_json::Value, String> {
    let cleanup_supported =
        tauri::async_runtime::spawn_blocking(native_management::cleanup_supported)
            .await
            .unwrap_or(false);
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        let info = fcitx_work(fcitx::info).await??;
        let mut result = serde_json::to_value(info).map_err(|_| "无法读取输入法信息")?;
        result["cleanupSupported"] = serde_json::json!(cleanup_supported);
        result["cleanupReason"] = serde_json::json!(if cleanup_supported {
            ""
        } else {
            native_management::NEED_UPDATE
        });
        result["companionVersion"] = serde_json::json!(env!("CARGO_PKG_VERSION"));
        result["systemInstall"] = serde_json::json!(fcitx_update::installed_context());
        if let Some(local) = fcitx_update::local() {
            result["packageVersion"] = local["packageVersion"].clone();
        }
        return Ok(result);
    }
    Ok(
        serde_json::json!({"frontend": if cfg!(target_os = "linux") { "ibus-rime" } else { "platform-default" },
        "userDir": rime_user_dir(), "companionVersion": env!("CARGO_PKG_VERSION"),
        "imeVersion": installed_ime_version(), "cleanupSupported": cleanup_supported,
        "cleanupReason": if cleanup_supported { "" } else { native_management::NEED_UPDATE }}),
    )
}

#[tauri::command]
async fn fcitx_status() -> Result<serde_json::Value, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        let status = fcitx_work(fcitx::status).await??;
        return serde_json::to_value(status).map_err(|_| "无法读取同步状态".into());
    }
    Err("当前不是 fcitx5 模式".into())
}

#[tauri::command]
async fn fcitx_cancel() -> Result<bool, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_work(fcitx::cancel).await?;
    }
    Err("当前不是 fcitx5 模式".into())
}

/// 平台默认 Rime 用户目录（D10：沿用 Rime 生态约定，不 Qiwo 化）。
fn rime_user_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Rime")
    }
    #[cfg(target_os = "macos")]
    {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Library/Rime")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("ibus/rime")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WebDavConfig {
    server_url: String,
    remote_path: String,
    username: String,
    password: String,
    device_id: String,
    /// 自动同步间隔（分钟），0 = 关闭。定时执行方是输入法本体：
    /// Windows 为 QiwoServer（每分钟自检 INI，改动即时生效），macOS 为
    /// Qiwo.app 内建 autoSync；companion 只负责读写该设置。
    #[serde(default)]
    auto_sync_minutes: u32,
}

impl WebDavConfig {
    fn remote_url(&self) -> Option<String> {
        if self.server_url.trim().is_empty() {
            return None;
        }
        if is_fcitx() {
            return Some(self.server_url.trim().to_owned());
        }
        let path = if self.remote_path.trim().is_empty() {
            "qiwo-rime-sync"
        } else {
            self.remote_path.trim_matches('/')
        };
        Some(format!(
            "{}/{}",
            self.server_url.trim_end_matches('/'),
            path
        ))
    }
}

fn default_device_id() -> String {
    let host = hostname_lossy()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>();
    let host = host.trim_matches('-');
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else {
        "linux"
    };
    if host.is_empty() {
        format!("{os}-desktop")
    } else {
        format!("{os}-{host}")
    }
}

fn hostname_lossy() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default()
}

// ---- 配置读写：win/lin 用各端共享的 webdav.ini；mac 用输入法自己的 webdav.plist + Keychain ----

#[cfg(not(target_os = "macos"))]
fn webdav_ini_path() -> PathBuf {
    rime_user_dir().join(".qiwo-sync").join("webdav.ini")
}

/// Windows DPAPI 密码加解密：与 QiwoDeployer 的 `password_dpapi` 键互通
/// （CryptProtectData 标准 blob、无附加熵、UTF-16 明文、base64 落盘、绑定当前用户）。
#[cfg(target_os = "windows")]
mod dpapi {
    use base64::Engine;
    use std::ffi::c_void;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            descr: *const u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            descr_out: *mut *mut u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    pub fn protect(password: &str) -> Option<String> {
        if password.is_empty() {
            return None;
        }
        let mut bytes: Vec<u8> = password
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        let input = DataBlob {
            cb_data: bytes.len() as u32,
            pb_data: bytes.as_mut_ptr(),
        };
        let descr: Vec<u16> = "Qiwo WebDAV password\0".encode_utf16().collect();
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &input,
                descr.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return None;
        }
        let enc = unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize) }.to_vec();
        unsafe { LocalFree(out.pb_data as *mut c_void) };
        Some(base64::engine::general_purpose::STANDARD.encode(enc))
    }

    pub fn unprotect(b64: &str) -> Option<String> {
        let mut enc = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .ok()?;
        let input = DataBlob {
            cb_data: enc.len() as u32,
            pb_data: enc.as_mut_ptr(),
        };
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize) };
        let wide: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        unsafe { LocalFree(out.pb_data as *mut c_void) };
        Some(String::from_utf16_lossy(&wide))
    }
}

#[cfg(target_os = "windows")]
fn platform_load() -> WebDavConfig {
    let mut config = WebDavConfig {
        remote_path: "qiwo-rime-sync".into(),
        ..Default::default()
    };
    // 与 QiwoServer 的自动同步共用 auto_sync / sync_interval_minutes 两键
    let mut auto_sync_on = false;
    let mut interval_minutes: u32 = 60;
    let mut plain_password = String::new();
    let mut dpapi_password: Option<String> = None;
    if let Ok(text) = fs::read_to_string(webdav_ini_path()) {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('[') || line.starts_with('#') {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                let value = value.trim().to_string();
                match key.trim() {
                    "server_url" => config.server_url = value,
                    "remote_path" if !value.is_empty() => config.remote_path = value,
                    "username" => config.username = value,
                    "password" => plain_password = value,
                    "password_dpapi" => dpapi_password = Some(value),
                    "device_id" => config.device_id = value,
                    "auto_sync" => auto_sync_on = value.parse::<i64>().unwrap_or(0) != 0,
                    "sync_interval_minutes" => interval_minutes = value.parse().unwrap_or(60),
                    _ => {}
                }
            }
        }
    }
    // QiwoDeployer 新版以 DPAPI 密文存密码，优先解它；解不开退回明文键
    config.password = plain_password;
    #[cfg(target_os = "windows")]
    if let Some(enc) = dpapi_password {
        if let Some(plain) = dpapi::unprotect(&enc) {
            config.password = plain;
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = dpapi_password;
    config.auto_sync_minutes = if auto_sync_on { interval_minutes } else { 0 };
    if config.device_id.trim().is_empty() {
        config.device_id = default_device_id();
    }
    config
}

#[cfg(target_os = "windows")]
fn platform_save(config: &WebDavConfig) -> Result<(), String> {
    let path = webdav_ini_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    // 只更新自己认识的键，保留其他工具写入的键与注释——此前整文件重写会把
    // QiwoDeployer 存的 password_dpapi 抹掉，导致「每次都要重输密码」
    let mut lines: Vec<String> = match fs::read_to_string(&path) {
        Ok(text) => text.lines().map(String::from).collect(),
        Err(_) => Vec::new(),
    };
    if !lines.iter().any(|l| l.trim() == "[webdav]") {
        lines.insert(0, "[webdav]".into());
    }
    fn set_key(lines: &mut Vec<String>, key: &str, value: &str) {
        let prefix = format!("{key}=");
        if let Some(line) = lines
            .iter_mut()
            .find(|l| l.trim_start().starts_with(&prefix))
        {
            *line = format!("{key}={value}");
        } else {
            lines.push(format!("{key}={value}"));
        }
    }
    // 三处调用全在下面的 cfg(windows) 块里（清理明文/密文密码键），定义却没
    // 设限，于是在 Linux/其他平台上是死代码。之前没人发现是因为助手根本没有
    // 逐提交 CI，clippy 从来没在 Linux 上跑过。
    #[cfg(target_os = "windows")]
    fn remove_key(lines: &mut Vec<String>, key: &str) {
        let prefix = format!("{key}=");
        lines.retain(|l| !l.trim_start().starts_with(&prefix));
    }
    set_key(&mut lines, "server_url", &config.server_url);
    set_key(&mut lines, "remote_path", &config.remote_path);
    set_key(&mut lines, "username", &config.username);
    set_key(&mut lines, "device_id", &config.device_id);
    set_key(
        &mut lines,
        "auto_sync",
        if config.auto_sync_minutes > 0 {
            "1"
        } else {
            "0"
        },
    );
    let interval = if config.auto_sync_minutes > 0 {
        config.auto_sync_minutes
    } else {
        60
    };
    set_key(&mut lines, "sync_interval_minutes", &interval.to_string());
    // 密码：Windows 与 QiwoDeployer 一致走 DPAPI 密文（并清明文键）；
    // 其他平台端上无 DPAPI 读取方，仍写明文
    #[cfg(target_os = "windows")]
    {
        if config.password.is_empty() {
            remove_key(&mut lines, "password");
            remove_key(&mut lines, "password_dpapi");
        } else if let Some(enc) = dpapi::protect(&config.password) {
            set_key(&mut lines, "password_dpapi", &enc);
            remove_key(&mut lines, "password");
        } else {
            set_key(&mut lines, "password", &config.password);
        }
    }
    #[cfg(not(target_os = "windows"))]
    set_key(&mut lines, "password", &config.password);
    let mut text = lines.join("\n");
    text.push('\n');
    fs::write(&path, text).map_err(|e| e.to_string())
}

/// GKeyFile（glib）格式的最小实现，只覆盖 qiwo-lin 用到的部分：单个组、
/// 字符串值、glib 的转义规则。
///
/// 不做成 Linux 专属是为了能在任何平台上跑单元测试——这块要和 qiwo-lin 的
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

/// Linux 的配置层：直接读写 qiwo-lin 引擎那份 `webdav.conf`，密码走
/// Secret Service（GNOME Keyring / KWallet）。
///
/// 此前助手在 Linux 上用的是自己的 `<Rime 用户目录>/.qiwo-sync/webdav.ini`，
/// 而引擎（面板的「同步」与「WebDAV 设置」）读的是
/// `$XDG_CONFIG_HOME/qiwo/webdav.conf` —— 两套互不相干的配置，在一边配了
/// 另一边看不见。Windows 上助手是跟着 QiwoDeployer 的 ini + DPAPI 走的，
/// macOS 上是跟着 Qiwo.app 的 plist + 钥匙串走的，Linux 是唯一没对齐的。
#[cfg(all(unix, not(target_os = "macos")))]
mod linux_config {
    use super::*;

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

    /// Secret Service 里的那一条，属性必须与 qiwo-lin 的 SecretSchema 完全一致。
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

        fs::write(&path, keyfile::serialize(GROUP, &entries)).map_err(|e| e.to_string())?;
        restrict_permissions(&path, 0o600);
        Ok(())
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
        let _ = fs::write(&legacy, stripped.join("\n") + "\n");

        fs::read_to_string(conf_path()).ok()
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
use linux_config::{platform_load, platform_save};

#[cfg(target_os = "macos")]
mod mac_config {
    use super::*;

    const KEYCHAIN_SERVICE: &str = "im.rime.inputmethod.Qiwo.webdav";
    const KEYCHAIN_ACCOUNT: &str = "webdav-password";

    /// 字段名与 qiwo-mac 的 QiwoWebDavSettings（Swift Codable）一致。
    #[derive(Serialize, Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    pub struct MacSettings {
        pub server_url: String,
        pub remote_path: String,
        pub username: String,
        pub device_id: String,
        pub auto_sync: bool,
        pub sync_interval_minutes: i64,
    }

    pub fn plist_path() -> PathBuf {
        rime_user_dir().join(".qiwo-sync").join("webdav.plist")
    }

    pub fn keychain_read_password() -> String {
        std::process::Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                KEYCHAIN_ACCOUNT,
                "-w",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    }

    pub fn keychain_write_password(password: &str) -> Result<(), String> {
        if password.is_empty() {
            let _ = std::process::Command::new("security")
                .args([
                    "delete-generic-password",
                    "-s",
                    KEYCHAIN_SERVICE,
                    "-a",
                    KEYCHAIN_ACCOUNT,
                ])
                .output();
            return Ok(());
        }
        let out = std::process::Command::new("security")
            .args([
                "add-generic-password",
                "-U",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                KEYCHAIN_ACCOUNT,
                "-w",
                password,
            ])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }
}

#[cfg(target_os = "macos")]
fn platform_load() -> WebDavConfig {
    let settings: mac_config::MacSettings =
        plist::from_file(mac_config::plist_path()).unwrap_or_default();
    let mut config = WebDavConfig {
        server_url: settings.server_url,
        remote_path: if settings.remote_path.is_empty() {
            "qiwo-rime-sync".into()
        } else {
            settings.remote_path
        },
        username: settings.username,
        password: mac_config::keychain_read_password(),
        device_id: settings.device_id,
        auto_sync_minutes: if settings.auto_sync {
            settings.sync_interval_minutes.max(0) as u32
        } else {
            0
        },
    };
    if config.device_id.trim().is_empty() {
        config.device_id = default_device_id();
    }
    config
}

#[cfg(target_os = "macos")]
fn platform_save(config: &WebDavConfig) -> Result<(), String> {
    let path = mac_config::plist_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let settings = mac_config::MacSettings {
        server_url: config.server_url.clone(),
        remote_path: config.remote_path.clone(),
        username: config.username.clone(),
        device_id: config.device_id.clone(),
        auto_sync: config.auto_sync_minutes > 0,
        sync_interval_minutes: if config.auto_sync_minutes > 0 {
            config.auto_sync_minutes as i64
        } else {
            60
        },
    };
    plist::to_file_xml(&path, &settings).map_err(|e| e.to_string())?;
    mac_config::keychain_write_password(&config.password)
}

#[tauri::command]
async fn load_config() -> Result<WebDavConfig, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_work(fcitx::load).await?;
    }
    Ok(platform_load())
}

#[tauri::command]
async fn save_config(config: WebDavConfig) -> Result<(), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_work(move || fcitx::save(&config)).await?;
    }
    platform_save(&config)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UiSummary {
    ok: bool,
    text: String,
}

// ---- 同步核心（定时执行在输入法本体，companion 只有手动路径）----

fn sync_gate() -> &'static tokio::sync::Mutex<()> {
    static GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn perform_sync(mode: &str, config: WebDavConfig) -> UiSummary {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        if mode != "sync" {
            return UiSummary {
                ok: false,
                text: "fcitx5 使用完整同步，请使用立即同步".into(),
            };
        }
        return fcitx_work(|| fcitx::action("StartWebDavSync"))
            .await
            .unwrap_or_else(|text| UiSummary { ok: false, text });
    }
    let Ok(_guard) = sync_gate().try_lock() else {
        return UiSummary {
            ok: false,
            text: "已有一次同步在进行中".into(),
        };
    };
    let Some(remote_url) = config.remote_url() else {
        return UiSummary {
            ok: false,
            text: "尚未配置服务器地址".into(),
        };
    };
    // 「立即同步」优先委托输入法本体：进程内 librime 编排完整四步曲
    // （sync_user_data 导出 → WebDAV 双向 → sync_user_data 合并 → deploy），
    // 且读取同一份连接配置。companion 直连 SyncEngine 只覆盖文件层，
    // 作为输入法未安装/未运行时的退化路径。
    if mode == "sync" {
        #[cfg(target_os = "windows")]
        {
            if let Some(deployer) = find_qiwo_deployer() {
                return tauri::async_runtime::spawn_blocking(move || {
                    match std::process::Command::new(&deployer).arg("/sync").status() {
                        Ok(status) if status.success() => UiSummary {
                            ok: true,
                            text: "已完成完整同步（词库快照导出/合并 + 配置 + 重新部署）".into(),
                        },
                        Ok(status) => UiSummary {
                            ok: false,
                            text: format!("QiwoDeployer /sync 退出码 {status}"),
                        },
                        Err(e) => UiSummary {
                            ok: false,
                            text: format!("启动 QiwoDeployer 失败：{e}"),
                        },
                    }
                })
                .await
                .unwrap_or(UiSummary {
                    ok: false,
                    text: "同步任务异常终止".into(),
                });
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(summary) = mac_delegate_full_sync() {
                return summary;
            }
        }
    }
    let mode = match mode {
        "push" => SyncMode::Push,
        "pull" => SyncMode::Pull,
        _ => SyncMode::Sync,
    };
    let request = SyncRequest {
        frontend: desktop_frontend(),
        rime_user_dir: rime_user_dir(),
        remote_url: Some(remote_url),
        username: (!config.username.is_empty()).then(|| config.username.clone()),
        password: (!config.password.is_empty()).then(|| config.password.clone()),
        device_id: config.device_id.clone(),
        mode,
        frost_dir: None,
        dry_run: false,
    };
    match SyncEngine::new().execute(request).await {
        Ok(summary) => {
            let mut text = format!(
                "上传 {}，下载 {}，冲突备份 {}",
                summary.uploaded, summary.downloaded, summary.conflicts_backed_up
            );
            // 拉取到内容后自动重部署，使配置立即生效
            if summary.downloaded > 0 {
                match redeploy_frontend() {
                    Ok(msg) => text.push_str(&format!("；{msg}")),
                    Err(msg) => text.push_str(&format!("；{msg}")),
                }
            }
            UiSummary { ok: true, text }
        }
        Err(e) => UiSummary {
            ok: false,
            text: format!("{e:#}"),
        },
    }
}

/// 已安装且在运行的 Qiwo.app 才能接收分布式通知；否则退化为文件级同步。
#[cfg(target_os = "macos")]
fn mac_delegate_full_sync() -> Option<UiSummary> {
    let app = std::path::Path::new("/Library/Input Methods/Qiwo.app/Contents/MacOS/Qiwo");
    if !app.exists() {
        return None;
    }
    let running = std::process::Command::new("pgrep")
        .args(["-x", "Qiwo"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !running {
        return None;
    }
    match std::process::Command::new(app)
        .arg("--webdav-sync")
        .status()
    {
        Ok(status) if status.success() => Some(UiSummary {
            ok: true,
            text: "已通知齐我输入法执行完整同步（后台进行，含词库快照与重新部署）".into(),
        }),
        Ok(status) => Some(UiSummary {
            ok: false,
            text: format!("通知齐我输入法失败，退出码 {status}"),
        }),
        Err(e) => Some(UiSummary {
            ok: false,
            text: format!("启动 Qiwo 失败：{e}"),
        }),
    }
}

#[tauri::command]
async fn run_sync(mode: String, config: WebDavConfig) -> UiSummary {
    perform_sync(&mode, config).await
}

/// Inventory never calls platform_load/save or the sync engine: those paths
/// may migrate settings, create directories, change identity or deploy Rime.
#[tauri::command]
async fn inspect_sync_content(
    config: WebDavConfig,
) -> Result<qiwo_sync::inventory::Inventory, String> {
    let (config, user_dir) = {
        #[cfg(all(unix, not(target_os = "macos")))]
        if is_fcitx() {
            fcitx_work(move || {
                let info = fcitx::info()?;
                let mut config = fcitx::probe_config(config)?;
                config.device_id = info.device_id;
                Ok::<_, String>((config, info.user_dir))
            })
            .await??
        } else {
            (config, rime_user_dir())
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            (config, rime_user_dir())
        }
    };
    let mut config = config;
    if !is_fcitx() {
        if let Ok(actor) = qiwo_sync::installation::installed_device_id(&user_dir) {
            config.device_id = actor;
        }
    }
    let url = config.remote_url().ok_or("请先保存 WebDAV 连接配置")?;
    let mut inventory = qiwo_sync::inventory::inspect(
        &user_dir,
        &url,
        &config.username,
        &config.password,
        &config.device_id,
    )
    .await
    .map_err(|_| "无法扫描同步内容，请检查连接地址与本机数据目录".to_string())?;
    if is_fcitx() {
        // The selected instance runs its own core, which may differ from this
        // assistant's pinned library. Its D-Bus API does not expose the selector.
        for file in &mut inventory.files {
            file.sync_eligible = None;
            file.issues.retain(|issue| issue != "excluded");
        }
        inventory
            .warnings
            .push("fcitx5 的同步范围由输入法版本决定，此处不判定文件是否已被排除。".into());
    }
    Ok(inventory)
}

#[tauri::command]
async fn probe(config: WebDavConfig) -> UiSummary {
    #[cfg(all(unix, not(target_os = "macos")))]
    let config = if is_fcitx() {
        match fcitx_work(move || fcitx::probe_config(config))
            .await
            .and_then(|v| v)
        {
            Ok(config) => config,
            Err(text) => return UiSummary { ok: false, text },
        }
    } else {
        config
    };
    let Some(remote_url) = config.remote_url() else {
        return UiSummary {
            ok: false,
            text: "尚未配置服务器地址".into(),
        };
    };
    let client = match qiwo_sync::webdav_client::WebDavClient::new(
        &remote_url,
        (!config.username.is_empty()).then_some(config.username.as_str()),
        (!config.password.is_empty()).then_some(config.password.as_str()),
    ) {
        Ok(c) => c,
        Err(e) => {
            return UiSummary {
                ok: false,
                text: if is_fcitx() {
                    "连接设置无效，请检查地址与账号".into()
                } else {
                    format!("{e:#}")
                },
            }
        }
    };
    match client.get_bytes(".qiwo-sync-manifest.json").await {
        Ok(Some(_)) => UiSummary {
            ok: true,
            text: "连接正常，远端已有同步数据".into(),
        },
        Ok(None) => UiSummary {
            ok: true,
            text: "连接正常，远端目录将在首次同步时初始化".into(),
        },
        Err(e) => UiSummary {
            ok: false,
            text: if is_fcitx() {
                "连接失败，请检查地址、网络与账号权限".into()
            } else {
                format!("连接失败：{e:#}")
            },
        },
    }
}

fn desktop_frontend() -> Frontend {
    #[cfg(target_os = "windows")]
    {
        Frontend::Weasel
    }
    #[cfg(target_os = "macos")]
    {
        Frontend::Squirrel
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Frontend::IbusRime
    }
}

#[tauri::command]
async fn rime_dir_display() -> Result<String, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return Ok(fcitx_work(fcitx::info)
            .await??
            .user_dir
            .display()
            .to_string());
    }
    Ok(rime_user_dir().display().to_string())
}

/// 触发输入法前端重新部署，使同步下来的配置立即生效。
#[tauri::command]
async fn redeploy() -> UiSummary {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_work(|| fcitx::action("QiwoDeploy"))
            .await
            .unwrap_or_else(|text| UiSummary { ok: false, text });
    }
    match redeploy_frontend() {
        Ok(text) => UiSummary { ok: true, text },
        Err(text) => UiSummary { ok: false, text },
    }
}

#[cfg(target_os = "windows")]
fn find_qiwo_deployer() -> Option<std::path::PathBuf> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY};
    use winreg::RegKey;
    // 安装器为 32 位进程，机器级配置在 32 位注册表视图（上游同布局）
    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags("Software\\Qiwo", KEY_READ | KEY_WOW64_32KEY)
        .ok()?;
    let root: String = key.get_value("QiwoRoot").ok()?;
    let deployer = std::path::Path::new(&root).join("QiwoDeployer.exe");
    deployer.exists().then_some(deployer)
}

#[cfg(target_os = "windows")]
fn redeploy_frontend() -> Result<String, String> {
    let deployer =
        find_qiwo_deployer().ok_or("未找到齐我输入法安装信息（注册表 Software\\Qiwo）")?;
    std::process::Command::new(&deployer)
        .arg("/deploy")
        .spawn()
        .map_err(|e| format!("启动部署器失败：{e}"))?;
    Ok("已触发重新部署".into())
}

#[cfg(target_os = "macos")]
fn redeploy_frontend() -> Result<String, String> {
    let app = std::path::Path::new("/Library/Input Methods/Qiwo.app/Contents/MacOS/Qiwo");
    if !app.exists() {
        return Err("未找到齐我输入法（/Library/Input Methods/Qiwo.app）".into());
    }
    std::process::Command::new(app)
        .arg("--reload")
        .status()
        .map_err(|e| format!("启动 Qiwo 失败：{e}"))?;
    Ok("已通知齐我输入法重新部署".into())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn redeploy_frontend() -> Result<String, String> {
    // ibus 重启后引擎重新加载用户目录（部署在引擎启动时自动进行）
    std::process::Command::new("ibus")
        .arg("restart")
        .status()
        .map_err(|e| format!("重启 ibus 失败：{e}"))?;
    Ok("已重启 ibus 使配置生效".into())
}

// ---- 更新检查：查 qiwo-releases 里 companion-v* 的最新版 ----

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    ok: bool,
    text: String,
    url: Option<String>,
    /// 能否在助手里一键装完。目前只有 Linux 为真：win/mac 的输入法本体自带
    /// WinSparkle/Sparkle，托盘那条「检查更新」已经是一键的，助手再实现一遍
    /// 只会变成第二套更新器。
    can_install: bool,
    /// 待安装的输入法版本，一键更新时原样回传给 install_ime_update。
    ime_version: Option<String>,
    /// 助手自身可自更新到的版本（Windows：下载便携 exe 原地自替换），
    /// 回传给 self_update。
    companion_version: Option<String>,
}

fn update_err(text: String) -> UpdateInfo {
    UpdateInfo {
        ok: false,
        text,
        ..Default::default()
    }
}

fn parse_version(s: &str) -> Vec<u64> {
    s.split('.')
        .map(|p| {
            p.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        })
        .collect()
}

fn update_check_failure(bundled: Option<UpdateInfo>, text: String) -> UpdateInfo {
    match bundled {
        Some(mut info) => {
            info.text = format!(
                "助手：{}（通用版本检查失败：{}）\n{}",
                env!("CARGO_PKG_VERSION"),
                text,
                info.text
            );
            info
        }
        None => update_err(text),
    }
}

#[cfg(test)]
mod shared_update_tests {
    use super::*;
    #[test]
    fn common_lookup_failure_keeps_valid_package_update() {
        let info = update_check_failure(
            Some(UpdateInfo {
                ok: true,
                text: "package update".into(),
                can_install: true,
                ime_version: Some("0.1.4".into()),
                ..Default::default()
            }),
            "offline".into(),
        );
        assert!(info.ok && info.can_install);
        assert_eq!(info.ime_version.as_deref(), Some("0.1.4"));
        assert!(info.text.contains("通用版本检查失败") && info.text.contains("package update"));
        assert!(!update_check_failure(None, "offline".into()).ok);
    }
}

#[tauri::command]
async fn check_update() -> UpdateInfo {
    #[cfg(all(unix, not(target_os = "macos")))]
    let bundled_update = if is_fcitx() {
        Some(
            fcitx_work(fcitx_update::check)
                .await
                .unwrap_or_else(update_err),
        )
    } else {
        None
    };
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let bundled_update: Option<UpdateInfo> = None;
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        html_url: String,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
    }
    let resp = reqwest::Client::new()
        .get("https://api.github.com/repos/LeaWron/qiwo-releases/releases?per_page=50")
        .header("User-Agent", "qiwo-companion")
        .send()
        .await;
    let releases: Vec<Release> = match resp {
        Ok(r) if r.status().is_success() => match r.json().await {
            Ok(v) => v,
            Err(e) => {
                return update_check_failure(bundled_update, format!("解析发布列表失败：{e}"))
            }
        },
        Ok(r) => {
            return update_check_failure(bundled_update, format!("查询失败：HTTP {}", r.status()))
        }
        Err(e) => return update_check_failure(bundled_update, format!("网络错误：{e}")),
    };
    let latest_for = |prefix: &str| {
        releases
            .iter()
            .filter(|r| !r.draft && !r.prerelease)
            .filter_map(|r| {
                r.tag_name
                    .strip_prefix(prefix)
                    .map(|v| (normalize_version(v), v.to_string(), r.html_url.clone()))
            })
            .max_by(|a, b| a.0.cmp(&b.0))
    };
    let mut lines = Vec::new();
    let mut update_url: Option<String> = None;

    // 助手自身。三端的助手都是打包进输入法安装包的（win 的 NSIS 装
    // qiwo-companion.exe、mac 嵌在 Qiwo.app/Contents/Helpers、lin 装到
    // /usr/libexec/qiwo），没有独立安装器。所以这里只报版本、不给下载链接：
    // 原先把 update_url 指到 companion-v* 的发布页，用户点进去只能下到一个
    // 裸二进制，不知道该放哪，是个死胡同。新版助手随下一次输入法更新送达。
    let current_str = env!("CARGO_PKG_VERSION");
    let current = normalize_version(current_str);
    let mut companion_version: Option<String> = None;
    match latest_for("companion-v") {
        Some((ver, ver_str, _)) if ver > current => {
            // Windows 上助手是输入法目录里的单文件便携 exe，可原地自替换；
            // 其他平台仍随输入法更新送达
            if cfg!(target_os = "windows") {
                lines.push(format!("助手：发现新版本 {ver_str}（当前 {current_str}）"));
                companion_version = Some(ver_str);
            } else {
                lines.push(format!(
                    "助手：{current_str}（已发布 {ver_str}，随下次输入法更新一起送达）"
                ));
            }
        }
        Some(_) => lines.push(format!("助手：已是最新（{current_str}）")),
        None => lines.push("助手：尚无正式发布版本".into()),
    }

    if let Some(mut info) = bundled_update {
        info.text = format!("{}\n{}", lines.join("\n"), info.text);
        return info;
    }

    // 本机输入法（三端都有版本探测渠道了）
    let mut can_install = false;
    let mut ime_version: Option<String> = None;
    if let Some(tag_prefix) = ime_tag_prefix() {
        match installed_ime_version() {
            Some(installed) => match latest_for(tag_prefix) {
                Some((ver, ver_str, url)) if ver > normalize_version(&installed) => {
                    lines.push(format!("输入法：发现新版本 {ver_str}（当前 {installed}）"));
                    update_url.get_or_insert(url);
                    can_install = cfg!(any(
                        target_os = "windows",
                        all(unix, not(target_os = "macos"))
                    ));
                    ime_version = Some(ver_str);
                }
                Some(_) => lines.push(format!("输入法：已是最新（{installed}）")),
                None => lines.push("输入法：远端暂无本平台的发布".into()),
            },
            None => lines.push("输入法：未检测到本机安装".into()),
        }
    }

    UpdateInfo {
        ok: true,
        text: lines.join("\n"),
        url: update_url,
        can_install,
        ime_version,
        companion_version,
    }
}

/// 助手自更新（Windows）：下载新版便携 exe，把运行中的自己改名让位后写入
/// 原路径，再以新版重启。无安装器、不动输入法；写目录无权限时提示提权。
#[tauri::command]
async fn self_update(version: String) -> UiSummary {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = version;
        UiSummary {
            ok: false,
            text: "当前平台的助手随输入法更新送达".into(),
        }
    }
    #[cfg(target_os = "windows")]
    {
        if version.is_empty() || !version.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return UiSummary {
                ok: false,
                text: "版本号不合法".into(),
            };
        }
        let url = format!(
            "https://github.com/LeaWron/qiwo-releases/releases/download/companion-v{version}/qiwo-companion_{version}_portable.exe"
        );
        let resp = match reqwest::Client::new()
            .get(&url)
            .header("User-Agent", "qiwo-companion")
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                return UiSummary {
                    ok: false,
                    text: format!("下载失败：HTTP {}（{url}）", r.status()),
                }
            }
            Err(e) => {
                return UiSummary {
                    ok: false,
                    text: format!("网络错误：{e}"),
                }
            }
        };
        let bytes = match resp.bytes().await {
            Ok(b) if b.len() > 1024 * 1024 => b,
            Ok(b) => {
                return UiSummary {
                    ok: false,
                    text: format!("下载内容异常（{} 字节）", b.len()),
                }
            }
            Err(e) => {
                return UiSummary {
                    ok: false,
                    text: format!("下载中断：{e}"),
                }
            }
        };
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                return UiSummary {
                    ok: false,
                    text: format!("定位自身失败：{e}"),
                }
            }
        };
        // 运行中的 exe 可改名不可覆盖；用带 pid 的唯一名避免残骸冲突
        // （残骸由下次启动的 cleanup_old_self 清理）
        let aside = exe.with_file_name(format!("qiwo-companion-{}.self.old", std::process::id()));
        if let Err(e) = std::fs::rename(&exe, &aside) {
            return UiSummary {
                ok: false,
                text: format!("让位失败（写入目录可能需要管理员权限）：{e}"),
            };
        }
        if let Err(e) = std::fs::write(&exe, &bytes) {
            let _ = std::fs::rename(&aside, &exe);
            return UiSummary {
                ok: false,
                text: format!("写入新版失败已回滚：{e}"),
            };
        }
        let _ = std::process::Command::new(&exe).spawn();
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(800));
            std::process::exit(0);
        });
        UiSummary {
            ok: true,
            text: format!("已更新到 {version}，正在重启助手…"),
        }
    }
}

/// 清理历次自更新留下的让位残骸（旧实例已退出，此时可删）。
fn cleanup_old_self() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else { return };
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("qiwo-companion-") && name.ends_with(".self.old") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

fn ime_tag_prefix() -> Option<&'static str> {
    #[cfg(target_os = "windows")]
    {
        Some("win-v")
    }
    #[cfg(target_os = "macos")]
    {
        Some("mac-v")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Some("lin-v")
    }
}

/// 归一化版本便于比较：数字化并去掉尾部 0（"0.1.0.0" 与 "0.1.0" 视为同版本）。
fn normalize_version(s: &str) -> Vec<u64> {
    let mut v = parse_version(s);
    while v.last() == Some(&0) {
        v.pop();
    }
    v
}

/// 本机输入法已安装版本。
#[cfg(target_os = "windows")]
fn installed_ime_version() -> Option<String> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY};
    use winreg::RegKey;
    // 32 位安装器写入的卸载信息（DisplayVersion 形如 0.1.0.0）
    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Qiwo",
            KEY_READ | KEY_WOW64_32KEY,
        )
        .ok()?;
    key.get_value("DisplayVersion").ok()
}

#[cfg(target_os = "macos")]
fn installed_ime_version() -> Option<String> {
    let info: plist::Value =
        plist::from_file("/Library/Input Methods/Qiwo.app/Contents/Info.plist").ok()?;
    info.as_dictionary()?
        .get("CFBundleVersion")?
        .as_string()
        .map(String::from)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn installed_ime_version() -> Option<String> {
    // Windows 读注册表的 DisplayVersion、macOS 读 Info.plist 的 CFBundleVersion，
    // Linux 上没有等价的注册表或包内元数据——IBus 组件的 <version> 是组件协议
    // 版本，不是产品版本。所以 qiwo-lin 的 CMake 装一个纯文本文件专门给这里读。
    //
    // 顺带一提：在装这个文件之前，引擎编进去的版本一直是上游 ibus-rime 的
    // 2.0.0，就算读到了也会得出「本地比 lin-v0.1.0 新」。
    for path in ["/usr/share/qiwo/VERSION", "/usr/local/share/qiwo/VERSION"] {
        if let Ok(text) = std::fs::read_to_string(path) {
            let v = text.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 一键安装输入法更新。
///
/// 只有 Linux 真正走这条路：win/mac 的输入法自带 WinSparkle/Sparkle，托盘里
/// 那条「检查更新」本来就是一键下载安装的，助手不该再造第二套。
///
/// Linux 的路径是「下载 tarball → 解包 → pkexec 跑包内 install.sh」。用
/// pkexec 而不是 sudo，是因为它由 polkit 弹图形授权框——用户全程不碰终端，
/// 这正是这个功能存在的意义。
#[tauri::command]
async fn install_ime_update(version: String) -> UiSummary {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_work(move || fcitx_update::install(&version))
            .await
            .unwrap_or_else(|text| UiSummary { ok: false, text });
    }
    match install_ime_update_impl(&version).await {
        Ok(text) => UiSummary { ok: true, text },
        Err(text) => UiSummary { ok: false, text },
    }
}

#[cfg(target_os = "macos")]
async fn install_ime_update_impl(_version: &str) -> Result<String, String> {
    Err("本平台的输入法自带更新器：请在输入法托盘菜单里点「检查更新」".into())
}

/// Windows：下载对应 tag 的安装包并启动（NSIS 自行请求 UAC；升级免重启），
/// 不再让用户跳浏览器手动下载。
#[cfg(target_os = "windows")]
async fn install_ime_update_impl(version: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
    }
    #[derive(Deserialize)]
    struct Release {
        assets: Vec<Asset>,
    }

    let tag = format!("win-v{version}");
    let client = reqwest::Client::new();
    let rel: Release = client
        .get(format!(
            "https://api.github.com/repos/LeaWron/qiwo-releases/releases/tags/{tag}"
        ))
        .header("User-Agent", "qiwo-companion")
        .send()
        .await
        .map_err(|e| format!("查询 {tag} 失败：{e}"))?
        .error_for_status()
        .map_err(|e| format!("查询 {tag} 失败：{e}"))?
        .json()
        .await
        .map_err(|e| format!("解析 {tag} 失败：{e}"))?;
    let asset = rel
        .assets
        .iter()
        .find(|a| a.name.ends_with("-installer.exe"))
        .ok_or_else(|| format!("{tag} 里没有安装包"))?;
    let bytes = client
        .get(&asset.browser_download_url)
        .header("User-Agent", "qiwo-companion")
        .send()
        .await
        .map_err(|e| format!("下载失败：{e}"))?
        .error_for_status()
        .map_err(|e| format!("下载失败：{e}"))?
        .bytes()
        .await
        .map_err(|e| format!("下载中断：{e}"))?;
    if bytes.len() < 1024 * 1024 {
        return Err(format!("下载内容异常（{} 字节）", bytes.len()));
    }
    let work = std::env::temp_dir().join(format!("qiwo-update-{version}"));
    std::fs::create_dir_all(&work).map_err(|e| format!("建临时目录失败：{e}"))?;
    let installer = work.join(&asset.name);
    std::fs::write(&installer, &bytes).map_err(|e| format!("写入安装包失败：{e}"))?;
    // 安装器清单要求管理员：CreateProcess 直接 spawn 会报 740（需要提升），
    // 必须经 ShellExecute（cmd start）才会弹 UAC
    std::process::Command::new("cmd")
        .args(["/c", "start", "", &installer.to_string_lossy()])
        .spawn()
        .map_err(|e| format!("启动安装器失败：{e}"))?;
    Ok(format!(
        "安装器已启动（{}），请在 UAC 提示中允许，按提示完成即可；升级免重启",
        asset.name
    ))
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn install_ime_update_impl(version: &str) -> Result<String, String> {
    use std::io::Write;

    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
    }
    #[derive(Deserialize)]
    struct Release {
        assets: Vec<Asset>,
    }

    let tag = format!("lin-v{version}");
    let client = reqwest::Client::new();
    let rel: Release = client
        .get(format!(
            "https://api.github.com/repos/LeaWron/qiwo-releases/releases/tags/{tag}"
        ))
        .header("User-Agent", "qiwo-companion")
        .send()
        .await
        .map_err(|e| format!("查询 {tag} 失败：{e}"))?
        .error_for_status()
        .map_err(|e| format!("查询 {tag} 失败：{e}"))?
        .json()
        .await
        .map_err(|e| format!("解析 {tag} 失败：{e}"))?;

    let asset = rel
        .assets
        .iter()
        .find(|a| a.name.ends_with(".tar.gz"))
        .ok_or_else(|| format!("{tag} 里没有 tar.gz 安装包"))?;

    let bytes = client
        .get(&asset.browser_download_url)
        .header("User-Agent", "qiwo-companion")
        .send()
        .await
        .map_err(|e| format!("下载失败：{e}"))?
        .error_for_status()
        .map_err(|e| format!("下载失败：{e}"))?
        .bytes()
        .await
        .map_err(|e| format!("下载中断：{e}"))?;

    let work = std::env::temp_dir().join(format!("qiwo-update-{version}"));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| format!("建临时目录失败：{e}"))?;
    let tarball = work.join(&asset.name);
    {
        let mut f = std::fs::File::create(&tarball).map_err(|e| format!("写入失败：{e}"))?;
        f.write_all(&bytes).map_err(|e| format!("写入失败：{e}"))?;
    }

    // 用系统 tar 而不是引入 tar+flate2 两个 crate：Linux 上 tar 一定在，
    // 而助手的体积和编译时间是要随每次输入法发布一起分发的。
    let out = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(&tarball)
        .arg("-C")
        .arg(&work)
        .output()
        .map_err(|e| format!("解包失败（系统没有 tar？）：{e}"))?;
    if !out.status.success() {
        return Err(format!(
            "解包失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let installer = std::fs::read_dir(&work)
        .map_err(|e| format!("读取解包结果失败：{e}"))?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("install.sh"))
        .find(|p| p.is_file())
        .ok_or("安装包里没有 install.sh")?;

    // pkexec 需要绝对路径的可执行文件，所以显式用 /bin/sh 起脚本；
    // install.sh 靠 dirname "$0" 定位同目录下的 usr/，传绝对路径不影响。
    let st = std::process::Command::new("pkexec")
        .arg("/bin/sh")
        .arg(&installer)
        .status()
        .map_err(|e| format!("调用 pkexec 失败（系统没装 polkit？）：{e}"))?;
    if !st.success() {
        // 授权框被取消也走这里。给出可自救的命令，而不是让用户对着空错误发呆。
        return Err(format!(
            "安装未完成（pkexec 退出码 {}）。可手动执行：sh {}",
            st.code().unwrap_or(-1),
            installer.display()
        ));
    }

    // install.sh 在 root 下不重启 ibus——那样连的是 root 的会话总线，不是用户的。
    // 由本进程（普通用户身份）来重启。
    let _ = std::process::Command::new("ibus").arg("restart").status();
    let _ = std::fs::remove_dir_all(&work);
    Ok(format!("已更新到 {version}，并已重启 ibus"))
}

/// 启动动作。Linux 输入法托盘的「检查更新」是拉起助手并带上 --update-ime，
/// 让它一进来就直接查更新，用户不用再在界面里找按钮。
#[tauri::command]
fn startup_action() -> String {
    if is_fcitx() && std::env::args().any(|a| a == "--update-result") {
        "update-result".into()
    } else if std::env::args().any(|a| a == "--update-ime") {
        "update-ime".into()
    } else {
        String::new()
    }
}

#[tauri::command]
async fn fcitx_update_status() -> Result<serde_json::Value, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_work(fcitx_update::status).await?;
    }
    Err("当前不是 Fcitx5 系统更新环境".into())
}

#[tauri::command]
fn restart_fcitx_assistant(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_update::restart(&app);
    }
    let _ = app;
    Err("当前不是 Fcitx5 系统更新环境".into())
}

#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("仅允许打开 https 链接".into());
    }
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("cmd")
        .args(["/c", "start", "", &url])
        .spawn();
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(&url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = std::process::Command::new("xdg-open").arg(&url).spawn();
    result.map(|_| ()).map_err(|e| e.to_string())
}

/// 把自身路径登记到注册表，供 QiwoServer 托盘菜单「齐我助手」寻径。
#[cfg(target_os = "windows")]
fn register_companion_path() {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if let Ok((key, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey("Software\\Qiwo") {
        let _ = key.set_value("CompanionPath", &exe.display().to_string());
    }
}

#[cfg(not(target_os = "windows"))]
fn register_companion_path() {}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    match select_frontend(&args) {
        Ok(fcitx) => {
            let _ = FRONTEND_FCITX.set(fcitx);
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    }
    cleanup_old_self();
    register_companion_path();
    tauri::Builder::default()
        .on_window_event(|_window, _event| {
            #[cfg(all(unix, not(target_os = "macos")))]
            if is_fcitx() && fcitx_update::in_progress() {
                if let tauri::WindowEvent::CloseRequested { api, .. } = _event {
                    api.prevent_close();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            frontend_info,
            fcitx_status,
            fcitx_cancel,
            load_config,
            save_config,
            run_sync,
            inspect_sync_content,
            cleanup::preview_sync_cleanup,
            cleanup::execute_sync_cleanup,
            cleanup::cancel_sync_cleanup,
            probe,
            redeploy,
            rime_dir_display,
            check_update,
            install_ime_update,
            fcitx_update_status,
            restart_fcitx_assistant,
            self_update,
            startup_action,
            open_url
        ])
        .run(tauri::generate_context!())
        .expect("error while running qiwo companion");
}
