use super::blocking;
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
const MODEL_LIMIT: u64 = 1024 * 1024 * 1024;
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
                let backup = backups.path().join(name);
                fs::hard_link(&dest, &backup)
                    .or_else(|_| fs::copy(&dest, &backup).map(|_| ()))
                    .map_err(err)?;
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
    let dir = directory().await?;
    blocking(move || model_status(&dir, shared_data_dir().as_deref())).await
}
fn activate(dir: &Path, temp: &Path) -> Result<()> {
    fs::write(temp.join(CONFIG), GRAMMAR).map_err(err)?;
    publish(dir, temp, &[MODEL, CONFIG], &[])
}
#[tauri::command]
pub async fn grammar_model_install_online(mirror_prefix: Option<String>) -> Result<()> {
    let _lock = lock()?;
    let dir = directory().await?;
    let client = net::client()?;
    #[derive(Deserialize)]
    struct Manifest {
        schema: u32,
        models: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
        filename: String,
        url: String,
        #[serde(flatten)]
        digest: AssetDigest,
    }
    let model = net::json::<Manifest>(
        &client,
        "https://raw.githubusercontent.com/LeaWron/qiwo-releases/main/updates/grammar-models.json",
    )
    .await
    .ok()
    .filter(|m| m.schema == 1)
    .and_then(|m| {
        m.models.into_iter().find(|m| {
            m.id == "wanxiang-lts-zh-hans"
                && m.filename == MODEL
                && super::https_url(&m.url).is_ok()
                && m.digest.validate(MODEL_LIMIT).is_ok()
        })
    });
    let (mut url, digest) = model.map(|m| (m.url, m.digest)).unwrap_or_else(|| {
        (
            MODEL_URL.into(),
            AssetDigest {
                size: MODEL_SIZE,
                sha256: MODEL_HASH.into(),
            },
        )
    });
    if let Some(prefix) = mirror_prefix.filter(|s| !s.trim().is_empty()) {
        super::https_url(&prefix)?;
        url = format!("{}/{url}", prefix.trim_end_matches('/'));
    }
    install_model(&dir, &client, &url, &digest).await?;
    deploy().await
}
async fn install_model(
    dir: &Path,
    client: &reqwest::Client,
    url: &str,
    digest: &AssetDigest,
) -> Result<()> {
    let dir = dir.to_owned();
    let parent = dir.clone();
    let temp = blocking(move || stage(&parent)).await?;
    net::download_with_limit(client, url, &temp.path().join(MODEL), digest, MODEL_LIMIT).await?;
    blocking(move || activate(&dir, temp.path())).await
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
    blocking(move || uninstall_model(&dir, shared_data_dir().as_deref())).await?;
    deploy().await
}

const CUSTOM: &str = "rime_frost.custom.yaml";
const FUZZY: &str = "qiwo_fuzzy_enabled.yaml";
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
const ALGEBRA_KEYS: [&str; 2] = ["speller/algebra", "speller/algebra/+"];
fn fuzzy(dir: &Path) -> Result<[bool; 6]> {
    let bytes = match optional(&dir.join(FUZZY))? {
        Some(bytes) => bytes,
        None => optional(&dir.join(CUSTOM))?.unwrap_or_default(),
    };
    let yaml: Yaml = serde_yaml::from_slice(&bytes).map_err(err)?;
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
// The syntax tree supplies byte offsets only. Always copy user-authored YAML verbatim.
fn collection(node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut cursor = node.walk();
    let result = node.named_children(&mut cursor).find(|child| {
        matches!(
            child.kind(),
            "flow_mapping" | "block_mapping" | "flow_sequence" | "block_sequence"
        )
    });
    result
}

fn mapping_child<'a>(
    mapping: tree_sitter::Node<'a>,
    source: &str,
    key: &str,
) -> Option<tree_sitter::Node<'a>> {
    let mut cursor = mapping.walk();
    let result = mapping.named_children(&mut cursor).find_map(|pair| {
        let name = pair.child_by_field_name("key")?;
        let name: String = serde_yaml::from_str(&source[name.byte_range()]).ok()?;
        if name != key {
            return None;
        }
        collection(pair.child_by_field_name("value")?)
    });
    result
}

fn legacy_rule(value: &str) -> bool {
    match serde_yaml::from_str::<Yaml>(value) {
        Ok(Yaml::String(s)) => RULES.iter().flatten().any(|r| *r == s),
        Ok(Yaml::Mapping(m)) if m.len() == 1 => m
            .get("__include")
            .and_then(Yaml::as_str)
            .is_some_and(|s| s.starts_with("qiwo_fuzzy:")),
        _ => false,
    }
}

fn remove_rule_item(
    source: &str,
    item: tree_sitter::Node,
    edits: &mut Vec<std::ops::Range<usize>>,
) {
    let raw = &source[item.byte_range()];
    let block = item.kind() == "block_sequence_item";
    let value = if block {
        raw.strip_prefix('-').unwrap_or(raw).trim_start()
    } else {
        raw
    };
    if !legacy_rule(value) {
        return;
    }
    // Old entries are single-line scalars or include mappings. Keep every
    // blank line and comment even if the mapping was split across lines.
    let mut start = item.start_byte();
    for part in raw.split_inclusive('\n') {
        let body = part.trim_end_matches(['\r', '\n']);
        let comment = body.match_indices('#').find(|(offset, _)| {
            let pos = start + offset;
            item.descendant_for_byte_range(pos, pos + 1)
                .is_some_and(|n| n.kind() == "comment")
        });
        let code = comment.map_or(body, |(offset, _)| body[..offset].trim_end());
        if !code.trim().is_empty() {
            let end = start + code.len();
            let bol = source[..start].rfind('\n').map_or(0, |i| i + 1);
            let eol = source[end..]
                .find('\n')
                .map_or(source.len(), |i| end + i + 1);
            if source[bol..start].trim().is_empty() && source[end..eol].trim().is_empty() {
                edits.push(bol..eol);
            } else {
                edits.push(start..end);
            }
        }
        start += part.len();
    }
    if !block {
        let mut next = item.next_sibling();
        while next.is_some_and(|n| n.kind() == "comment") {
            next = next.and_then(|n| n.next_sibling());
        }
        if let Some(comma) = next.filter(|n| n.kind() == ",") {
            edits.push(comma.byte_range());
        }
    }
}

fn remove_legacy_rules(source: &str) -> Result<Option<String>> {
    if !source.contains("qiwo_fuzzy:") && !RULES.iter().flatten().any(|r| source.contains(r)) {
        return Ok(None);
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_yaml::LANGUAGE.into())
        .map_err(err)?;
    let tree = parser.parse(source, None).ok_or("无法读取自定义补丁")?;
    let root = tree.root_node();
    if root.has_error() {
        return Err("自定义补丁 YAML 无效".into());
    }
    let mut docs = root.walk();
    let mut edits = Vec::new();
    for doc in root
        .named_children(&mut docs)
        .filter(|n| n.kind() == "document")
    {
        let mut nodes = doc.walk();
        let Some(patch) = doc
            .named_children(&mut nodes)
            .find_map(collection)
            .and_then(|mapping| mapping_child(mapping, source, "patch"))
        else {
            continue;
        };
        for key in ALGEBRA_KEYS {
            let Some(seq) = mapping_child(patch, source, key) else {
                continue;
            };
            if !matches!(seq.kind(), "block_sequence" | "flow_sequence") {
                continue;
            }
            let mut items = seq.walk();
            for item in seq.named_children(&mut items) {
                remove_rule_item(source, item, &mut edits);
            }
        }
    }
    if edits.is_empty() {
        return Ok(None);
    }
    edits.sort_unstable_by_key(|r| r.start);
    let mut cleaned = source.to_owned();
    for range in edits.into_iter().rev() {
        cleaned.replace_range(range, "");
    }
    Ok(Some(cleaned))
}

fn save_fuzzy(dir: &Path, options: [bool; 6]) -> Result<()> {
    let temp = stage(dir)?;
    let mut names = vec![FUZZY];
    if let Some(bytes) = optional(&dir.join(CUSTOM))? {
        if let Some(cleaned) = remove_legacy_rules(std::str::from_utf8(&bytes).map_err(err)?)? {
            fs::write(temp.path().join(CUSTOM), cleaned).map_err(err)?;
            names.push(CUSTOM);
        }
    }
    if !options.contains(&true) {
        return publish(dir, temp.path(), &names, &[FUZZY]);
    }
    let mut patch = String::from("patch:\n  \"speller/algebra/+\":\n");
    for (pair, enabled) in RULES.iter().zip(options) {
        if enabled {
            for rule in pair {
                patch.push_str(&format!("    - {rule}\n"));
            }
        }
    }
    fs::write(temp.path().join(FUZZY), patch).map_err(err)?;
    publish(dir, temp.path(), &names, &[])
}
#[tauri::command]
pub async fn fuzzy_pinyin_get() -> Result<[bool; 6]> {
    let dir = directory().await?;
    blocking(move || fuzzy(&dir)).await
}
#[tauri::command]
pub async fn fuzzy_pinyin_set(options: [bool; 6]) -> Result<()> {
    let _lock = lock()?;
    let dir = directory().await?;
    blocking(move || save_fuzzy(&dir, options)).await?;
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
    let dir = directory().await?;
    blocking(
        move || match optional(&dir.join("hotwords/qiwo-package.json"))? {
            Some(data) => serde_json::from_slice(&data).map_err(err),
            None => Ok(HotStatus::default()),
        },
    )
    .await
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
    select_hotwords(&releases)
}

fn select_hotwords(releases: &[serde_json::Value]) -> Result<Option<Offer>> {
    fn numbers(version: &str) -> Option<Vec<u64>> {
        version.split('.').map(|n| n.parse().ok()).collect()
    }
    let mut best = None;
    for release in releases {
        if release["draft"] == true || release["prerelease"] == true {
            continue;
        }
        for asset in release["assets"].as_array().into_iter().flatten() {
            let Some(version) = asset["name"]
                .as_str()
                .and_then(|s| s.strip_prefix("qiwo-hotwords-"))
                .and_then(|s| s.strip_suffix(".tar.gz"))
            else {
                continue;
            };
            let content_id = version.len() == 16 && version.bytes().all(|b| b.is_ascii_hexdigit());
            // The package builder uses a content ID; only its release metadata is ordered.
            let release_version = release["tag_name"]
                .as_str()
                .and_then(|s| s.rsplit_once("-v"))
                .and_then(|(_, v)| numbers(v));
            let parts = if content_id {
                release_version
            } else {
                numbers(version).or(release_version)
            };
            let rank = (parts, release["published_at"].as_str().unwrap_or_default());
            if best
                .as_ref()
                .is_none_or(|(previous, _, _)| rank > *previous)
            {
                best = Some((rank, version, asset));
            }
        }
    }
    let Some((_, version, asset)) = best else {
        return Ok(None);
    };
    let digest = net::asset_digest(
        asset["size"].as_u64().unwrap_or(0),
        asset["digest"].as_str(),
    )?;
    Ok(Some(Offer {
        version: version.into(),
        url: asset["browser_download_url"]
            .as_str()
            .ok_or("缺少下载地址")?
            .into(),
        sha256: digest.sha256,
    }))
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
        use tokio::io::AsyncReadExt;
        tokio::fs::File::open(url_or_local_path)
            .await
            .map_err(err)?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .await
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
    fn hotwords_select_numeric_versions_and_keep_content_ids() {
        let release = |tag: &str, version: &str| {
            serde_json::json!({"tag_name":tag, "assets":[{"name":format!("qiwo-hotwords-{version}.tar.gz"),
            "size":1,"browser_download_url":"https://example.org/hotwords","digest":format!("sha256:{}","0".repeat(64))}]})
        };
        for (older, newer, expected) in [
            (
                release("data-v1.0.0", "1.9"),
                release("data-v1.1.0", "1.10"),
                "1.10",
            ),
            (
                release("data-v1.9.0", "ffffffffffffffff"),
                release("data-v1.10.0", "aaaaaaaaaaaaaaaa"),
                "aaaaaaaaaaaaaaaa",
            ),
        ] {
            assert_eq!(
                select_hotwords(&[older, newer]).unwrap().unwrap().version,
                expected
            );
        }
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
    fn fuzzy_roundtrip_leaves_custom_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let custom = dir.path().join(CUSTOM);
        let text = "# 我的配置\r\npatch:\r\n  other: |\r\n    - derive/en$/eng/\r\n\r\n  menu/page_size: 9";
        for existing in [false, true] {
            if existing {
                fs::write(&custom, text).unwrap();
            }
            let before = custom.metadata().ok().and_then(|m| m.modified().ok());
            for options in [
                [true; 6],
                [true, false, true, false, true, false],
                [false; 6],
            ] {
                save_fuzzy(dir.path(), options).unwrap();
                assert_eq!(fuzzy(dir.path()).unwrap(), options);
                assert_eq!(dir.path().join(FUZZY).exists(), options.contains(&true));
                assert_eq!(
                    optional(&custom).unwrap().as_deref(),
                    existing.then_some(text.as_bytes())
                );
                assert_eq!(
                    custom.metadata().ok().and_then(|m| m.modified().ok()),
                    before
                );
            }
        }
    }
    #[test]
    fn migrates_legacy_fuzzy_rules_preserving_user_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let custom = dir.path().join(CUSTOM);
        let prefix =
            "# 开头\r\npatch:\r\n  menu/page_size:  9  # 保留\r\n\r\n  \"speller/algebra/+\":\r\n";
        let suffix = "    # 尾注\r\n    - derive/user/\r\n  other:\r\n    - derive/^n/l/";
        fs::write(&custom,format!("{prefix}    - __include: 'qiwo_fuzzy:/group0_0'\r\n    - __include: qiwo_fuzzy:/group0_1\r\n    - derive/^n/l/  # 行尾\r\n{suffix}")).unwrap();
        assert_eq!(
            fuzzy(dir.path()).unwrap(),
            [true, false, false, false, false, false]
        );
        fs::write(dir.path().join(FUZZY), "patch: {}\n").unwrap();
        assert_eq!(fuzzy(dir.path()).unwrap(), [false; 6]);
        save_fuzzy(dir.path(), [false; 6]).unwrap();
        assert_eq!(
            fs::read_to_string(custom).unwrap(),
            format!("{prefix}      # 行尾\r\n{suffix}")
        );
        assert_eq!(fuzzy(dir.path()).unwrap(), [false; 6]);
    }
    #[test]
    fn migrates_flow_style_includes_alongside_user_rules() {
        let before = "patch:\n  speller/algebra/+: [{__include: 'qiwo_fuzzy:/group0_0'}, derive/user/, {__include: 'qiwo_fuzzy:/group0_1'}] # note\n";
        let after = remove_legacy_rules(before).unwrap().unwrap();
        assert_eq!(
            after,
            "patch:\n  speller/algebra/+: [ derive/user/, ] # note\n"
        );
        let yaml: Yaml = serde_yaml::from_str(&after).unwrap();
        assert_eq!(yaml["patch"]["speller/algebra/+"][0], "derive/user/");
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
