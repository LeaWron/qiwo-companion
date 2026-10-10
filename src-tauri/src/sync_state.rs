use qiwo_sync::changes::{self, PendingState};
use std::path::PathBuf;

fn root() -> Result<PathBuf, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if super::is_fcitx() {
        return super::fcitx::info().map(|info| info.user_dir);
    }
    Ok(super::rime_user_dir())
}

#[tauri::command]
pub async fn sync_pending_state() -> Result<PendingState, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let root = root()?;
        if !root.is_dir() {
            return Ok(PendingState::default());
        }
        changes::state(&root)
            .map_err(|_| "无法读取同步状态；保留待合并及待部署记录，请检查本机状态文件".into())
    })
    .await
    .map_err(|_| "同步状态读取任务异常")?
}

#[tauri::command]
pub async fn cancel_native_sync(id: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = root()?;
        changes::native_task(&root, Some(&id), None, true)
            .map_err(|_| "任务已结束或已改变，请刷新后再操作")?;
        #[cfg(all(unix, not(target_os = "macos")))]
        if super::is_fcitx() {
            return super::fcitx::cancel();
        }
        Ok(true)
    })
    .await
    .map_err(|_| "取消请求异常")?
}

#[tauri::command]
pub async fn merge_pending_sync() -> super::UiSummary {
    let Ok(_guard) = super::sync_gate().try_lock() else {
        return super::UiSummary {
            ok: false,
            text: "另一项同步或内容任务正在进行".into(),
        };
    };
    tauri::async_runtime::spawn_blocking(|| super::native_management::sync_action("merge"))
        .await
        .unwrap_or_else(|_| super::UiSummary {
            ok: false,
            text: "合并任务异常，请查看待合并状态".into(),
        })
}
