// Qiwo desktop companion — 齐我输入法桌面伴随应用
// 首个功能切片：WebDAV 同步配置（与各端共用 rime/.qiwo-sync/webdav.ini）+ 手动同步。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::path::PathBuf;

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

fn webdav_ini_path() -> PathBuf {
    rime_user_dir().join(".qiwo-sync").join("webdav.ini")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WebDavConfig {
    server_url: String,
    remote_path: String,
    username: String,
    password: String,
    device_id: String,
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

#[tauri::command]
fn load_config() -> WebDavConfig {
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

#[tauri::command]
fn save_config(config: WebDavConfig) -> Result<(), String> {
    let path = webdav_ini_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = format!(
        "[webdav]\nserver_url={}\nremote_path={}\nusername={}\npassword={}\ndevice_id={}\n",
        config.server_url, config.remote_path, config.username, config.password, config.device_id
    );
    fs::write(&path, text).map_err(|e| e.to_string())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UiSummary {
    ok: bool,
    text: String,
}

#[tauri::command]
async fn run_sync(mode: String, config: WebDavConfig) -> UiSummary {
    let Some(remote_url) = config.remote_url() else {
        return UiSummary {
            ok: false,
            text: "尚未配置服务器地址".into(),
        };
    };
    // 「立即同步」在检测到齐我输入法已安装时，委托 QiwoDeployer /sync：
    // 它进程内持有 librime，编排完整四步曲（sync_user_data 导出 → WebDAV
    // 双向 → sync_user_data 合并 → deploy），并读取同一份 webdav.ini。
    // companion 直连 SyncEngine 只覆盖文件层，作为未安装齐我时的退化路径。
    if mode == "sync" {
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
    let mode = match mode.as_str() {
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

#[cfg(not(target_os = "windows"))]
fn find_qiwo_deployer() -> Option<std::path::PathBuf> {
    None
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

#[cfg(not(target_os = "windows"))]
fn redeploy_frontend() -> Result<String, String> {
    Err("当前平台的自动重部署待接入".into())
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            load_config,
            save_config,
            run_sync,
            probe,
            redeploy,
            rime_dir_display
        ])
        .run(tauri::generate_context!())
        .expect("error while running qiwo companion");
}
