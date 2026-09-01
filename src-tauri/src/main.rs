// Qiwo desktop companion — 齐我输入法桌面伴随应用
// WebDAV 同步配置 + 手动/自动同步 + 托盘常驻 + 更新检查。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use qiwo_sync::sync_engine::SyncEngine;
use qiwo_sync::types::{Frontend, SyncMode, SyncRequest};
use serde::{Deserialize, Serialize};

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

#[cfg(not(target_os = "macos"))]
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

#[cfg(not(target_os = "macos"))]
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
fn load_config() -> WebDavConfig {
    platform_load()
}

#[tauri::command]
fn save_config(config: WebDavConfig) -> Result<(), String> {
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

#[tauri::command]
async fn probe(config: WebDavConfig) -> UiSummary {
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
                text: format!("{e:#}"),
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
            text: format!("连接失败：{e:#}"),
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
fn rime_dir_display() -> String {
    rime_user_dir().display().to_string()
}

/// 触发输入法前端重新部署，使同步下来的配置立即生效。
#[tauri::command]
fn redeploy() -> UiSummary {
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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    ok: bool,
    text: String,
    url: Option<String>,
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

#[tauri::command]
async fn check_update() -> UpdateInfo {
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        html_url: String,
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
                return UpdateInfo {
                    ok: false,
                    text: format!("解析发布列表失败：{e}"),
                    url: None,
                }
            }
        },
        Ok(r) => {
            return UpdateInfo {
                ok: false,
                text: format!("查询失败：HTTP {}", r.status()),
                url: None,
            }
        }
        Err(e) => {
            return UpdateInfo {
                ok: false,
                text: format!("网络错误：{e}"),
                url: None,
            }
        }
    };
    let latest_for = |prefix: &str| {
        releases
            .iter()
            .filter_map(|r| {
                r.tag_name
                    .strip_prefix(prefix)
                    .map(|v| (normalize_version(v), v.to_string(), r.html_url.clone()))
            })
            .max_by(|a, b| a.0.cmp(&b.0))
    };
    let mut lines = Vec::new();
    let mut update_url: Option<String> = None;

    // 助手自身
    let current = normalize_version(env!("CARGO_PKG_VERSION"));
    match latest_for("companion-v") {
        Some((ver, ver_str, url)) if ver > current => {
            lines.push(format!(
                "助手：发现新版本 {ver_str}（当前 {}）",
                env!("CARGO_PKG_VERSION")
            ));
            update_url.get_or_insert(url);
        }
        Some(_) => lines.push(format!("助手：已是最新（{}）", env!("CARGO_PKG_VERSION"))),
        None => lines.push("助手：尚无正式发布版本".into()),
    }

    // 本机输入法（三端都有版本探测渠道了）
    if let Some(tag_prefix) = ime_tag_prefix() {
        match installed_ime_version() {
            Some(installed) => match latest_for(tag_prefix) {
                Some((ver, ver_str, url)) if ver > normalize_version(&installed) => {
                    lines.push(format!("输入法：发现新版本 {ver_str}（当前 {installed}）"));
                    update_url.get_or_insert(url);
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
    register_companion_path();
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            load_config,
            save_config,
            run_sync,
            probe,
            redeploy,
            rime_dir_display,
            check_update,
            open_url
        ])
        .run(tauri::generate_context!())
        .expect("error while running qiwo companion");
}
