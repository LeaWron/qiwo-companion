//! Device residual cleanup in the existing DAV directory, serialized by Rime.
use qiwo_sync::{
    cleanup::{Plan, Report, Selection},
    lifecycle::{job::Job, local},
    types::{SyncMode, SyncRequest},
};
use serde_json::{json, Value};

async fn context() -> Result<SyncRequest, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if super::is_fcitx() {
        return super::fcitx_work(|| {
            if !super::fcitx::cleanup_capable() {
                return Err("请更新并重启齐我输入法本体后再清理".into());
            }
            let info = super::fcitx::info()?;
            let config = super::fcitx::probe_config(super::fcitx::load()?)?;
            Ok(SyncRequest {
                frontend: qiwo_sync::types::Frontend::IbusRime,
                rime_user_dir: info.user_dir,
                remote_url: config.remote_url(),
                username: Some(config.username),
                password: Some(config.password),
                device_id: info.device_id,
                mode: SyncMode::Sync,
                frost_dir: None,
                dry_run: false,
            })
        })
        .await?;
    }
    tauri::async_runtime::spawn_blocking(|| {
        if !super::native_management::cleanup_supported() {
            return Err(super::native_management::NEED_UPDATE.into());
        }
        let config = super::platform_load();
        let root = super::rime_user_dir();
        let id = qiwo_sync::installation::installed_device_id(&root).map_err(|e| e.to_string())?;
        Ok(SyncRequest {
            frontend: super::desktop_frontend(),
            rime_user_dir: root,
            remote_url: config.remote_url(),
            username: (!config.username.is_empty()).then_some(config.username),
            password: (!config.password.is_empty()).then_some(config.password),
            device_id: id,
            mode: SyncMode::Sync,
            frost_dir: None,
            dry_run: false,
        })
    })
    .await
    .map_err(|_| "输入法管理接口异常")?
}

#[tauri::command]
pub async fn preview_sync_cleanup(selection: Selection) -> Result<Value, String> {
    let request = context().await?;
    let plan = qiwo_sync::cleanup::preview(&request, selection)
        .await
        .map_err(|e| e.to_string())?;
    let job = Job::CleanupResiduals { plan: plan.clone() };
    local::atomic_write(
        &request.rime_user_dir,
        &format!(".qiwo-sync/managed-requests/{}.json", plan.id),
        &serde_json::to_vec(&job).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let backup_path = request
        .rime_user_dir
        .join(".qiwo-sync/cleanup-backups")
        .join(&plan.id);
    Ok(json!({"id":plan.id,"plan":plan,"backupPath":backup_path}))
}

pub(super) fn valid_task_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[tauri::command]
pub async fn execute_sync_cleanup(id: String, other_sync_paused: bool) -> Result<Report, String> {
    if !other_sync_paused {
        return Err("请先暂停其他设备同步并核对清理范围".into());
    }
    if !valid_task_id(&id) {
        return Err("清理任务 ID 无效".into());
    }
    let _gate = super::sync_gate()
        .try_lock()
        .map_err(|_| "请等待当前同步或清理任务结束")?;
    let request = context().await?;
    let bytes = local::read(
        &request.rime_user_dir,
        &format!(".qiwo-sync/managed-requests/{id}.json"),
        4 * 1024 * 1024,
    )
    .map_err(|e| e.to_string())?;
    let job: Job = serde_json::from_slice(&bytes).map_err(|_| "清理任务损坏，请重新预览")?;
    let Job::CleanupResiduals {
        plan: Plan { id: plan_id, .. },
    } = job
    else {
        return Err("空间迁移已取消，旧管理任务不能执行".into());
    };
    if plan_id != id {
        return Err("清理任务身份不一致".into());
    }
    let reply_path = local::safe_path(
        &request.rime_user_dir,
        &format!(".qiwo-sync/managed-requests/{id}.result.json"),
    )
    .map_err(|e| e.to_string())?;
    if reply_path.exists() {
        std::fs::remove_file(reply_path).map_err(|_| "无法清除旧任务响应")?;
    }
    let task_id = id.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        super::native_management::execute_cleanup(&task_id)
    })
    .await
    .map_err(|_| "输入法清理任务异常")?;
    if let Err(error) = outcome {
        if let Ok(bytes) = local::read(
            &request.rime_user_dir,
            &format!(".qiwo-sync/managed-requests/{id}.result.json"),
            65536,
        ) {
            if let Ok(reply) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(message) = reply["message"].as_str() {
                    return Err(message.into());
                }
            }
        }
        return Err(error);
    }
    let bytes = local::read(
        &request.rime_user_dir,
        &format!(".qiwo-sync/cleanup-backups/{id}/result.json"),
        4 * 1024 * 1024,
    )
    .map_err(|_| "清理结果未确认，请等待任务结束后重新扫描")?;
    serde_json::from_slice(&bytes).map_err(|_| "清理结果无法读取，请重新扫描".into())
}

#[tauri::command]
pub async fn cancel_sync_cleanup(id: String) -> Result<bool, String> {
    if !valid_task_id(&id) {
        return Err("清理任务 ID 无效".into());
    }
    let request = context().await?;
    let bytes = local::read(
        &request.rime_user_dir,
        &format!(".qiwo-sync/managed-requests/{id}.json"),
        4 * 1024 * 1024,
    )
    .map_err(|e| e.to_string())?;
    let job: Job = serde_json::from_slice(&bytes).map_err(|_| "管理任务损坏")?;
    if !matches!(job, Job::CleanupResiduals { ref plan } if plan.id == id) {
        return Err("清理任务身份不一致".into());
    }
    #[cfg(target_os = "linux")]
    if super::is_fcitx() {
        return super::fcitx_work(move || super::fcitx::cancel_managed(&id)).await?;
    }
    local::atomic_write(
        &request.rime_user_dir,
        &format!(".qiwo-sync/managed-requests/{id}.cancel"),
        b"",
    )
    .map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires disposable native fcitx test instance"]
    fn private_instance_cleanup() {
        let expected =
            std::path::PathBuf::from(std::env::var("QIWO_CLEANUP_TEST_PROFILE").unwrap());
        assert!(expected.ends_with("qiwo-fcitx5-companion/trial-autotest"));
        assert_eq!(
            super::super::fcitx::info().unwrap().user_dir,
            expected.join("data/fcitx5/rime")
        );
        super::super::FRONTEND_FCITX.set(true).unwrap();
        tauri::async_runtime::block_on(async {
            let actor = super::super::fcitx::info().unwrap().device_id;
            assert!(preview_sync_cleanup(Selection::Device { device_id: actor })
                .await
                .is_err());
            let preview = preview_sync_cleanup(Selection::Device {
                device_id: "old-device".into(),
            })
            .await
            .unwrap();
            let id = preview["id"].as_str().unwrap().to_owned();
            assert!(execute_sync_cleanup(id.clone(), false).await.is_err());
            let report = execute_sync_cleanup(id.clone(), true).await.unwrap();
            assert!(report.complete);
            assert!(report
                .remote_directories_deleted
                .contains(&"sync/old-device".into()));
            assert!(report
                .local_directories_removed
                .contains(&"sync/old-device".into()));
            assert!(report
                .remote_deleted
                .contains(&"sync/old-device/rime_frost.userdb.txt".into()));
            assert!(std::path::Path::new(&report.backup_path)
                .join("remote/sync/old-device/rime_frost.userdb.txt")
                .is_file());
            assert!(!expected
                .join("data/fcitx5/rime/.qiwo-sync/managed-v2.json")
                .exists());
            assert!(execute_sync_cleanup(id, true).await.is_err());
        });
    }
}
