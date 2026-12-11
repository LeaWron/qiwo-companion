use super::*;
use std::fs;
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
        use std::io::Write;
        use std::process::{Command, Stdio};
        if password.is_empty() {
            return Ok(());
        }
        let hex: String = password.bytes().map(|b| format!("{b:02x}")).collect();
        let mut child = Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let write = writeln!(
            child.stdin.take().ok_or("无法连接钥匙串")?,
            "add-generic-password -U -s {KEYCHAIN_SERVICE} -a {KEYCHAIN_ACCOUNT} -X {hex}"
        );
        let status = child.wait().map_err(|e| e.to_string())?;
        write.map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err("钥匙串写入失败".into())
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn platform_load() -> WebDavConfig {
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
pub(crate) fn platform_save(config: &WebDavConfig) -> Result<(), String> {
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
    let mut bytes = Vec::new();
    plist::to_writer_xml(&mut bytes, &settings).map_err(|e| e.to_string())?;
    atomic_config(&path, &bytes)?;
    mac_config::keychain_write_password(&config.password)
}
