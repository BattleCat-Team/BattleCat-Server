//! Data packs: map data baked from the game files, which a client build needs before the services serve
//! it (server/data-packs.cjs). The data repository named in data/data-packs.json stores every file once, as
//! `<sha256>.z` (zlib) in the release that first needed it; each build version's release
//! `<appBuildId>-v<version>` carries its manifest (tools/package_data.py). Installing fetches only the
//! files the build lacks, copies those another installed build already has, and records the installed
//! files in data/packs/<build folder>.json.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_LISTING_BYTES: u64 = 4 << 20;
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
const MAX_FILE_BYTES: u64 = 1 << 30;
const MAX_FILES: usize = 4096;
const USER_AGENT: &str = "BattleCatPanel";

/// A published file: its digest and size, its compressed size and the release that holds `<sha256>.z`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Published {
    pub sha256: String,
    pub size: u64,
    pub packed: u64,
    pub release: String,
}

/// A build version's manifest: each `<kind>/<file>` of its map data.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Manifest {
    pub build: String,
    pub version: u32,
    pub files: BTreeMap<String, Published>,
}

/// The installed pack of a build folder; version 0 is the maintainer's own baked data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Installed {
    pub build: String,
    pub version: u32,
    pub files: BTreeMap<String, String>,
}

/// The newest published version of a build and the address of its manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: u32,
    manifest: String,
}

/// The data repository, `owner/name`.
pub fn repository(data: &Path) -> Result<String, String> {
    let path = data.join("data-packs.json");
    let text = fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    value["repository"].as_str().map(str::to_owned).ok_or_else(|| format!("{} names no repository", path.display()))
}

fn record(data: &Path, folder: &str) -> PathBuf {
    data.join("packs").join(format!("{folder}.json"))
}

/// Where a build folder keeps `<kind>/<file>`.
fn stored(data: &Path, folder: &str, name: &str) -> PathBuf {
    let (kind, file) = name.split_once('/').expect("validated map file name");
    data.join(kind).join(folder).join(file)
}

fn installed_record(data: &Path, folder: &str) -> Option<Installed> {
    serde_json::from_str(&fs::read_to_string(record(data, folder)).ok()?).ok()
}

/// The build folder's installed pack and whether its files are still as installed for `build`.
pub fn installed(data: &Path, folder: &str, build: &str) -> Option<(Installed, bool)> {
    let pack = installed_record(data, folder)?;
    let intact = pack.build == build && pack.files.iter()
        .all(|(name, sha256)| map_file(name) && fs::read(stored(data, folder, name)).is_ok_and(|bytes| hex(&bytes) == *sha256));
    Some((pack, intact))
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).build().into()
}

fn get(url: &str, accept: &str) -> Result<ureq::http::Response<ureq::Body>, String> {
    let response = agent().get(url).header("User-Agent", USER_AGENT).header("Accept", accept).call().map_err(|error| error.to_string())?;
    if response.status() != 200 {
        return Err(format!("{url} answered {}", response.status().as_u16()));
    }
    Ok(response)
}

/// The newest release of each client build, looked up in the background.
pub type Releases = Result<BTreeMap<String, Release>, String>;

pub fn check(repository: String, ctx: egui::Context) -> Arc<Mutex<Option<Releases>>> {
    let result = Arc::new(Mutex::new(None));
    let shared = result.clone();
    std::thread::spawn(move || {
        let releases = releases(&repository);
        *shared.lock().expect("release check") = Some(releases);
        ctx.request_repaint();
    });
    result
}

fn releases(repository: &str) -> Releases {
    let mut response = get(&format!("https://api.github.com/repos/{repository}/releases?per_page=100"), "application/vnd.github+json")?;
    let text = response.body_mut().with_config().limit(MAX_LISTING_BYTES).read_to_string().map_err(|error| error.to_string())?;
    let listing: Vec<serde_json::Value> = serde_json::from_str(&text).map_err(|error| format!("GitHub's release list: {error}"))?;
    let mut newest: BTreeMap<String, Release> = BTreeMap::new();
    for release in listing.iter().filter(|release| release["draft"] != true && release["prerelease"] != true) {
        let Some(name) = release["tag_name"].as_str() else { continue };
        let Some((build, version)) = tag(name) else { continue };
        let manifest = release["assets"].as_array().into_iter().flatten()
            .find(|asset| asset["name"] == format!("{name}.json").as_str()).and_then(|asset| asset["browser_download_url"].as_str());
        let Some(manifest) = manifest else { continue };
        if newest.get(&build).is_none_or(|known| known.version < version) {
            newest.insert(build, Release { version, manifest: manifest.to_owned() });
        }
    }
    Ok(newest)
}

/// `main_1963-v2` -> ("main_1963", 2).
fn tag(tag: &str) -> Option<(String, u32)> {
    let (build, version) = tag.rsplit_once("-v")?;
    let version: u32 = version.parse().ok().filter(|&version| version >= 1)?;
    let valid = !build.is_empty() && build.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    valid.then(|| (build.to_owned(), version))
}

/// An installation running in the background; its result is the installed version.
#[derive(Default)]
pub struct Job {
    pub received: u64,
    pub total: u64,
    pub result: Option<Result<u32, String>>,
}

pub struct Target {
    pub data: PathBuf,
    pub folder: String,
    pub build: String,
    pub repository: String,
}

pub fn install(target: Target, release: Release, ctx: egui::Context) -> Arc<Mutex<Job>> {
    let job = Arc::new(Mutex::new(Job::default()));
    let progress = job.clone();
    std::thread::spawn(move || {
        let result = published(&release, &target.build).and_then(|manifest| {
            let fetch = |_: &str, file: &Published| -> Result<Vec<u8>, String> {
                let url = format!("https://github.com/{}/releases/download/{}/{}.z", target.repository, file.release, file.sha256);
                let bytes = object(&url, file)?;
                progress.lock().expect("pack job").received += file.packed;
                ctx.request_repaint();
                Ok(bytes)
            };
            let plan = plan(&target.data, &target.folder, &manifest);
            progress.lock().expect("pack job").total = plan.iter().filter(|(_, source)| source.is_none()).map(|(name, _)| manifest.files[name].packed).sum();
            apply(&target.data, &target.folder, &manifest, plan, fetch).map(|()| manifest.version)
        });
        progress.lock().expect("pack job").result = Some(result);
        ctx.request_repaint();
    });
    job
}

fn published(release: &Release, build: &str) -> Result<Manifest, String> {
    let mut response = get(&release.manifest, "application/octet-stream")?;
    let text = response.body_mut().with_config().limit(MAX_MANIFEST_BYTES).read_to_string().map_err(|error| error.to_string())?;
    let manifest: Manifest = serde_json::from_str(&text).map_err(|error| format!("invalid pack manifest: {error}"))?;
    validate(&manifest, build, release.version)?;
    Ok(manifest)
}

/// A downloaded manifest must name its release and only map data, held in valid releases.
fn validate(manifest: &Manifest, build: &str, version: u32) -> Result<(), String> {
    let digest = |value: &str| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if manifest.build != build || manifest.version != version {
        return Err("the pack manifest names another release".into());
    }
    if manifest.files.is_empty() || manifest.files.len() > MAX_FILES {
        return Err("the pack manifest lists no or too many files".into());
    }
    let invalid = |file: &Published| !digest(&file.sha256) || file.size > MAX_FILE_BYTES || file.packed > MAX_FILE_BYTES || tag(&file.release).is_none();
    match manifest.files.iter().find(|(name, file)| !map_file(name) || invalid(file)) {
        Some((name, _)) => Err(format!("the pack manifest names an invalid file: {name}")),
        None => Ok(()),
    }
}

/// `collision/<map>.bccol` or `navigation/<map>.bcnav`.
fn map_file(name: &str) -> bool {
    let Some((kind, file)) = name.split_once('/') else { return false };
    let extension = match kind {
        "collision" => ".bccol",
        "navigation" => ".bcnav",
        _ => return false,
    };
    let map = file.strip_suffix(extension).unwrap_or_default();
    !map.is_empty() && map.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_')
}

/// A compressed object, inflated to its published size.
fn object(url: &str, file: &Published) -> Result<Vec<u8>, String> {
    let mut response = get(url, "application/octet-stream")?;
    // ureq refuses a body that exactly reaches its limit, so the size is checked here.
    let packed = response.body_mut().with_config().limit(file.packed + 1).read_to_vec().map_err(|error| error.to_string())?;
    if packed.len() as u64 != file.packed { return Err(format!("{url} is not {} bytes", file.packed)); }
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(&packed[..]).take(file.size + 1).read_to_end(&mut bytes).map_err(|error| error.to_string())?;
    if bytes.len() as u64 != file.size { return Err(format!("{url} does not inflate to {} bytes", file.size)); }
    Ok(bytes)
}

/// For each file that the build folder does not already hold: a local copy with the same digest from any
/// installed pack, or `None` to fetch it.
fn plan(data: &Path, folder: &str, manifest: &Manifest) -> Vec<(String, Option<PathBuf>)> {
    let mut copies = BTreeMap::new();
    for entry in fs::read_dir(data.join("packs")).into_iter().flatten().flatten() {
        let Some(other) = entry.path().file_stem().and_then(|stem| stem.to_str()).map(str::to_owned) else { continue };
        let Some(pack) = installed_record(data, &other) else { continue };
        for (name, sha256) in pack.files.into_iter().filter(|(name, _)| map_file(name)) {
            copies.entry(sha256).or_insert_with(|| stored(data, &other, &name));
        }
    }
    manifest.files.iter()
        .filter(|(name, file)| !fs::read(stored(data, folder, name)).is_ok_and(|bytes| hex(&bytes) == file.sha256))
        .map(|(name, file)| (name.clone(), copies.get(&file.sha256).cloned()))
        .collect()
}

/// Prepares every planned file next to its place, then replaces the installed pack. The build stays
/// unserved while its record is missing.
fn apply(data: &Path, folder: &str, manifest: &Manifest, plan: Vec<(String, Option<PathBuf>)>,
         fetch: impl Fn(&str, &Published) -> Result<Vec<u8>, String>) -> Result<(), String> {
    let mut prepared = Vec::new();
    for (name, source) in plan {
        let file = &manifest.files[&name];
        let target = stored(data, folder, &name);
        let partial = target.with_extension("partial");
        let copied = source.and_then(|source| fs::read(source).ok()).filter(|bytes| hex(bytes) == file.sha256);
        let ready = copied.map_or_else(|| fetch(&name, file), Ok)
            .and_then(|bytes| if hex(&bytes) == file.sha256 { Ok(bytes) } else { Err(format!("{name} differs from its manifest")) })
            .and_then(|bytes| write(&partial, &bytes));
        if let Err(error) = ready {
            // The installed pack stays as it was.
            for (partial, _) in &prepared { let _ = fs::remove_file(partial); }
            return Err(error);
        }
        prepared.push((partial, target));
    }
    let previous = installed_record(data, folder);
    let record = record(data, folder);
    remove(&record)?;
    for (partial, target) in prepared {
        fs::rename(&partial, &target).map_err(|error| format!("{}: {error}", target.display()))?;
    }
    for name in previous.iter().flat_map(|previous| previous.files.keys()).filter(|name| map_file(name) && !manifest.files.contains_key(*name)) {
        remove(&stored(data, folder, name))?;
    }
    let pack = Installed { build: manifest.build.clone(), version: manifest.version,
        files: manifest.files.iter().map(|(name, file)| (name.clone(), file.sha256.clone())).collect() };
    write(&record, serde_json::to_string_pretty(&pack).expect("pack record").as_bytes())
}

fn remove(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {error}", path.display())),
        _ => Ok(()),
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().expect("data file folder");
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    fs::write(path, bytes).map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn published(release: &str, bytes: &[u8]) -> Published {
        Published { sha256: hex(bytes), size: bytes.len() as u64, packed: 1, release: release.into() }
    }

    fn manifest(version: u32, files: &[(&str, &[u8])]) -> Manifest {
        Manifest { build: "main_1963".into(), version,
            files: files.iter().map(|(name, bytes)| (name.to_string(), published("main_1963-v1", bytes))).collect() }
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("battlecat-panel-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        folder
    }

    /// Installs a manifest whose files `server` holds; returns the names it had to fetch.
    fn install_from(data: &Path, folder: &str, manifest: &Manifest, server: &[(&str, &[u8])]) -> Result<Vec<String>, String> {
        let fetched = RefCell::new(Vec::new());
        let plan = plan(data, folder, manifest);
        apply(data, folder, manifest, plan, |name, _| {
            fetched.borrow_mut().push(name.to_owned());
            server.iter().find(|(served, _)| *served == name).map(|(_, bytes)| bytes.to_vec()).ok_or_else(|| "missing".into())
        })?;
        Ok(fetched.into_inner())
    }

    #[test]
    fn an_update_fetches_only_changed_files_and_removes_those_the_build_no_longer_has() {
        let data = folder("pack-update");
        let first: [(&str, &[u8]); 2] = [("collision/arena.bccol", b"arena"), ("navigation/arena.bcnav", b"route")];
        assert_eq!(install_from(&data, "season3", &manifest(1, &first), &first).unwrap().len(), 2);
        assert_eq!(installed(&data, "season3", "main_1963").map(|(pack, intact)| (pack.version, intact)), Some((1, true)));
        let second: [(&str, &[u8]); 2] = [("collision/arena.bccol", b"arena"), ("collision/mayday.bccol", b"mayday")];
        assert_eq!(install_from(&data, "season3", &manifest(2, &second), &second).unwrap(), ["collision/mayday.bccol"]);
        assert_eq!(installed(&data, "season3", "main_1963").map(|(pack, intact)| (pack.version, intact)), Some((2, true)));
        assert!(!data.join("navigation/season3/arena.bcnav").exists(), "the old version's file is gone");
        assert!(installed(&data, "season3", "s02_65").is_some_and(|(_, intact)| !intact), "the record names its build");
        fs::write(data.join("collision/season3/mayday.bccol"), b"changed").unwrap();
        assert_eq!(installed(&data, "season3", "main_1963").map(|(_, intact)| intact), Some(false));
        fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_build_copies_identical_files_another_build_has_installed() {
        let data = folder("pack-copy");
        let shared: [(&str, &[u8]); 1] = [("collision/arena.bccol", b"same arena")];
        install_from(&data, "season3", &manifest(1, &shared), &shared).unwrap();
        let mut other = manifest(1, &[("collision/arena.bccol", b"same arena"), ("collision/foundry.bccol", b"foundry")]);
        other.build = "main_2000".into();
        assert_eq!(install_from(&data, "season3b", &other, &[("collision/foundry.bccol", b"foundry")]).unwrap(), ["collision/foundry.bccol"]);
        assert_eq!(fs::read(data.join("collision/season3b/arena.bccol")).unwrap(), b"same arena");
        fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_failed_fetch_or_a_wrong_file_changes_nothing() {
        let data = folder("pack-refused");
        let files: [(&str, &[u8]); 2] = [("collision/arena.bccol", b"arena"), ("collision/mayday.bccol", b"mayday")];
        assert!(install_from(&data, "season3", &manifest(1, &files), &files[..1]).is_err(), "mayday cannot be fetched");
        assert!(installed(&data, "season3", "main_1963").is_none() && !data.join("collision/season3/arena.bccol").exists());
        assert!(!data.join("collision/season3/arena.partial").exists(), "prepared files are removed again");
        let wrong = manifest(1, &[("collision/arena.bccol", b"other")]);
        let plan = plan(&data, "season3", &wrong);
        assert!(apply(&data, "season3", &wrong, plan, |_, _| Ok(b"arena".to_vec())).is_err(), "the fetched file differs");
        assert!(installed(&data, "season3", "main_1963").is_none());
    }

    #[test]
    fn downloaded_manifests_name_their_release_and_only_map_data_in_valid_releases() {
        let good = manifest(2, &[("collision/carlyle-s-lab.bccol", b"lab")]);
        assert_eq!(validate(&good, "main_1963", 2), Ok(()));
        assert!(validate(&good, "s02_65", 2).is_err() && validate(&good, "main_1963", 3).is_err());
        for name in ["../arena.bccol", "collision/season3/arena.bccol", "collision/arena.exe", "collision/.bccol",
                     "navigation/arena.navmesh", "collision/Arena.bccol", "textures/arena.bccol"] {
            let mut bad = good.clone();
            bad.files = BTreeMap::from([(name.to_owned(), published("main_1963-v1", b"x"))]);
            assert!(validate(&bad, "main_1963", 2).is_err(), "{name}");
        }
        for file in [Published { release: "../evil".into(), ..published("main_1963-v1", b"x") },
                     Published { size: MAX_FILE_BYTES + 1, ..published("main_1963-v1", b"x") },
                     Published { sha256: "X".repeat(64), ..published("main_1963-v1", b"x") }] {
            let mut bad = good.clone();
            bad.files = BTreeMap::from([("collision/arena.bccol".to_owned(), file)]);
            assert!(validate(&bad, "main_1963", 2).is_err());
        }
    }

    #[test]
    fn release_tags_name_a_client_build_and_a_published_version() {
        assert_eq!(tag("main_1963-v2"), Some(("main_1963".into(), 2)));
        assert_eq!(tag("s02_65-v1"), Some(("s02_65".into(), 1)));
        for invalid in ["main_1963-v0", "main_1963", "Main_1963-v1", "-v1", "main_1963-v1b", "main-1963-v1", "../x-v1"] {
            assert_eq!(tag(invalid), None, "{invalid}");
        }
    }
}
