// Qiwo desktop companion — 齐我输入法桌面伴随应用
// WebDAV 同步配置 + 手动/自动同步 + 托盘常驻 + 更新检查。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use qiwo_sync::sync_engine::SyncEngine;
use qiwo_sync::types::{Frontend, SyncMode, SyncRequest};
use serde::{Deserialize, Serialize};

mod ai_fallback;
mod cleanup;
#[cfg(all(unix, not(target_os = "macos")))]
mod fcitx;
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
mod fcitx_install;
#[cfg(all(unix, not(target_os = "macos")))]
mod fcitx_update;
mod native_management;
mod optional_dicts;
mod sync_state;
mod typing_features;
mod update_network;
#[cfg(unix)]
mod user_update;
static SELF_UPDATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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
        #[cfg(all(unix, not(target_os = "macos")))]
        return Ok(fcitx_install::infer_frontend(
            fcitx_update::installed_context(),
            IBUS_VERSIONS.map(std::path::Path::new),
        ));
        #[cfg(not(all(unix, not(target_os = "macos"))))]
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
    let sync_supported =
        tauri::async_runtime::spawn_blocking(native_management::sync_apply_supported)
            .await
            .unwrap_or(false);
    let cleanup_supported =
        tauri::async_runtime::spawn_blocking(native_management::cleanup_supported)
            .await
            .unwrap_or(false);
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        let info = fcitx_work(fcitx::info).await??;
        let mut result = serde_json::to_value(info).map_err(|_| "无法读取输入法信息")?;
        result["cleanupSupported"] = serde_json::json!(cleanup_supported);
        result["syncApplySupported"] = serde_json::json!(sync_supported);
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
        "imeVersion": installed_ime_version(), "cleanupSupported": cleanup_supported, "syncApplySupported": sync_supported,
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
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Software\\Qiwo") {
            if let Ok(value) = key.get_value::<String, _>("RimeUserDir") {
                if PathBuf::from(&value).is_absolute() {
                    return PathBuf::from(value);
                }
            }
        }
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
    let Ok(_guard) = sync_gate().try_lock() else {
        return UiSummary {
            ok: false,
            text: "已有同步或内容任务在进行中".into(),
        };
    };
    if mode == "sync" {
        return tauri::async_runtime::spawn_blocking(|| native_management::sync_action("sync"))
            .await
            .unwrap_or_else(|_| UiSummary {
                ok: false,
                text: "同步任务异常，已应用内容与待处理记录已保留".into(),
            });
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return UiSummary {
            ok: false,
            text: "请使用立即同步，由输入法安全导出及合并词库".into(),
        };
    }
    let Some(remote_url) = config.remote_url() else {
        return UiSummary {
            ok: false,
            text: "尚未配置服务器地址".into(),
        };
    };
    let mode = match mode {
        "push" => SyncMode::Push,
        "pull" => SyncMode::Pull,
        _ => {
            return UiSummary {
                ok: false,
                text: "同步模式无效".into(),
            }
        }
    };
    let user_dir = rime_user_dir();
    let actor = qiwo_sync::installation::installed_device_id(&user_dir).unwrap_or(config.device_id);
    let request = SyncRequest {
        frontend: desktop_frontend(),
        rime_user_dir: user_dir,
        remote_url: Some(remote_url),
        username: (!config.username.is_empty()).then_some(config.username),
        password: (!config.password.is_empty()).then_some(config.password),
        device_id: actor,
        mode,
        frost_dir: None,
        dry_run: false,
    };
    match SyncEngine::new().execute(request).await {
        Ok(summary) => UiSummary { ok: true, text: format!("文件同步完成：上传 {}，下载 {}，本机实际变更 {}。词库合并及配置部署请查看待处理状态。",
            summary.uploaded, summary.downloaded, summary.applied_changes.len()) },
        Err(_) => UiSummary { ok: false, text: "文件同步未全部完成；已应用内容及待合并、待部署记录已保留".into() },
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

/// Explicit deployment, serialized by the native host and acknowledged by batch.
#[tauri::command]
async fn redeploy() -> UiSummary {
    let Ok(_guard) = sync_gate().try_lock() else {
        return UiSummary {
            ok: false,
            text: "另一项同步或内容任务正在进行".into(),
        };
    };
    tauri::async_runtime::spawn_blocking(|| native_management::sync_action("deploy"))
        .await
        .unwrap_or_else(|_| UiSummary {
            ok: false,
            text: "部署任务异常，待部署提醒已保留".into(),
        })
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

fn user_update_supported() -> bool {
    #[cfg(unix)]
    {
        user_update::supported()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

// ---- 更新检查：查 qiwo-releases 里 companion-v* 的最新版 ----

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    ok: bool,
    text: String,
    url: Option<String>,
    /// 本机输入法的更新入口可用。
    can_install: bool,
    /// 待安装的输入法版本，一键更新时原样回传给 install_ime_update。
    ime_version: Option<String>,
    /// IBus publishes under two tag prefixes. Preserve the selected release for installation.
    ime_tag: Option<String>,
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
    fn ibus_update_and_install_resolve_published_tags() {
        for (tags, expected) in [
            (vec!["lin-v0.1.9"], "lin-v0.1.9"),
            (vec!["ibus-v0.1.10"], "ibus-v0.1.10"),
            (vec!["ibus-v0.1.10", "lin-v0.1.9"], "ibus-v0.1.10"),
            (vec!["lin-v0.1.11", "ibus-v0.1.10"], "lin-v0.1.11"),
            (vec!["ibus-v0.1.10", "lin-v0.1.10"], "ibus-v0.1.10"),
        ] {
            let releases: Vec<_> = tags
                .into_iter()
                .map(|t| UpdateRelease {
                    tag_name: t.into(),
                    html_url: format!("/tag/{t}"),
                    draft: false,
                    prerelease: false,
                })
                .collect();
            let (latest, version) = latest_release(&releases, IBUS_PREFIXES, None).unwrap();
            assert_eq!(latest.html_url, format!("/tag/{expected}"));
            let (install, _) = latest_release(&releases, IBUS_PREFIXES, Some(version)).unwrap();
            assert_eq!(install.tag_name, expected);
        }
    }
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

#[derive(Deserialize)]
struct UpdateRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

const IBUS_PREFIXES: &[&str] = &["ibus-v", "lin-v"];

fn latest_release<'a>(
    releases: &'a [UpdateRelease],
    prefixes: &[&str],
    requested: Option<&str>,
) -> Option<(&'a UpdateRelease, &'a str)> {
    releases
        .iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            let (rank, version) = prefixes
                .iter()
                .enumerate()
                .find_map(|(i, prefix)| r.tag_name.strip_prefix(prefix).map(|v| (i, v)))?;
            if requested.is_some_and(|v| v != version) {
                return None;
            }
            let numbers = if prefixes == IBUS_PREFIXES {
                let parsed = semver::Version::parse(version).ok()?;
                if !parsed.pre.is_empty() {
                    return None;
                }
                vec![parsed.major, parsed.minor, parsed.patch]
            } else {
                normalize_version(version)
            };
            Some(((numbers, std::cmp::Reverse(rank)), (r, version)))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, release)| release)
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
    let client = match update_network::client() {
        Ok(client) => client,
        Err(error) => return update_check_failure(bundled_update, error),
    };
    let releases: Vec<UpdateRelease> = match update_network::releases(&client).await {
        Ok(releases) => releases,
        Err(error) => return update_check_failure(bundled_update, error),
    };
    let mut lines = Vec::new();
    let mut update_url: Option<String> = None;

    // Desktop assistants have a separate release and install path from the input method.
    let current_str = env!("CARGO_PKG_VERSION");
    let current = normalize_version(current_str);
    let mut companion_version: Option<String> = None;
    match latest_release(&releases, &["companion-v"], None) {
        Some((_, ver_str)) if normalize_version(ver_str) > current => {
            // Windows replaces the executable; Unix activates a verified user-owned bundle.
            if cfg!(target_os = "windows") || cfg!(unix) && user_update_supported() {
                lines.push(format!("助手：发现新版本 {ver_str}（当前 {current_str}）"));
                companion_version = Some(ver_str.to_owned());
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
        info.companion_version = companion_version;
        return info;
    }

    // 本机输入法（三端都有版本探测渠道了）
    let mut can_install = false;
    let mut ime_tag = None;
    let mut ime_version: Option<String> = None;
    {
        let prefixes = ime_tag_prefixes();
        match installed_ime_version() {
            Some(installed) => match latest_release(&releases, prefixes, None) {
                Some((release, ver_str))
                    if normalize_version(ver_str) > normalize_version(&installed) =>
                {
                    lines.push(format!("输入法：发现新版本 {ver_str}（当前 {installed}）"));
                    update_url = Some(release.html_url.clone());
                    #[cfg(target_os = "macos")]
                    {
                        can_install = std::path::Path::new(MAC_IME).is_file();
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        can_install = true;
                    }
                    if prefixes == IBUS_PREFIXES {
                        ime_tag = Some(release.tag_name.clone());
                    }
                    ime_version = Some(ver_str.to_owned());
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
        ime_tag,
        companion_version,
    }
}

/// Read-only download probe for the user's Windows network; never replaces a binary.
#[tauri::command]
async fn verify_update_download() -> UiSummary {
    #[cfg(not(target_os = "windows"))]
    {
        UiSummary {
            ok: false,
            text: "本平台的助手随输入法更新送达".into(),
        }
    }
    #[cfg(target_os = "windows")]
    {
        let result = async {
            #[derive(Deserialize)]
            struct Release {
                tag_name: String,
                draft: bool,
                prerelease: bool,
            }
            let client = update_network::client()?;
            let releases: Vec<Release> = update_network::releases(&client).await?;
            let version = releases
                .iter()
                .filter(|r| !r.draft && !r.prerelease)
                .filter_map(|r| r.tag_name.strip_prefix("companion-v"))
                .filter(|v| update_network::valid_version(v))
                .max_by_key(|v| normalize_version(v))
                .ok_or("没有可用于验证的正式助手版本")?;
            let directory = std::env::temp_dir().join(format!(
                "qiwo-update-probe-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            let downloaded = update_network::companion_download(version, &directory).await;
            let _ = tokio::fs::remove_dir_all(&directory).await;
            downloaded?;
            Ok::<_, String>(format!(
                "助手 {version} 的更新下载验证通过：清单、大小与 SHA-256 均一致，现有版本未替换"
            ))
        }
        .await;
        match result {
            Ok(text) => UiSummary { ok: true, text },
            Err(text) => UiSummary { ok: false, text },
        }
    }
}

/// Independently update the desktop assistant; preserve the input method and user data.
#[tauri::command]
async fn self_update(version: String) -> UiSummary {
    static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let Ok(_gate) = GATE.try_lock() else {
        return UiSummary {
            ok: false,
            text: "助手更新正在进行".into(),
        };
    };
    let Ok(_task) = sync_gate().try_lock() else {
        return UiSummary {
            ok: false,
            text: "请等待同步或内容任务完成后更新助手".into(),
        };
    };
    if !update_network::valid_version(&version)
        || normalize_version(&version) <= normalize_version(env!("CARGO_PKG_VERSION"))
    {
        return UiSummary {
            ok: false,
            text: "请更新到已发布的更新版本".into(),
        };
    }
    SELF_UPDATING.store(true, std::sync::atomic::Ordering::Release);
    struct Finish;
    impl Drop for Finish {
        fn drop(&mut self) {
            SELF_UPDATING.store(false, std::sync::atomic::Ordering::Release);
        }
    }
    let _finish = Finish;
    #[cfg(unix)]
    {
        if !user_update::supported() {
            return UiSummary {
                ok: false,
                text: "本平台尚无独立助手附件".into(),
            };
        }
        match user_update::install(version).await {
            Ok(text) => {
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(800));
                    std::process::exit(0);
                });
                UiSummary { ok: true, text }
            }
            Err(text) => UiSummary { ok: false, text },
        }
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        UiSummary {
            ok: false,
            text: "本平台尚不支持独立助手更新".into(),
        }
    }
    #[cfg(target_os = "windows")]
    {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                return UiSummary {
                    ok: false,
                    text: format!("定位自身失败：{e}"),
                }
            }
        };
        let Some(directory) = exe.parent() else {
            return UiSummary {
                ok: false,
                text: "定位助手目录失败".into(),
            };
        };
        let staging = directory.join(format!(".qiwo-assistant-update-{}", std::process::id()));
        let staged = match update_network::companion_download(&version, &staging).await {
            Ok(staged) => staged,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&staging);
                return UiSummary {
                    ok: false,
                    text: error,
                };
            }
        };
        // Only a completely downloaded and verified inode can replace the running executable.
        let aside = exe.with_file_name(format!("qiwo-companion-{}.self.old", std::process::id()));
        if let Err(error) = update_network::replace_verified(&exe, &staged, &aside) {
            let _ = std::fs::remove_dir_all(&staging);
            return UiSummary {
                ok: false,
                text: error,
            };
        }
        if let Err(error) = std::process::Command::new(&exe).spawn() {
            let rollback =
                std::fs::rename(&exe, &staged).and_then(|_| std::fs::rename(&aside, &exe));
            let _ = std::fs::remove_dir_all(&staging);
            return UiSummary {
                ok: false,
                text: format!(
                    "启动新版失败（{}）；{}",
                    error.kind(),
                    if rollback.is_ok() {
                        "已恢复旧版"
                    } else {
                        "旧版保留在 .self.old 文件，请恢复"
                    }
                ),
            };
        }
        let _ = std::fs::remove_dir_all(&staging);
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

#[cfg(all(unix, not(target_os = "macos")))]
const IBUS_VERSIONS: [&str; 2] = ["/usr/share/qiwo/VERSION", "/usr/local/share/qiwo/VERSION"];

#[cfg(target_os = "macos")]
const MAC_IME: &str = "/Library/Input Methods/Qiwo.app/Contents/MacOS/Qiwo";

fn ime_tag_prefixes() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &["win-v"]
    }
    #[cfg(target_os = "macos")]
    {
        &["mac-v"]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        IBUS_PREFIXES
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
    // 版本，不是产品版本。所以 qiwo-ibus 的 CMake 装一个纯文本文件专门给这里读。
    //
    // 顺带一提：在装这个文件之前，引擎编进去的版本一直是上游 ibus-rime 的
    // 2.0.0，就算读到了也会得出「本地比 lin-v0.1.0 新」。
    for path in IBUS_VERSIONS {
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
    let fallback = "也可在输入法菜单栏托盘点「检查更新」";
    if !std::path::Path::new(MAC_IME).is_file() {
        return Err(format!("未找到齐我输入法程序，{fallback}"));
    }
    let status = std::process::Command::new(MAC_IME)
        .arg("--check-updates")
        .status()
        .map_err(|error| format!("无法启动齐我输入法更新器（{error}），{fallback}"))?;
    if !status.success() {
        return Err(format!("齐我输入法更新器退出异常（{status}），{fallback}"));
    }
    Ok("已唤起齐我输入法更新窗口，请按弹窗提示完成升级".into())
}

/// Windows：下载对应 tag 的安装包并启动（NSIS 自行请求 UAC；升级免重启），
/// 不再让用户跳浏览器手动下载。
#[cfg(target_os = "windows")]
async fn install_ime_update_impl(version: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
        size: u64,
        digest: Option<String>,
    }
    #[derive(Deserialize)]
    struct Release {
        assets: Vec<Asset>,
    }

    let tag = format!("win-v{version}");
    let client = update_network::client()?;
    let rel: Release = update_network::release(&client, &tag).await?;

    let asset = rel
        .assets
        .iter()
        .find(|a| a.name.ends_with("-installer.exe"))
        .ok_or_else(|| format!("{tag} 里没有安装包"))?;
    let work = std::env::temp_dir().join(format!("qiwo-update-{version}"));
    std::fs::create_dir_all(&work).map_err(|e| format!("建临时目录失败：{e}"))?;
    let installer = work.join(&asset.name);
    update_network::download(
        &client,
        &asset.browser_download_url,
        &installer,
        &update_network::asset_digest(asset.size, asset.digest.as_deref())?,
    )
    .await?;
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
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
        size: u64,
        digest: Option<String>,
    }
    #[derive(Deserialize)]
    struct Release {
        assets: Vec<Asset>,
    }

    let client = update_network::client()?;
    let input = version;
    let tag;
    let version;
    if let Some(v) = IBUS_PREFIXES
        .iter()
        .find_map(|prefix| input.strip_prefix(prefix))
    {
        semver::Version::parse(v).map_err(|e| e.to_string())?;
        tag = input.to_owned();
        version = v;
    } else {
        // Older callers pass only the version.
        let releases: Vec<UpdateRelease> = update_network::releases(&client).await?;
        let (release, _) = latest_release(&releases, IBUS_PREFIXES, Some(input))
            .ok_or_else(|| format!("找不到 IBus {input} 的正式发布"))?;
        tag = release.tag_name.clone();
        version = input;
    }
    let rel: Release = update_network::release(&client, &tag).await?;

    let asset = rel
        .assets
        .iter()
        .find(|a| a.name.ends_with(".tar.gz"))
        .ok_or_else(|| format!("{tag} 里没有 tar.gz 安装包"))?;

    let work = std::env::temp_dir().join(format!("qiwo-update-{version}"));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| format!("建临时目录失败：{e}"))?;
    let tarball = work.join(&asset.name);
    update_network::download(
        &client,
        &asset.browser_download_url,
        &tarball,
        &update_network::asset_digest(asset.size, asset.digest.as_deref())?,
    )
    .await?;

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
    if std::env::args().any(|a| a == "--assistant-version") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }
    #[cfg(target_os = "macos")]
    user_update::delegate();
    #[cfg(all(unix, not(target_os = "macos")))]
    if fcitx_install::packaged(std::env::current_exe().ok().as_deref())
        || user_update::current_managed()
        || !std::path::Path::new(fcitx_update::HELPER).exists()
    {
        user_update::delegate();
    }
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
        .setup(|_app| {
            #[cfg(unix)]
            user_update::signal_ready().map_err(std::io::Error::other)?;
            ai_fallback::initialize();
            Ok(())
        })
        .on_window_event(|_window, _event| {
            if SELF_UPDATING.load(std::sync::atomic::Ordering::Acquire) {
                if let tauri::WindowEvent::CloseRequested { api, .. } = _event {
                    api.prevent_close();
                }
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            if is_fcitx() && fcitx_update::in_progress() {
                if let tauri::WindowEvent::CloseRequested { api, .. } = _event {
                    api.prevent_close();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            ai_fallback::ai_fallback_get_config,
            ai_fallback::ai_fallback_save_config,
            ai_fallback::ai_fallback_test_connection,
            ai_fallback::ai_fallback_rewrite,
            frontend_info,
            fcitx_status,
            fcitx_cancel,
            load_config,
            save_config,
            run_sync,
            sync_state::sync_pending_state,
            sync_state::cancel_native_sync,
            sync_state::merge_pending_sync,
            inspect_sync_content,
            cleanup::preview_sync_cleanup,
            cleanup::execute_sync_cleanup,
            cleanup::cancel_sync_cleanup,
            probe,
            optional_dicts::optional_dicts_list,
            optional_dicts::optional_dicts_install,
            optional_dicts::optional_dicts_uninstall,
            optional_dicts::optional_dicts_apply,
            typing_features::grammar_model_status,
            typing_features::grammar_model_install_online,
            typing_features::grammar_model_import_local,
            typing_features::grammar_model_uninstall,
            typing_features::fuzzy_pinyin_get,
            typing_features::fuzzy_pinyin_set,
            typing_features::hotwords_status,
            typing_features::hotwords_check_update,
            typing_features::hotwords_update_from_archive,
            redeploy,
            rime_dir_display,
            check_update,
            install_ime_update,
            fcitx_update_status,
            restart_fcitx_assistant,
            self_update,
            verify_update_download,
            startup_action,
            open_url
        ])
        .build(tauri::generate_context!())
        .expect("error while building qiwo companion")
        .run(|_, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                tauri::async_runtime::block_on(ai_fallback::shutdown());
            }
        });
}
