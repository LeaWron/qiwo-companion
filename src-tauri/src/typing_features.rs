use super::update_network::{self as net, AssetDigest};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
use tempfile::TempDir;

const MODEL: &str = "wanxiang-lts-zh-hans.gram";
const CONFIG: &str = "qiwo_grammar.yaml";
const MODEL_SIZE: u64 = 383928364;
const MODEL_HASH: &str = "9dee9f9135e46dd953cfd4d233d566d839f2447738503d6047211b2313ef8bf6";
const MODEL_URL: &str =
    "https://github.com/amzxyz/rime-wanxiang-data/releases/download/LTS/wanxiang-lts-zh-hans.gram";
const GRAMMAR: &str = "grammar:\n  language: wanxiang-lts-zh-hans\n  collocation_max_length: 6\n  collocation_min_length: 2\n  collocation_penalty: -14\n  non_collocation_penalty: -6\n  weak_collocation_penalty: -100\n  rear_penalty: -18\n";
type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub(super) async fn directory() -> Result<PathBuf> {
    super::rime_dir_display().await.map(PathBuf::from)
}
pub(super) fn stage(dir: &Path) -> Result<TempDir> {
    fs::create_dir_all(dir).map_err(err)?;
    tempfile::tempdir_in(dir).map_err(err)
}
pub(super) fn lock() -> Result<tokio::sync::MutexGuard<'static, ()>> {
    super::sync_gate()
        .try_lock()
        .map_err(|_| "另一项维护任务正在进行".into())
}
pub(super) async fn deploy() -> Result<()> {
    let result =
        tauri::async_runtime::spawn_blocking(|| super::native_management::sync_action("deploy"))
            .await
            .map_err(err)?;
    if result.ok {
        Ok(())
    } else {
        Err(format!("文件已保存，请重试重新部署：{}", result.text))
    }
}

// Prepare rollback copies before replacing any destination. All names are internal constants.
fn publish(dir: &Path, staging: &Path, names: &[&str], remove: &[&str]) -> Result<()> {
    let backups = stage(dir)?;
    for name in names {
        let dest = dir.join(name);
        match fs::symlink_metadata(&dest) {
            Ok(m) if m.is_file() => {
                fs::hard_link(dest, backups.path().join(name)).map_err(err)?;
            }
            Ok(_) => return Err(format!("目标不是常规文件：{name}")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(err(e)),
        }
    }
    for (i, name) in names.iter().enumerate() {
        let dest = dir.join(name);
        let result = if remove.contains(name) {
            if backups.path().join(name).exists() {
                fs::remove_file(dest)
            } else {
                Ok(())
            }
        } else {
            fs::rename(staging.join(name), dest)
        };
        if let Err(e) = result {
            for previous in names[..i].iter().rev() {
                let backup = backups.path().join(previous);
                let dest = dir.join(previous);
                if backup.exists() {
                    fs::rename(backup, dest)
                } else {
                    fs::remove_file(dest)
                }
                .map_err(err)?;
            }
            return Err(err(e));
        }
    }
    Ok(())
}
fn optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(err(e)),
    }
}
#[derive(Serialize)]
pub struct ModelStatus {
    installed: bool,
    enabled: bool,
    size: u64,
    config_size: u64,
}
fn shared_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        super::find_qiwo_deployer()?
            .parent()
            .map(|p| p.join("data"))
    }
    #[cfg(target_os = "macos")]
    {
        Some(PathBuf::from(
            "/Library/Input Methods/Qiwo.app/Contents/SharedSupport",
        ))
    }
    #[cfg(target_os = "linux")]
    {
        let frontend = if super::is_fcitx() {
            "qiwo-fcitx5/rime-data"
        } else {
            "qiwo/rime-data"
        };
        [
            Path::new("/usr/share").join(frontend),
            Path::new("/usr/local/share").join(frontend),
            PathBuf::from("/usr/share/rime-data"),
        ]
        .into_iter()
        .find(|dir| dir.join("rime_frost.schema.yaml").is_file())
    }
}

fn model_size(dir: &Path) -> Result<Option<u64>> {
    match fs::metadata(dir.join(MODEL)) {
        Ok(m) if m.is_file() => Ok(Some(m.len())),
        Ok(_) => Err(format!("模型路径不是文件：{}", dir.join(MODEL).display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(err(e)),
    }
}

fn model_status(dir: &Path, shared: Option<&Path>) -> Result<ModelStatus> {
    let mut size = None;
    let mut config = None;
    for root in std::iter::once(dir).chain(shared) {
        if size.is_none() {
            size = model_size(root)?;
        }
        if config.is_none() {
            config = optional(&root.join(CONFIG))?;
        }
    }
    let config = config.unwrap_or_default();
    let yaml: serde_yaml::Value = serde_yaml::from_slice(&config).map_err(err)?;
    Ok(ModelStatus {
        installed: size.is_some(),
        enabled: size.unwrap_or(0) > 0
            && yaml["grammar"]["language"].as_str() == Some("wanxiang-lts-zh-hans"),
        size: size.unwrap_or(0),
        config_size: config.len() as u64,
    })
}
#[tauri::command]
pub async fn grammar_model_status() -> Result<ModelStatus> {
    model_status(&directory().await?, shared_data_dir().as_deref())
}
fn activate(dir: &Path, temp: &Path) -> Result<()> {
    fs::write(temp.join(CONFIG), GRAMMAR).map_err(err)?;
    publish(dir, temp, &[MODEL, CONFIG], &[])
}
#[tauri::command]
pub async fn grammar_model_install_online(mirror_prefix: Option<String>) -> Result<()> {
    let _lock = lock()?;
    let dir = directory().await?;
    let prefix = mirror_prefix.unwrap_or_default();
    let url = if prefix.trim().is_empty() {
        MODEL_URL.into()
    } else {
        if !prefix.starts_with("https://") {
            return Err("镜像前缀须使用 HTTPS".into());
        }
        format!("{}/{MODEL_URL}", prefix.trim_end_matches('/'))
    };
    install_model(
        &dir,
        &net::client()?,
        &url,
        &AssetDigest {
            size: MODEL_SIZE,
            sha256: MODEL_HASH.into(),
        },
    )
    .await?;
    deploy().await
}
async fn install_model(
    dir: &Path,
    client: &reqwest::Client,
    url: &str,
    digest: &AssetDigest,
) -> Result<()> {
    let temp = stage(dir)?;
    net::download_with_limit(client, url, &temp.path().join(MODEL), digest, MODEL_SIZE).await?;
    activate(dir, temp.path())
}
fn import(dir: &Path, path: &Path, expected: Option<&str>) -> Result<()> {
    if path.extension().and_then(|x| x.to_str()) != Some("gram") {
        return Err("请选择 .gram 文件".into());
    }
    let temp = stage(dir)?;
    let target = temp.path().join(MODEL);
    if fs::copy(path, &target).map_err(err)? == 0 {
        return Err("模型文件为空".into());
    }
    if let Some(expected) = expected {
        let mut hash = Sha256::new();
        io::copy(&mut fs::File::open(target).map_err(err)?, &mut hash).map_err(err)?;
        verify(hash, expected)?;
    }
    activate(dir, temp.path())
}
fn verify(hash: Sha256, expected: &str) -> Result<()> {
    if format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err("SHA-256 校验失败".into())
    }
}
#[tauri::command]
pub async fn grammar_model_import_local(
    path: String,
    expected_sha256: Option<String>,
) -> Result<()> {
    let _lock = lock()?;
    let dir = directory().await?;
    tauri::async_runtime::spawn_blocking(move || {
        import(&dir, Path::new(&path), expected_sha256.as_deref())
    })
    .await
    .map_err(err)??;
    deploy().await
}
fn uninstall_model(dir: &Path, shared: Option<&Path>) -> Result<()> {
    let temp = stage(dir)?;
    if let Some(root) = shared {
        if model_size(root)?.is_some() {
            fs::write(
                temp.path().join(CONFIG),
                "grammar:\n  language: zh-moqi\n  non_collocation_penalty: -4\n",
            )
            .map_err(err)?;
            return publish(dir, temp.path(), &[CONFIG, MODEL], &[MODEL]);
        }
    }
    publish(dir, temp.path(), &[MODEL, CONFIG], &[MODEL, CONFIG])
}
#[tauri::command]
pub async fn grammar_model_uninstall() -> Result<()> {
    let _lock = lock()?;
    let dir = directory().await?;
    uninstall_model(&dir, shared_data_dir().as_deref())?;
    deploy().await
}

const CUSTOM: &str = "rime_frost.custom.yaml";
const FUZZY: &str = "qiwo_fuzzy.yaml";
const RULES: [[&str; 2]; 6] = [
    ["derive/^([zcs])h/$1/", "derive/^([zcs])([^h])/$1h$2/"],
    ["derive/an$/ang/", "derive/ang$/an/"],
    ["derive/en$/eng/", "derive/eng$/en/"],
    ["derive/in$/ing/", "derive/ing$/in/"],
    ["derive/^n/l/", "derive/^l/n/"],
    ["derive/^f/h/", "derive/^h/f/"],
];
use serde_yaml::Value as Yaml;
fn reference(i: usize, j: usize) -> Yaml {
    let mut item = Yaml::Mapping(Default::default());
    item["__include"] = format!("qiwo_fuzzy:/group{i}_{j}").into();
    item
}
fn custom(dir: &Path) -> Result<Yaml> {
    serde_yaml::from_slice(&optional(&dir.join(CUSTOM))?.unwrap_or_default()).map_err(err)
}
const ALGEBRA_KEYS: [&str; 2] = ["speller/algebra", "speller/algebra/+"];
fn fuzzy(dir: &Path) -> Result<[bool; 6]> {
    let yaml = custom(dir)?;
    Ok(std::array::from_fn(|i| {
        RULES[i].iter().enumerate().all(|(j, rule)| {
            ALGEBRA_KEYS
                .iter()
                .filter_map(|key| yaml["patch"][*key].as_sequence())
                .any(|list| {
                    list.iter()
                        .any(|v| v.as_str() == Some(*rule) || *v == reference(i, j))
                })
        })
    }))
}
fn save_fuzzy(dir: &Path, options: [bool; 6]) -> Result<()> {
    let temp = stage(dir)?;
    let mut yaml = custom(dir)?;
    if !(yaml.is_null() || yaml.is_mapping())
        || !(yaml["patch"].is_null() || yaml["patch"].is_mapping())
    {
        return Err("无法合并自定义补丁".into());
    }
    for key in ALGEBRA_KEYS {
        if let Some(list) = yaml["patch"].get_mut(key).and_then(Yaml::as_sequence_mut) {
            list.retain(|v| {
                !v["__include"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("qiwo_fuzzy:"))
                    && !RULES.iter().flatten().any(|rule| v.as_str() == Some(*rule))
            });
        }
    }
    let value = &mut yaml["patch"]["speller/algebra/+"];
    if value.is_null() {
        *value = Yaml::Sequence(vec![]);
    }
    let list = value
        .as_sequence_mut()
        .ok_or("自定义 algebra 追加项不是列表")?;
    for (pair, enabled) in RULES.iter().zip(options) {
        if enabled {
            list.extend(pair.iter().map(|rule| Yaml::from(*rule)));
        }
    }
    fs::write(
        temp.path().join(CUSTOM),
        serde_yaml::to_string(&yaml).map_err(err)?,
    )
    .map_err(err)?;
    publish(dir, temp.path(), &[CUSTOM], &[])?;
    publish(dir, temp.path(), &[FUZZY], &[FUZZY])
}
#[tauri::command]
pub async fn fuzzy_pinyin_get() -> Result<[bool; 6]> {
    fuzzy(&directory().await?)
}
#[tauri::command]
pub async fn fuzzy_pinyin_set(options: [bool; 6]) -> Result<()> {
    let _lock = lock()?;
    save_fuzzy(&directory().await?, options)?;
    deploy().await
}
const HOT_FILES: [&str; 5] = [
    "qiwo_hot_cn.dict.yaml",
    "qiwo_hot_en.dict.yaml",
    "qiwo_hot_cn_en.txt",
    "qiwo_hot_cn_en_flypy.txt",
    "archived.txt",
];
const LIMIT: u64 = 32 * 1024 * 1024;
#[derive(Deserialize)]
struct Manifest {
    version: String,
    files: Vec<Record>,
}
#[derive(Deserialize)]
struct Record {
    path: String,
    bytes: u64,
    sha256: String,
}
#[derive(Serialize, Deserialize, Default)]
pub struct HotStatus {
    version: Option<String>,
    entries: usize,
}
fn unpack(dir: &Path, bytes: &[u8], expected: &str) -> Result<()> {
    let mut hash = Sha256::new();
    hash.update(bytes);
    verify(hash, expected)?;
    let hot = dir.join("hotwords");
    if fs::symlink_metadata(&hot).is_ok_and(|m| !m.is_dir()) {
        return Err("热词路径不是目录".into());
    }
    let temp = stage(&hot)?;
    let mut files = BTreeMap::new();
    let mut total = 0;
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut tar = tar::Archive::new(decoder.take(LIMIT + 1));
    for entry in tar.entries().map_err(err)? {
        let mut entry = entry.map_err(err)?;
        let path = entry
            .path()
            .map_err(err)?
            .to_str()
            .ok_or("无效路径")?
            .to_owned();
        if !(path == "LICENSE"
            || path == "manifest.json"
            || HOT_FILES.iter().any(|n| path == format!("hotwords/{n}")))
            || !entry.header().entry_type().is_file()
            || files.contains_key(&path)
            || entry.size() > LIMIT - total
        {
            return Err("包内文件重复、超限或路径无效".into());
        }
        total += entry.size();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(err)?;
        if data.len() as u64 != entry.size() {
            return Err("热词包被截断".into());
        }
        files.insert(path, data);
    }
    // The tar reader stops at the end marker. Drain the gzip trailer as well
    // so a truncated stream or a bad CRC cannot be published.
    let mut decoder = tar.into_inner();
    io::copy(&mut decoder, &mut io::sink()).map_err(err)?;
    if decoder.limit() == 0 {
        return Err("热词包解压大小超过限制".into());
    }
    let manifest: Manifest =
        serde_json::from_slice(&files.remove("manifest.json").ok_or("缺少 manifest.json")?)
            .map_err(err)?;
    if manifest.version.is_empty() || manifest.files.len() != HOT_FILES.len() + 1 {
        return Err("热词清单不完整".into());
    }
    let mut count = 0;
    for record in manifest.files {
        let data = files.remove(&record.path).ok_or("清单文件缺失或重复")?;
        if data.len() as u64 != record.bytes {
            return Err("热词大小校验失败".into());
        }
        let mut hash = Sha256::new();
        hash.update(&data);
        verify(hash, &record.sha256)?;
        if let Some(name) = record.path.strip_prefix("hotwords/") {
            let content = std::str::from_utf8(&data).map_err(err)?;
            if name != "archived.txt" && name != "qiwo_hot_cn_en_flypy.txt" {
                count += content
                    .lines()
                    .filter(|s| !s.starts_with('#') && s.contains('\t'))
                    .count();
            }
            fs::write(temp.path().join(name), data).map_err(err)?;
        }
    }
    let status = HotStatus {
        version: Some(manifest.version),
        entries: count,
    };
    fs::write(
        temp.path().join("qiwo-package.json"),
        serde_json::to_vec(&status).map_err(err)?,
    )
    .map_err(err)?;
    let mut names = HOT_FILES.to_vec();
    names.push("qiwo-package.json");
    publish(&hot, temp.path(), &names, &[])
}
#[tauri::command]
pub async fn hotwords_status() -> Result<HotStatus> {
    match optional(&directory().await?.join("hotwords/qiwo-package.json"))? {
        Some(data) => serde_json::from_slice(&data).map_err(err),
        None => Ok(HotStatus::default()),
    }
}
#[derive(Serialize)]
pub struct Offer {
    url: String,
    sha256: String,
    version: String,
}
#[tauri::command]
pub async fn hotwords_check_update() -> Result<Option<Offer>> {
    let releases: Vec<serde_json::Value> = net::releases(&net::client()?).await?;
    for release in releases {
        if release["draft"] == true || release["prerelease"] == true {
            continue;
        }
        for asset in release["assets"].as_array().into_iter().flatten() {
            if let Some(version) = asset["name"]
                .as_str()
                .and_then(|n| n.strip_prefix("qiwo-hotwords-"))
                .and_then(|n| n.strip_suffix(".tar.gz"))
            {
                let digest = net::asset_digest(
                    asset["size"].as_u64().unwrap_or(0),
                    asset["digest"].as_str(),
                )?;
                return Ok(Some(Offer {
                    version: version.into(),
                    url: asset["browser_download_url"]
                        .as_str()
                        .ok_or("缺少下载地址")?
                        .into(),
                    sha256: digest.sha256,
                }));
            }
        }
    }
    Ok(None)
}
#[tauri::command]
pub async fn hotwords_update_from_archive(
    url_or_local_path: String,
    expected_sha256: String,
) -> Result<()> {
    let _lock = lock()?;
    let dir = directory().await?;
    let mut bytes = Vec::new();
    if url_or_local_path.starts_with("https://") || url_or_local_path.starts_with("http://") {
        let mut response = net::client()?
            .get(url_or_local_path)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| net::describe(&e))?;
        while let Some(chunk) = response.chunk().await.map_err(|e| net::describe(&e))? {
            if bytes.len() + chunk.len() > LIMIT as usize {
                return Err("热词包超过大小限制".into());
            }
            bytes.extend_from_slice(&chunk);
        }
    } else {
        fs::File::open(url_or_local_path)
            .map_err(err)?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(err)?;
        if bytes.len() as u64 > LIMIT {
            return Err("热词包超过大小限制".into());
        }
    }
    tauri::async_runtime::spawn_blocking(move || unpack(&dir, &bytes, &expected_sha256))
        .await
        .map_err(err)??;
    deploy().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn digest(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }
    #[test]
    fn online_model_rejects_corruption_and_preserves_installed_files() {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            for bytes in [b"model", b"wrong"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req = [0; 1024];
                assert!(stream.read(&mut req).unwrap() > 0);
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n")
                    .unwrap();
                stream.write_all(bytes).unwrap();
            }
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let asset = AssetDigest {
            size: 5,
            sha256: digest(b"model"),
        };
        rt.block_on(install_model(dir.path(), &client, &url, &asset))
            .unwrap();
        assert!(rt
            .block_on(install_model(dir.path(), &client, &url, &asset))
            .unwrap_err()
            .contains("SHA-256"));
        worker.join().unwrap();
        assert_eq!(fs::read(dir.path().join(MODEL)).unwrap(), b"model");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        assert!(model_status(dir.path(), None).unwrap().enabled);
    }
    #[test]
    fn local_model_import_and_uninstall() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("local.gram");
        fs::write(&source, b"local").unwrap();
        assert!(import(dir.path(), &source, Some(MODEL_HASH)).is_err());
        assert!(!model_status(dir.path(), None).unwrap().installed);
        import(dir.path(), &source, None).unwrap();
        assert_eq!(model_status(dir.path(), None).unwrap().size, 5);
        uninstall_model(dir.path(), None).unwrap();
        assert!(!model_status(dir.path(), None).unwrap().enabled);
        assert!(!dir.path().join(CONFIG).exists());
    }
    #[test]
    fn shared_model_uses_user_overrides_and_uninstalls_without_changing_shared_files() {
        let user = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        let root = Some(shared.path());
        fs::write(shared.path().join(CONFIG), GRAMMAR).unwrap();
        fs::write(shared.path().join(MODEL), b"shared").unwrap();
        let status = model_status(user.path(), root).unwrap();
        assert!(status.installed && status.enabled);
        assert_eq!(status.size, 6);
        for local in [false, true] {
            if local {
                fs::write(user.path().join(CONFIG), GRAMMAR).unwrap();
                fs::write(user.path().join(MODEL), b"local").unwrap();
                assert_eq!(model_status(user.path(), root).unwrap().size, 5);
            }
            uninstall_model(user.path(), root).unwrap();
            let status = model_status(user.path(), root).unwrap();
            assert!(status.installed && !status.enabled);
            assert_eq!(status.size, 6);
            assert!(!user.path().join(MODEL).exists());
            let config: Yaml =
                serde_yaml::from_slice(&fs::read(user.path().join(CONFIG)).unwrap()).unwrap();
            assert_eq!(config["grammar"]["language"].as_str(), Some("zh-moqi"));
            assert_eq!(fs::read(shared.path().join(MODEL)).unwrap(), b"shared");
            assert_eq!(
                fs::read_to_string(shared.path().join(CONFIG)).unwrap(),
                GRAMMAR
            );
        }
    }
    #[test]
    fn fuzzy_roundtrip_keeps_existing_rules() {
        for key in ["speller/algebra", "speller/algebra/+"] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(
                dir.path().join(CUSTOM),
                format!(
                    "patch:\n  menu/page_size: 9\n  {key}: [abbrev/example/, derive/example/]\n"
                ),
            )
            .unwrap();
            for options in [
                [true; 6],
                [true, false, true, false, true, false],
                [false; 6],
            ] {
                save_fuzzy(dir.path(), options).unwrap();
                assert_eq!(fuzzy(dir.path()).unwrap(), options);
                let yaml = custom(dir.path()).unwrap();
                assert_eq!(yaml["patch"]["menu/page_size"].as_u64(), Some(9));
                let rules = yaml["patch"][key].as_sequence().unwrap();
                assert_eq!(rules[0].as_str(), Some("abbrev/example/"));
                assert_eq!(rules[1].as_str(), Some("derive/example/"));
                let appended = yaml["patch"]["speller/algebra/+"].as_sequence().unwrap();
                let offset = if key == "speller/algebra/+" { 2 } else { 0 };
                assert_eq!(
                    appended.len(),
                    offset + 2 * options.iter().filter(|x| **x).count()
                );
                assert!(!dir.path().join(FUZZY).exists());
            }
        }
        let dir = tempfile::tempdir().unwrap();
        save_fuzzy(dir.path(), [true; 6]).unwrap();
        assert!(custom(dir.path()).unwrap()["patch"]["speller/algebra"].is_null());
    }
    #[test]
    fn migrates_legacy_fuzzy_rules_to_synced_patch() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(CUSTOM), "patch:\n  speller/algebra/+: [{__include: 'qiwo_fuzzy:/group0_0'}, {__include: 'qiwo_fuzzy:/group0_1'}]\n").unwrap();
        fs::write(dir.path().join(FUZZY), "group0_0: old").unwrap();
        let options = [true, false, false, false, false, false];
        assert_eq!(fuzzy(dir.path()).unwrap(), options);
        save_fuzzy(dir.path(), options).unwrap();
        assert!(!dir.path().join(FUZZY).exists());
        let yaml = custom(dir.path()).unwrap();
        assert!(yaml["patch"].get("speller/algebra").is_none());
        assert_eq!(
            yaml["patch"]["speller/algebra/+"],
            serde_yaml::to_value(RULES[0]).unwrap()
        );
    }
    fn archive(bad_manifest: bool) -> Vec<u8> {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default(),
        ));
        let mut records = Vec::new();
        let mut add = |name: &str, bytes: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, bytes).unwrap();
        };
        for name in HOT_FILES
            .iter()
            .map(|n| format!("hotwords/{n}"))
            .chain(Some("LICENSE".into()))
        {
            let data = b"word\tcode\t800\n";
            add(&name, data);
            records.push(serde_json::json!({"path":name,"bytes":data.len(),"sha256":if bad_manifest{String::new()}else{digest(data)}}));
        }
        add(
            "manifest.json",
            &serde_json::to_vec(&serde_json::json!({"version":"test","files":records})).unwrap(),
        );
        tar.into_inner().unwrap().finish().unwrap()
    }
    #[test]
    fn hotwords_verify_before_publish() {
        let dir = tempfile::tempdir().unwrap();
        let good = archive(false);
        let bad = archive(true);
        let truncated = &good[..good.len() - 4];
        assert!(unpack(dir.path(), truncated, &digest(truncated)).is_err());
        assert!(unpack(dir.path(), &good, &digest(&bad)).is_err());
        unpack(dir.path(), &good, &digest(&good)).unwrap();
        let target = dir.path().join("hotwords/qiwo-package.json");
        let status: HotStatus = serde_json::from_slice(&fs::read(target).unwrap()).unwrap();
        assert_eq!(status.entries, 3);
        let keep = dir.path().join("hotwords").join(HOT_FILES[0]);
        fs::write(&keep, "existing").unwrap();
        assert!(unpack(dir.path(), &bad, &digest(&bad)).is_err());
        assert_eq!(fs::read_to_string(keep).unwrap(), "existing");
    }
}
