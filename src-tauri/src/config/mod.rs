use crate::{blocking, is_fcitx};
#[cfg(all(unix, not(target_os = "macos")))]
use crate::{fcitx, fcitx_work};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod win;
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) use linux::platform_load;
#[cfg(all(unix, not(target_os = "macos")))]
use linux::platform_save;
#[cfg(target_os = "macos")]
pub(crate) use macos::platform_load;
#[cfg(target_os = "macos")]
use macos::platform_save;
#[cfg(windows)]
pub(crate) use win::platform_load;
#[cfg(windows)]
use win::platform_save;
/// 平台默认 Rime 用户目录（D10：沿用 Rime 生态约定，不 Qiwo 化）。
pub(crate) fn rime_user_dir() -> PathBuf {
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
pub(crate) struct WebDavConfig {
    pub(crate) server_url: String,
    pub(crate) remote_path: String,
    pub(crate) username: String,
    pub(crate) password: String,
    pub(crate) device_id: String,
    /// 自动同步间隔（分钟），0 = 关闭。定时执行方是输入法本体：
    /// Windows 为 QiwoServer（每分钟自检 INI，改动即时生效），macOS 为
    /// Qiwo.app 内建 autoSync；companion 只负责读写该设置。
    #[serde(default)]
    pub(crate) auto_sync_minutes: u32,
}

impl WebDavConfig {
    pub(crate) fn remote_url(&self) -> Option<String> {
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

fn atomic_config(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("无效配置路径")?)
        .map_err(|e| e.to_string())?;
    temp.write_all(bytes)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    temp.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn load_config() -> Result<WebDavConfig, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_work(fcitx::load).await?;
    }
    tauri::async_runtime::spawn_blocking(platform_load)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn save_config(config: WebDavConfig) -> Result<(), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return fcitx_work(move || fcitx::save(&config)).await?;
    }
    blocking(move || platform_save(&config)).await
}
