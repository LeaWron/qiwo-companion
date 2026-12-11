// Qiwo desktop companion — 齐我输入法桌面伴随应用
// WebDAV 同步配置 + 手动/自动同步 + 托盘常驻 + 更新检查。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::OnceLock;
mod app_update;
mod config;
mod sync_commands;
#[cfg(all(unix, not(target_os = "macos")))]
use app_update::{UpdateInfo, IBUS_VERSIONS};
#[cfg(all(unix, not(target_os = "macos")))]
use config::WebDavConfig;
use config::{platform_load, rime_user_dir};
#[cfg(windows)]
use sync_commands::find_qiwo_deployer;
use sync_commands::{desktop_frontend, redeploy, rime_dir_display, sync_gate, UiSummary};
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

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn frontend_info() -> Result<serde_json::Value, String> {
    blocking(frontend_info_blocking).await
}
fn frontend_info_blocking() -> Result<serde_json::Value, String> {
    let sync_supported = native_management::sync_apply_supported();
    let cleanup_supported = native_management::cleanup_supported();
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        let info = fcitx::info()?;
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
        "verifyDownloadSupported": cfg!(windows), "userDir": rime_user_dir(), "companionVersion": env!("CARGO_PKG_VERSION"),
        "imeVersion": app_update::installed_ime_version(), "cleanupSupported": cleanup_supported, "syncApplySupported": sync_supported,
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
async fn restart_fcitx_assistant(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_work(move || fcitx_update::restart(&app)).await?;
    }
    let _ = app;
    Err("当前不是 Fcitx5 系统更新环境".into())
}

#[cfg(windows)]
fn shell_open(target: &std::ffi::OsStr) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }
    let target: Vec<_> = target.encode_wide().chain(Some(0)).collect();
    let null = std::ptr::null();
    let open: Vec<u16> = "open\0".encode_utf16().collect();
    let result = unsafe { ShellExecuteW(0, open.as_ptr(), target.as_ptr(), null, null, 1) };
    if result > 32 {
        Ok(())
    } else {
        Err(format!("无法打开目标 ({result})"))
    }
}

fn https_url(raw: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw).map_err(|_| "链接无效")?;
    let authority = raw
        .split_once("://")
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next());
    if raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.scheme() != "https"
        || authority.is_none_or(str::is_empty)
        || raw.contains('\\')
        || url.host().is_none()
    {
        return Err("仅允许有效的 HTTPS 链接".into());
    }
    Ok(url)
}
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    let url = https_url(&url)?.to_string();
    #[cfg(windows)]
    let result = shell_open(url.as_ref());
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
    app_update::cleanup_old_self();
    register_companion_path();
    tauri::Builder::default()
        .setup(|_app| {
            #[cfg(unix)]
            user_update::signal_ready().map_err(std::io::Error::other)?;
            ai_fallback::initialize();
            Ok(())
        })
        .on_window_event(|_window, _event| {
            if app_update::SELF_UPDATING.load(std::sync::atomic::Ordering::Acquire) {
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
            config::load_config,
            config::save_config,
            sync_commands::run_sync,
            sync_state::sync_pending_state,
            sync_state::cancel_native_sync,
            sync_state::merge_pending_sync,
            sync_commands::inspect_sync_content,
            cleanup::preview_sync_cleanup,
            cleanup::execute_sync_cleanup,
            cleanup::cancel_sync_cleanup,
            sync_commands::probe,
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
            sync_commands::redeploy,
            sync_commands::rime_dir_display,
            app_update::check_update,
            app_update::install_ime_update,
            fcitx_update_status,
            restart_fcitx_assistant,
            app_update::self_update,
            app_update::verify_update_download,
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

#[cfg(test)]
mod tests {
    use super::https_url;
    #[test]
    fn external_links_require_an_https_authority_and_no_whitespace() {
        assert!(https_url("https://example.org/update?a=1&b=2").is_ok());
        for raw in [
            "http://example.org",
            "file:///tmp/data",
            "https://",
            "https:///path",
            "https:example.org?q=://host",
            "https://x/a b",
            "https://x/\n",
            "https://x/\u{7f}",
        ] {
            assert!(https_url(raw).is_err(), "{raw:?}");
        }
    }
}
