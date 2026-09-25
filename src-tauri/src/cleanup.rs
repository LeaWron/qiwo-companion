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
            if !super::fcitx::managed_capable() {
                return Err("请重启新版 fcitx5 试用环境后再清理".into());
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
    Err("此版本仅支持通过 fcitx5 原生任务清理；当前平台可继续只读查看".into())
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

#[tauri::command]
pub async fn execute_sync_cleanup(id: String, other_sync_paused: bool) -> Result<Report, String> {
    if !other_sync_paused {
        return Err("请先暂停其他设备同步并核对清理范围".into());
    }
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("清理任务 ID 无效".into());
    }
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
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let task_id = id.clone();
        super::fcitx_work(move || super::fcitx::managed_run(&task_id)).await??;
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    return Err("此平台尚未接入清理任务".into());
    let bytes = local::read(
        &request.rime_user_dir,
        &format!(".qiwo-sync/cleanup-backups/{id}/result.json"),
        4 * 1024 * 1024,
    )
    .map_err(|_| "清理结果未确认，请等待任务结束后重新扫描")?;
    serde_json::from_slice(&bytes).map_err(|_| "清理结果无法读取，请重新扫描".into())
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
