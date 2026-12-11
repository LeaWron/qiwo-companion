use std::path::Path;

pub fn packaged(exe: Option<&Path>) -> bool {
    matches!(
        exe.and_then(Path::to_str),
        Some("/usr/bin/qiwo-companion" | "/usr/lib/qiwo-fcitx5/qiwo-companion")
    )
}

pub fn system_install(exe: Option<&Path>, managed: bool, helper: Option<(bool, u32, u32)>) -> bool {
    (packaged(exe) || managed)
        && helper.is_some_and(|(file, uid, mode)| {
            file && uid == 0 && mode & 0o022 == 0 && mode & 0o111 != 0
        })
}

pub fn infer_frontend(installed: bool, legacy_versions: [&Path; 2]) -> bool {
    installed
        && legacy_versions
            .iter()
            .all(|p| matches!(p.try_exists(), Ok(false)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_packaged_or_managed_with_safe_helper() {
        let helper = Some((true, 0, 0o755));
        for name in [
            "/usr/bin/qiwo-companion",
            "/usr/lib/qiwo-fcitx5/qiwo-companion",
        ] {
            let path = Some(Path::new(name));
            assert!(system_install(path, false, helper));
            for unsafe_helper in [
                None,
                Some((false, 0, 0o755)),
                Some((true, 501, 0o755)),
                Some((true, 0, 0o775)),
                Some((true, 0, 0o757)),
                Some((true, 0, 0o644)),
            ] {
                assert!(!system_install(path, false, unsafe_helper));
            }
        }
        let sandbox = Some(Path::new("/tmp/trial/qiwo-companion"));
        assert!(!system_install(sandbox, false, helper));
        assert!(system_install(
            Some(Path::new("/home/demo/managed/qiwo-companion")),
            true,
            helper
        ));
    }

    #[test]
    fn implicit_selection_requires_both_ibus_markers_absent() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("system-version");
        let second = dir.path().join("local-version");
        let markers = [first.as_path(), second.as_path()];
        assert!(!infer_frontend(false, markers));
        assert!(infer_frontend(true, markers));
        for path in markers {
            std::fs::write(path, "").unwrap();
            assert!(!infer_frontend(true, markers));
            std::fs::remove_file(path).unwrap();
        }
    }
}
