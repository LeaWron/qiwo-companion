use crate::{
    blocking,
    config::{rime_user_dir, WebDavConfig},
    is_fcitx, native_management,
};
#[cfg(all(unix, not(target_os = "macos")))]
use crate::{fcitx, fcitx_work};
use qiwo_sync::sync_engine::SyncEngine;
use qiwo_sync::types::{Frontend, SyncMode, SyncRequest};
use serde::Serialize;
use std::sync::OnceLock;
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UiSummary {
    pub(crate) ok: bool,
    pub(crate) text: String,
}

// ---- 同步核心（定时执行在输入法本体，companion 只有手动路径）----

pub(crate) fn sync_gate() -> &'static tokio::sync::Mutex<()> {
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
    let (user_dir, actor) = match tauri::async_runtime::spawn_blocking(move || {
        let root = rime_user_dir();
        let actor = qiwo_sync::installation::installed_device_id(&root).unwrap_or(config.device_id);
        (root, actor)
    })
    .await
    {
        Ok(value) => value,
        Err(_) => {
            return UiSummary {
                ok: false,
                text: "无法读取同步设备标识".into(),
            }
        }
    };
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
pub(crate) async fn run_sync(mode: String, config: WebDavConfig) -> UiSummary {
    perform_sync(&mode, config).await
}

/// Inventory never calls platform_load/save or the sync engine: those paths
/// may migrate settings, create directories, change identity or deploy Rime.
#[tauri::command]
pub(crate) async fn inspect_sync_content(
    config: WebDavConfig,
) -> Result<qiwo_sync::inventory::Inventory, String> {
    let (config, user_dir) = {
        blocking(move || {
            #[cfg(all(unix, not(target_os = "macos")))]
            if is_fcitx() {
                let info = fcitx::info()?;
                let mut config = fcitx::probe_config(config)?;
                config.device_id = info.device_id;
                return Ok((config, info.user_dir));
            }
            let root = rime_user_dir();
            let mut config = config;
            if let Ok(actor) = qiwo_sync::installation::installed_device_id(&root) {
                config.device_id = actor;
            }
            Ok((config, root))
        })
        .await?
    };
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
pub(crate) async fn probe(config: WebDavConfig) -> UiSummary {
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

pub(crate) fn desktop_frontend() -> Frontend {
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
pub(crate) async fn rime_dir_display() -> Result<String, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_fcitx() {
        return Ok(fcitx_work(fcitx::info)
            .await??
            .user_dir
            .display()
            .to_string());
    }
    blocking(|| Ok(rime_user_dir().display().to_string())).await
}

/// Explicit deployment, serialized by the native host and acknowledged by batch.
#[tauri::command]
pub(crate) async fn redeploy() -> UiSummary {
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
pub(crate) fn find_qiwo_deployer() -> Option<std::path::PathBuf> {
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
