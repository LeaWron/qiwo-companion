// Qiwo desktop companion — 齐我输入法桌面伴随应用
// WebDAV 同步配置 + 手动/自动同步 + 托盘常驻 + 更新检查。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use qiwo_sync::sync_engine::SyncEngine;
use qiwo_sync::types::{Frontend, SyncMode, SyncRequest};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};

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
    /// 自动同步间隔（分钟），0 = 关闭。macOS 上由输入法内建的自动同步负责。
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
        Some(format!("{}/{}", self.server_url.trim_end_matches('/'), path))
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

#[cfg(not(target_os = "macos"))]
fn platform_load() -> WebDavConfig {
    let mut config = WebDavConfig {
        remote_path: "qiwo-rime-sync".into(),
        ..Default::default()
    };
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
                    "password" => config.password = value,
                    "device_id" => config.device_id = value,
                    "auto_sync_minutes" => {
                        config.auto_sync_minutes = value.parse().unwrap_or(0)
                    }
                    _ => {}
                }
            }
        }
    }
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
    let text = format!(
        "[webdav]\nserver_url={}\nremote_path={}\nusername={}\npassword={}\ndevice_id={}\nauto_sync_minutes={}\n",
        config.server_url,
        config.remote_path,
        config.username,
        config.password,
        config.device_id,
        config.auto_sync_minutes
    );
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

// ---- 同步核心：手动按钮与自动同步循环共用 ----

struct SyncGate {
    running: tokio::sync::Mutex<()>,
    last_auto: std::sync::Mutex<Instant>,
}

fn sync_gate() -> &'static SyncGate {
    static GATE: OnceLock<SyncGate> = OnceLock::new();
    GATE.get_or_init(|| SyncGate {
        running: tokio::sync::Mutex::new(()),
        last_auto: std::sync::Mutex::new(Instant::now()),
    })
}

async fn perform_sync(mode: &str, config: WebDavConfig) -> UiSummary {
    let summary = perform_sync_inner(mode, config).await;
    if summary.ok {
        // 任何成功同步（含手动）都重置自动同步计时，避免紧跟一次多余的自动同步
        *sync_gate().last_auto.lock().unwrap() = Instant::now();
    }
    summary
}

async fn perform_sync_inner(mode: &str, config: WebDavConfig) -> UiSummary {
    let Ok(_guard) = sync_gate().running.try_lock() else {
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
                            text: "已完成完整同步（词库快照导出/合并 + 配置 + 重新部署）"
                                .into(),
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
    match std::process::Command::new(app).arg("--webdav-sync").status() {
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
    let current = parse_version(env!("CARGO_PKG_VERSION"));
    let latest = releases
        .iter()
        .filter_map(|r| {
            r.tag_name
                .strip_prefix("companion-v")
                .map(|v| (parse_version(v), v.to_string(), r.html_url.clone()))
        })
        .max_by(|a, b| a.0.cmp(&b.0));
    match latest {
        Some((ver, ver_str, url)) if ver > current => UpdateInfo {
            ok: true,
            text: format!(
                "发现新版本 {ver_str}（当前 {}），点击「打开下载页」获取",
                env!("CARGO_PKG_VERSION")
            ),
            url: Some(url),
        },
        Some(_) => UpdateInfo {
            ok: true,
            text: format!("已是最新版本（{}）", env!("CARGO_PKG_VERSION")),
            url: None,
        },
        None => UpdateInfo {
            ok: true,
            text: "尚无助手的正式发布版本".into(),
            url: None,
        },
    }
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

// ---- 托盘与自动同步 ----

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let show = MenuItem::with_id(app, "show", "打开主界面", true, None::<&str>)?;
    let sync = MenuItem::with_id(app, "sync", "立即同步", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &sync, &quit])?;

    let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png"))?;
    TrayIconBuilder::with_id("main-tray")
        .icon(icon)
        .tooltip("齐我输入法助手")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "sync" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let summary = perform_sync("sync", platform_load()).await;
                    let _ = handle.emit("sync-result", &summary);
                });
            }
            "quit" => std::process::exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

/// 自动同步循环：每分钟检查一次配置的间隔是否到期。
/// macOS 上输入法本体已内建自动同步，companion 不再重复跑。
#[cfg(not(target_os = "macos"))]
fn spawn_auto_sync(handle: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let config = platform_load();
            if config.auto_sync_minutes == 0 {
                continue;
            }
            let due = {
                let last = sync_gate().last_auto.lock().unwrap();
                last.elapsed() >= Duration::from_secs(u64::from(config.auto_sync_minutes) * 60)
            };
            if !due {
                continue;
            }
            let summary = perform_sync("sync", config).await;
            *sync_gate().last_auto.lock().unwrap() = Instant::now();
            let _ = handle.emit("sync-result", &summary);
        }
    });
}

#[cfg(target_os = "macos")]
fn spawn_auto_sync(_handle: tauri::AppHandle) {}

fn main() {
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
        .setup(|app| {
            setup_tray(app)?;
            spawn_auto_sync(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            // 关窗驻留托盘，退出走托盘菜单
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running qiwo companion");
}
