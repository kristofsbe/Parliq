//! The model registry (04 §6): `models/catalog/<id>/` and `models/custom/custom-<16hex>/`
//! under the profile's data directory, each holding a v1 `manifest.json`, a
//! `receipt.verified.json` and the pinned artifacts.
//!
//! Every install, whether a migration from the S1 fetch, a manual import or a download,
//! stages into `<name>.partial/`, checks every artifact's size and SHA-256 against the
//! pins, writes the receipt and renames the directory into place. Nothing unverified is
//! ever visible under its final name. Startup trusts a receipt whose `(size, mtime_ns,
//! inode)` stamps still match and re-hashes otherwise.
//!
//! The only network code is behind the `download` feature (AGENTS.md privacy rule):
//! [`HttpSource`] (pinned URLs, SHA-256 checked) and [`hf::HfClient`] (the Hugging Face
//! metadata calls made when the user adds a model, ADR-111).
//!
//! Besides the compiled-in catalog, `models/user-catalog/<id>.json` holds the pins of models
//! the user added from Hugging Face (same schema, `custom-<16hex>` ids, installed under
//! `custom/`); a GGUF added from disk is installed under `custom/` with no download URL.

pub mod catalog;
mod catalog_gguf;
#[cfg(feature = "download")]
mod download;
pub mod gguf;
pub mod hf;
pub mod manifest;

pub use catalog::{DEFAULT_MODEL, KNOWN_ADAPTERS, default_model};
#[cfg(feature = "download")]
pub use download::{HttpSource, OnBytes};
pub use manifest::{Artifact, MANIFEST_FILE, Manifest, ManifestError, ParseError, RECEIPT_FILE};

use crate::ModelRef;
use parliq_core::{ModelId, Sha256};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Cross-process mutex for every registry write (04 §6.1).
pub const LOCK_FILE: &str = ".download.lock";
const PARTIAL_SUFFIX: &str = ".partial";
/// User-added pins (Hugging Face), one `<id>.json` manifest each.
pub const USER_CATALOG: &str = "user-catalog";

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{}: {source}", path.display())]
    Manifest {
        path: PathBuf,
        #[source]
        source: ParseError,
    },
    #[error("model {0} is not installed")]
    NotInstalled(ModelId),
    #[error("model {id} is not installed, and no complete copy was found in {tried:?}")]
    Unavailable { id: ModelId, tried: Vec<PathBuf> },
    #[error("this build has no pins for model {0}")]
    NotPinned(ModelId),
    #[error("the installed {0} was verified against other pins than this build's")]
    Outdated(ModelId),
    #[error("the manifest's files for {0} differ from this build's pins")]
    PinMismatch(ModelId),
    #[error("no source has {0}")]
    Missing(String),
    #[error("{path}: {actual} bytes, pinned {expected}")]
    SizeMismatch {
        path: String,
        expected: u64,
        actual: u64,
    },
    #[error("{path}: SHA-256 {actual}, pinned {expected}")]
    HashMismatch {
        path: String,
        expected: Sha256,
        actual: Sha256,
    },
    #[error("another process is changing the registry ({})", .0.display())]
    Busy(PathBuf),
    #[error("adapter {0:?} is not implemented by this build")]
    UnsupportedAdapter(String),
    #[error("--adapter {expected} but the manifest says {found}")]
    AdapterMismatch { expected: String, found: String },
    #[error("{}: no manifest.json, and its files match no catalog model", .0.display())]
    Unrecognized(PathBuf),
    #[error("model {0} has no download URL")]
    NoDownload(ModelId),
    #[error("{url}: {reason}")]
    Http { url: String, reason: String },
    /// The owner paused the download; the `.partial` prefix stays for a resume.
    #[error("paused")]
    Paused,
    /// `remove` refused: the model is in use (13 §2.11: never the active model).
    #[error("{0} is in use")]
    InUse(ModelId),
    #[error(transparent)]
    BadId(#[from] parliq_core::IdError),
    /// A GGUF file or manifest the transcribe.cpp contract refuses.
    #[error("{0}")]
    Gguf(#[from] gguf::GgufError),
}

pub(crate) fn io_err(path: &Path) -> impl FnOnce(io::Error) -> ModelError + '_ {
    move |source| ModelError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Location {
    Catalog,
    Custom,
}

impl Location {
    /// Also the `model_registry.location` code (02b).
    pub fn as_str(self) -> &'static str {
        match self {
            Location::Catalog => "catalog",
            Location::Custom => "custom",
        }
    }
}

/// A verified model directory, ready to load.
#[derive(Clone, Debug)]
pub struct InstalledModel {
    /// The registry key: the catalog id, or `custom-<16hex>` for imports.
    pub id: ModelId,
    pub dir: PathBuf,
    pub location: Location,
    pub manifest: Manifest,
    /// True when this open re-hashed the artifacts (no receipt, or a stamp changed).
    pub rehashed: bool,
}

impl InstalledModel {
    /// What History stores with every take (AC-13.1): the registry id and root digest.
    pub fn model_ref(&self) -> ModelRef {
        ModelRef {
            id: self.id.clone(),
            sha256: self.manifest.root_sha256,
        }
    }

    pub fn manifest_json(&self) -> serde_json::Value {
        serde_json::to_value(&self.manifest).unwrap_or_default()
    }
}

/// What `status` sees without hashing anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelStatus {
    /// Installed; `receipt_current` is false when the next open will re-hash.
    Ready {
        receipt_current: bool,
    },
    /// Installed against other pins; the next fetch or migration replaces it.
    Outdated,
    /// An interrupted install; a fetch resumes it.
    Partial {
        present_bytes: u64,
        total_bytes: u64,
    },
    Missing,
}

/// One artifact's identity at verification time (04 §6.1 receipt rule: never `st_dev`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileStamp {
    path: String,
    size: u64,
    mtime_ns: u64,
    inode: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Receipt {
    schema_version: u32,
    root_sha256: Sha256,
    total_bytes: u64,
    verified_at_ms: i64,
    /// Filled by the Core ML placement check (04 §3.3) once it runs at install.
    preferred_ane_op_pct: Option<f64>,
    files: Vec<FileStamp>,
}

/// Where an install step got an artifact from.
#[derive(Debug)]
pub enum Step<'a> {
    /// Already in the staging directory and verified (an earlier attempt).
    Kept,
    /// Written by this source and verified.
    Supplied(&'a str),
}

/// Somewhere artifacts come from: a local directory or (feature `download`) HTTPS.
pub trait ArtifactSource {
    fn label(&self) -> &str;
    /// Write `art` to `dst`. `Ok(false)` when this source doesn't have it. `dst` may
    /// hold a prefix from an interrupted attempt; a resumable source appends to it.
    /// The registry checks size and SHA-256 afterwards.
    fn supply(&mut self, art: &Artifact, dst: &Path) -> Result<bool, ModelError>;
}

/// A directory laid out like the manifest (the S1 fetch, an import). Copies use
/// `std::fs::copy`, which clones on APFS, so a same-volume copy takes no space.
pub struct LocalDir {
    root: PathBuf,
    label: String,
}

impl LocalDir {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            label: root.display().to_string(),
            root,
        }
    }

    /// Every artifact is present at its pinned size (no hashing). Symlinks are followed.
    pub fn has_all(&self, m: &Manifest) -> bool {
        m.artifacts.iter().all(|a| {
            fs::metadata(self.root.join(&a.path))
                .is_ok_and(|md| md.is_file() && md.len() == a.bytes)
        })
    }
}

impl ArtifactSource for LocalDir {
    fn label(&self) -> &str {
        &self.label
    }

    fn supply(&mut self, art: &Artifact, dst: &Path) -> Result<bool, ModelError> {
        let src = self.root.join(&art.path);
        match fs::metadata(&src) {
            Ok(md) if md.is_file() && md.len() == art.bytes => {}
            _ => return Ok(false),
        }
        let _ = fs::remove_file(dst);
        let copied =
            fs::copy(&src, dst).and_then(|_| File::options().write(true).open(dst)?.sync_all());
        if let Err(e) = copied {
            let _ = fs::remove_file(dst);
            return Err(io_err(&src)(e));
        }
        Ok(true)
    }
}

/// One file on disk supplying a manifest's single artifact (a GGUF added from disk), copied
/// with `std::fs::copy` (an APFS clone on the same volume).
struct SingleFile {
    file: PathBuf,
    label: String,
}

impl ArtifactSource for SingleFile {
    fn label(&self) -> &str {
        &self.label
    }

    fn supply(&mut self, art: &Artifact, dst: &Path) -> Result<bool, ModelError> {
        match fs::metadata(&self.file) {
            Ok(md) if md.is_file() && md.len() == art.bytes => {}
            _ => return Ok(false),
        }
        let _ = fs::remove_file(dst);
        let copied = fs::copy(&self.file, dst)
            .and_then(|_| File::options().write(true).open(dst)?.sync_all());
        if let Err(e) = copied {
            let _ = fs::remove_file(dst);
            return Err(io_err(&self.file)(e));
        }
        Ok(true)
    }
}

/// A streamed SHA-256 of a whole file.
pub fn hash_file(path: &Path) -> Result<Sha256, ModelError> {
    let mut f = File::open(path).map_err(io_err(path))?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(io_err(path))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(Sha256(h.finalize().into()))
}

/// The S1 fetch locations the default model migrates from: `$PARLIQ_MODELS/nemotron-en`,
/// then `~/parliq-models/nemotron-en` (often a symlink; it is followed).
pub fn legacy_s1_dirs(parliq_models: Option<std::ffi::OsString>, home: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = parliq_models
        .map(PathBuf::from)
        .into_iter()
        .chain([home.join("parliq-models")])
        .map(|d| d.join("nemotron-en"))
        .collect();
    dirs.dedup();
    dirs
}

/// `models/` under one profile's data directory.
#[derive(Clone, Debug)]
pub struct Registry {
    root: PathBuf,
    catalog: Vec<Manifest>,
}

impl Registry {
    /// `data_dir` is [`crate::data_dir`] for the running profile.
    pub fn new(data_dir: &Path) -> Self {
        Self::with_catalog(data_dir, catalog::all().collect())
    }

    /// A registry checked against other pins than the compiled-in catalog (fixture tests).
    pub fn with_catalog(data_dir: &Path, catalog: Vec<Manifest>) -> Self {
        Self {
            root: data_dir.join("models"),
            catalog,
        }
    }

    /// The compiled-in pins for `id`, else the user's (a Hugging Face add).
    fn pinned(&self, id: &ModelId) -> Option<Manifest> {
        self.catalog
            .iter()
            .find(|m| &m.id == id)
            .cloned()
            .or_else(|| self.user_entry(id))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Every compiled-in manifest, in catalog order.
    pub fn catalog(&self) -> &[Manifest] {
        &self.catalog
    }

    /// Catalog ids live under `catalog/`, everything else (imports, user adds) under
    /// `custom/`.
    fn locate(&self, id: &ModelId) -> (Location, Option<Manifest>, PathBuf) {
        let pinned = self.pinned(id);
        let loc = if self.catalog.iter().any(|m| &m.id == id) {
            Location::Catalog
        } else {
            Location::Custom
        };
        let dir = self.root.join(loc.as_str()).join(id.as_str());
        (loc, pinned, dir)
    }

    fn user_path(&self, id: &ModelId) -> PathBuf {
        self.root.join(USER_CATALOG).join(format!("{id}.json"))
    }

    /// A user-added pin set, if `id` has one that parses and validates.
    pub fn user_entry(&self, id: &ModelId) -> Option<Manifest> {
        let m = read_manifest(&self.user_path(id)).ok()?;
        (&m.id == id).then_some(m)
    }

    /// The user's added pins, by id. A malformed file is skipped with a warning.
    pub fn user_entries(&self) -> Vec<Manifest> {
        let dir = self.root.join(USER_CATALOG);
        let mut out: Vec<Manifest> = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| {
                read_manifest(&e.path())
                    .map_err(|err| tracing::warn!(error = %err, "user model pins skipped"))
                    .ok()
            })
            .collect();
        out.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        out
    }

    /// Ids installed under `custom/` (imports and user adds), sorted.
    pub fn custom_installed(&self) -> Vec<ModelId> {
        let mut ids: Vec<ModelId> = fs::read_dir(self.root.join(Location::Custom.as_str()))
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().join(MANIFEST_FILE).is_file())
            .filter_map(|e| ModelId::new(e.file_name().to_string_lossy().into_owned()).ok())
            .collect();
        ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        ids
    }

    /// The manifest an installed or pinned model has: the installed copy's, else its pins.
    pub fn manifest(&self, id: &ModelId) -> Option<Manifest> {
        let (_, pinned, dir) = self.locate(id);
        read_manifest(&dir.join(MANIFEST_FILE)).ok().or(pinned)
    }

    /// Saves a user-added pin set (a Hugging Face add, ADR-111): GGUF only, never a
    /// catalog id. Saving the same id again replaces its pins (re-adding updates them).
    pub fn add_user(&self, m: &Manifest) -> Result<(), ModelError> {
        gguf::validate(m)?;
        if self.catalog.iter().any(|c| c.id == m.id) {
            return Err(ModelError::PinMismatch(m.id.clone()));
        }
        let _lock = self.lock()?;
        let dir = self.root.join(USER_CATALOG);
        fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        write_json_atomic(&self.user_path(&m.id), m)
    }

    /// Hashes a GGUF file on disk, checks its header against the transcribe.cpp contract
    /// and copies it into `custom/` (ADR-111 "add a GGUF file from disk").
    pub fn import_gguf_file(&self, path: &Path) -> Result<InstalledModel, ModelError> {
        let md = fs::metadata(path).map_err(io_err(path))?;
        if !md.is_file() {
            return Err(ModelError::Missing(path.display().to_string()));
        }
        let header = gguf::read_file_header(path).map_err(|e| match e.into_inner() {
            Some(inner) => match inner.downcast::<gguf::GgufError>() {
                Ok(g) => ModelError::Gguf(*g),
                Err(other) => ModelError::Io {
                    path: path.to_path_buf(),
                    source: io::Error::other(other),
                },
            },
            None => ModelError::Missing(path.display().to_string()),
        })?;
        gguf::supported(&header)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let sha256 = hash_file(path)?;
        let m = gguf::user_manifest(
            &header,
            &gguf::FileOrigin {
                repo: None,
                commit: None,
                path: name.clone(),
                bytes: md.len(),
                sha256,
                card_license: None,
            },
        )?;
        let mut src = SingleFile {
            file: path.to_path_buf(),
            label: path.display().to_string(),
        };
        let id = m.id.clone();
        self.install(&m, Location::Custom, &id, &mut [&mut src], &mut |_, _| {})
    }

    pub fn status(&self, id: &ModelId) -> ModelStatus {
        let (_, pinned, dir) = self.locate(id);
        if let Ok(m) = read_manifest(&dir.join(MANIFEST_FILE)) {
            if pinned.is_some_and(|p| !same_files(&p, &m)) {
                return ModelStatus::Outdated;
            }
            let receipt_current = read_receipt(&dir).is_some_and(|r| receipt_matches(&r, &m, &dir));
            return ModelStatus::Ready { receipt_current };
        }
        let staging = partial_dir(&dir);
        match (pinned, staging.is_dir()) {
            (Some(p), true) => ModelStatus::Partial {
                present_bytes: p
                    .artifacts
                    .iter()
                    .map(|a| {
                        fs::metadata(staging.join(&a.path)).map_or(0, |md| md.len().min(a.bytes))
                    })
                    .sum(),
                total_bytes: p.total_bytes(),
            },
            _ => ModelStatus::Missing,
        }
    }

    /// The installed model, trusting a current receipt and re-hashing otherwise. Runs at
    /// startup, never on the release path.
    pub fn open(&self, id: &ModelId) -> Result<InstalledModel, ModelError> {
        self.open_with(id, false)
    }

    /// Like [`open`](Self::open), but always re-hashes every artifact.
    pub fn verify(&self, id: &ModelId) -> Result<InstalledModel, ModelError> {
        self.open_with(id, true)
    }

    fn open_with(&self, id: &ModelId, force_hash: bool) -> Result<InstalledModel, ModelError> {
        let (location, pinned, dir) = self.locate(id);
        let path = dir.join(MANIFEST_FILE);
        if !path.is_file() {
            return Err(ModelError::NotInstalled(id.clone()));
        }
        let mut manifest = read_manifest(&path)?;
        if let Some(p) = pinned {
            if !same_files(&p, &manifest) {
                return Err(ModelError::Outdated(id.clone()));
            }
            if p != manifest {
                // Same files, newer metadata (e.g. a corrected contract field).
                write_json_atomic(&path, &p)?;
                manifest = p;
            }
        }
        let current =
            !force_hash && read_receipt(&dir).is_some_and(|r| receipt_matches(&r, &manifest, &dir));
        if !current {
            for a in &manifest.artifacts {
                check_file(&dir.join(&a.path), a)?;
            }
            write_receipt(&dir, &manifest)?;
        }
        Ok(InstalledModel {
            id: id.clone(),
            dir,
            location,
            manifest,
            rehashed: !current,
        })
    }

    /// [`open`](Self::open), else migrate from the first `legacy` directory that holds
    /// every pinned file at its pinned size. Files are cloned or copied and verified;
    /// nothing is downloaded.
    pub fn resolve(&self, id: &ModelId, legacy: &[PathBuf]) -> Result<InstalledModel, ModelError> {
        let err = match self.open(id) {
            Ok(m) => return Ok(m),
            Err(e) => e,
        };
        let replaceable = matches!(
            err,
            ModelError::NotInstalled(_)
                | ModelError::Outdated(_)
                | ModelError::Missing(_)
                | ModelError::SizeMismatch { .. }
                | ModelError::HashMismatch { .. }
                | ModelError::Io { .. }
        );
        let Some(pinned) = self.pinned(id).filter(|_| replaceable) else {
            return Err(err);
        };
        let (location, _, _) = self.locate(id);
        for dir in legacy {
            let mut src = LocalDir::new(dir);
            if src.has_all(&pinned) {
                tracing::info!(model = %id, from = %dir.display(), reason = %err, "migrating model into the registry");
                return self.install(&pinned, location, id, &mut [&mut src], &mut |_, _| {});
            }
        }
        Err(ModelError::Unavailable {
            id: id.clone(),
            tried: legacy.to_vec(),
        })
    }

    /// Imports a model directory (AC-15.5). With a `manifest.json`, the files are verified
    /// against it, and a catalog id's manifest must carry exactly this build's pins. A
    /// bare directory (the S1 fetch layout) is matched against the catalog by its files.
    pub fn import(&self, dir: &Path, adapter: Option<&str>) -> Result<InstalledModel, ModelError> {
        let mut src = LocalDir::new(dir);
        let mpath = dir.join(MANIFEST_FILE);
        let (manifest, location, id) = if mpath.is_file() {
            let m = read_manifest(&mpath)?;
            if let Some(a) = adapter
                && a != m.adapter_id
            {
                return Err(ModelError::AdapterMismatch {
                    expected: a.into(),
                    found: m.adapter_id,
                });
            }
            if !KNOWN_ADAPTERS.contains(&m.adapter_id.as_str()) {
                return Err(ModelError::UnsupportedAdapter(m.adapter_id));
            }
            match self.pinned(&m.id) {
                Some(p) if same_files(&p, &m) => {
                    let id = p.id.clone();
                    let (loc, _, _) = self.locate(&id);
                    (p, loc, id)
                }
                Some(_) => return Err(ModelError::PinMismatch(m.id)),
                None => {
                    let id = ModelId::new(format!("custom-{}", &m.root_sha256.to_string()[..16]))?;
                    (m, Location::Custom, id)
                }
            }
        } else {
            let p = self
                .catalog
                .iter()
                .filter(|p| adapter.is_none_or(|a| a == p.adapter_id))
                .find(|p| src.has_all(p))
                .cloned()
                .ok_or_else(|| ModelError::Unrecognized(dir.to_path_buf()))?;
            let id = p.id.clone();
            (p, Location::Catalog, id)
        };
        self.install(&manifest, location, &id, &mut [&mut src], &mut |_, _| {})
    }

    /// Downloads a catalog model over HTTPS from its pinned URLs, resuming an interrupted
    /// attempt and reusing verified files from `seeds` (e.g. [`legacy_s1_dirs`]) first.
    #[cfg(feature = "download")]
    /// `stop` pauses it (13 §2.11): [`ModelError::Paused`], with the verified files and
    /// the current file's prefix kept in `.partial/` for the next fetch to resume.
    pub fn fetch(
        &self,
        id: &ModelId,
        seeds: &[PathBuf],
        on_bytes: download::OnBytes,
        stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        progress: &mut dyn FnMut(&Artifact, Step<'_>),
    ) -> Result<InstalledModel, ModelError> {
        let pinned = self
            .pinned(id)
            .ok_or_else(|| ModelError::NotPinned(id.clone()))?;
        if let Ok(m) = self.open(id) {
            return Ok(m);
        }
        let mut locals: Vec<LocalDir> = seeds.iter().map(LocalDir::new).collect();
        let mut http = HttpSource::new(&pinned, on_bytes)?;
        if let Some(stop) = stop {
            http = http.with_stop(stop);
        }
        let mut sources: Vec<&mut dyn ArtifactSource> = locals
            .iter_mut()
            .map(|l| l as &mut dyn ArtifactSource)
            .collect();
        sources.push(&mut http);
        let (location, _, _) = self.locate(id);
        self.install(&pinned, location, id, &mut sources, progress)
    }

    /// Stage, verify, write the receipt, rename into place (04 §6.3). Holds the registry
    /// lock throughout. On failure the `.partial` directory stays for the next attempt,
    /// minus any file that failed its check.
    pub fn install(
        &self,
        manifest: &Manifest,
        location: Location,
        id: &ModelId,
        sources: &mut [&mut dyn ArtifactSource],
        progress: &mut dyn FnMut(&Artifact, Step<'_>),
    ) -> Result<InstalledModel, ModelError> {
        manifest.validate().map_err(|e| ModelError::Manifest {
            path: PathBuf::from(id.as_str()),
            source: e.into(),
        })?;
        let _lock = self.lock()?;
        let dir = self.root.join(location.as_str()).join(id.as_str());
        let staging = partial_dir(&dir);
        fs::create_dir_all(&staging).map_err(io_err(&staging))?;
        for art in &manifest.artifacts {
            let dst = staging.join(&art.path);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(io_err(parent))?;
            }
            if fs::metadata(&dst).is_ok_and(|m| m.len() == art.bytes) {
                if check_file(&dst, art).is_ok() {
                    progress(art, Step::Kept);
                    continue;
                }
                let _ = fs::remove_file(&dst);
            }
            let mut outcome = Err(ModelError::Missing(art.path.clone()));
            for src in sources.iter_mut() {
                match src.supply(art, &dst) {
                    Ok(false) => continue,
                    Ok(true) => match check_file(&dst, art) {
                        Ok(()) => {
                            progress(art, Step::Supplied(src.label()));
                            outcome = Ok(());
                            break;
                        }
                        Err(e) => {
                            let _ = fs::remove_file(&dst);
                            outcome = Err(e);
                        }
                    },
                    Err(e) => outcome = Err(e),
                }
            }
            outcome?;
        }
        write_json_atomic(&staging.join(MANIFEST_FILE), manifest)?;
        write_receipt(&staging, manifest)?;
        swap_in(&staging, &dir)?;
        Ok(InstalledModel {
            id: id.clone(),
            dir,
            location,
            manifest: manifest.clone(),
            rehashed: true,
        })
    }

    /// Deletes an installed model or a paused download (13 §2.11) and returns the bytes
    /// freed. Only the manifest's pinned artifacts and the registry's own files
    /// (`manifest.json`, the receipt) are removed, then the directories they leave empty:
    /// anything else someone put there stays. A user-added model's pins go too, so it
    /// leaves the list (re-adding it is how it comes back). The caller refuses the model in
    /// use.
    pub fn remove(&self, id: &ModelId) -> Result<u64, ModelError> {
        let _lock = self.lock()?;
        // Files first, while the pins still name a paused download's artifacts.
        let freed = self.remove_files(id);
        let user = self.user_path(id);
        let forgot = user.is_file() && fs::remove_file(&user).is_ok();
        match freed {
            Ok(0) | Err(ModelError::NotInstalled(_)) if forgot => {
                tracing::info!(model = %id, "user model pins removed");
                Ok(0)
            }
            other => other,
        }
    }

    fn remove_files(&self, id: &ModelId) -> Result<u64, ModelError> {
        let (_, pinned, dir) = self.locate(id);
        let installed = read_manifest(&dir.join(MANIFEST_FILE)).ok();
        if installed.is_none() && pinned.is_none() {
            return Err(ModelError::NotInstalled(id.clone()));
        }
        let staging = partial_dir(&dir);
        let mut freed = 0u64;
        for root in [&dir, &staging] {
            let mut files: Vec<PathBuf> = installed
                .iter()
                .chain(pinned.iter())
                .flat_map(|m| m.artifacts.iter().map(|a| root.join(&a.path)))
                .collect();
            files.push(root.join(MANIFEST_FILE));
            files.push(root.join(RECEIPT_FILE));
            files.sort();
            files.dedup();
            for f in &files {
                if let Ok(md) = fs::symlink_metadata(f)
                    && md.is_file()
                {
                    fs::remove_file(f).map_err(io_err(f))?;
                    freed += md.len();
                }
            }
            // Directories the artifacts lived in, deepest first; a non-empty one stays.
            let mut dirs: Vec<PathBuf> = files
                .iter()
                .flat_map(|f| {
                    f.ancestors()
                        .skip(1)
                        .map(Path::to_path_buf)
                        .collect::<Vec<_>>()
                })
                .filter(|d| d.starts_with(root))
                .collect();
            dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
            dirs.dedup();
            for d in dirs {
                let _ = fs::remove_dir(&d);
            }
        }
        if freed == 0 {
            return Err(ModelError::NotInstalled(id.clone()));
        }
        tracing::info!(model = %id, freed, "model removed");
        Ok(freed)
    }

    fn lock(&self) -> Result<File, ModelError> {
        fs::create_dir_all(&self.root).map_err(io_err(&self.root))?;
        let path = self.root.join(LOCK_FILE);
        let f = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(io_err(&path))?;
        match f.try_lock() {
            Ok(()) => Ok(f),
            Err(fs::TryLockError::WouldBlock) => Err(ModelError::Busy(path)),
            Err(fs::TryLockError::Error(e)) => Err(io_err(&path)(e)),
        }
    }
}

fn partial_dir(dir: &Path) -> PathBuf {
    let mut name = dir.file_name().unwrap_or_default().to_os_string();
    name.push(PARTIAL_SUFFIX);
    dir.with_file_name(name)
}

/// The artifact lists match (the root digest covers paths and hashes; sizes too).
fn same_files(a: &Manifest, b: &Manifest) -> bool {
    a.root_sha256 == b.root_sha256 && a.artifacts == b.artifacts
}

fn read_manifest(path: &Path) -> Result<Manifest, ModelError> {
    let text = fs::read_to_string(path).map_err(io_err(path))?;
    let mut m = Manifest::parse(&text).map_err(|source| ModelError::Manifest {
        path: path.to_path_buf(),
        source,
    })?;
    gguf::tidy_display_name(&mut m);
    Ok(m)
}

fn read_receipt(dir: &Path) -> Option<Receipt> {
    let text = fs::read_to_string(dir.join(RECEIPT_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn stamp(dir: &Path, a: &Artifact) -> Option<FileStamp> {
    let md = fs::metadata(dir.join(&a.path)).ok()?;
    let mtime_ns = md
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(FileStamp {
        path: a.path.clone(),
        size: md.len(),
        mtime_ns: u64::try_from(mtime_ns).ok()?,
        inode: inode(&md),
    })
}

#[cfg(unix)]
fn inode(md: &fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(md.ino())
}

/// Windows has no stable inode in std; size and mtime carry the receipt there.
#[cfg(not(unix))]
fn inode(_md: &fs::Metadata) -> Option<u64> {
    None
}

fn receipt_matches(r: &Receipt, m: &Manifest, dir: &Path) -> bool {
    r.schema_version == 1
        && r.root_sha256 == m.root_sha256
        && r.files.len() == m.artifacts.len()
        && m.artifacts
            .iter()
            .zip(&r.files)
            .all(|(a, f)| f.size == a.bytes && stamp(dir, a).as_ref() == Some(f))
}

fn write_receipt(dir: &Path, m: &Manifest) -> Result<(), ModelError> {
    let files = m
        .artifacts
        .iter()
        .map(|a| stamp(dir, a).ok_or_else(|| ModelError::Missing(a.path.clone())))
        .collect::<Result<Vec<_>, _>>()?;
    let receipt = Receipt {
        schema_version: 1,
        root_sha256: m.root_sha256,
        total_bytes: m.total_bytes(),
        verified_at_ms: crate::now_ms(),
        preferred_ane_op_pct: None,
        files,
    };
    write_json_atomic(&dir.join(RECEIPT_FILE), &receipt)
}

/// Size, then a streamed SHA-256 against the pin.
fn check_file(path: &Path, a: &Artifact) -> Result<(), ModelError> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(ModelError::Missing(a.path.clone()));
        }
        Err(e) => return Err(io_err(path)(e)),
    };
    let len = f.metadata().map_err(io_err(path))?.len();
    if len != a.bytes {
        return Err(ModelError::SizeMismatch {
            path: a.path.clone(),
            expected: a.bytes,
            actual: len,
        });
    }
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(io_err(path))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let actual = Sha256(h.finalize().into());
    if actual != a.sha256 {
        return Err(ModelError::HashMismatch {
            path: a.path.clone(),
            expected: a.sha256,
            actual,
        });
    }
    Ok(())
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<(), ModelError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".{}.{seq}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let text = serde_json::to_vec_pretty(value).unwrap_or_default();
    let write = || -> io::Result<()> {
        let mut f = File::options().write(true).create_new(true).open(&tmp)?;
        f.write_all(&text)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    };
    let r = write();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r.map_err(io_err(path))
}

/// Renames `staging` to `dir`, moving an existing `dir` aside first and deleting it after.
/// Rolls `old` back to `dir` if moving `staging` into place fails.
fn swap_in(staging: &Path, dir: &Path) -> Result<(), ModelError> {
    if dir.exists() {
        let mut old = dir.as_os_str().to_os_string();
        old.push(".old");
        let old = PathBuf::from(old);
        if old.exists() {
            fs::remove_dir_all(&old).map_err(io_err(&old))?;
        }
        fs::rename(dir, &old).map_err(io_err(dir))?;
        if let Err(e) = fs::rename(staging, dir) {
            let _ = fs::rename(&old, dir);
            return Err(io_err(dir)(e));
        }
        let _ = fs::remove_dir_all(&old);
    } else {
        fs::rename(staging, dir).map_err(io_err(dir))?;
    }
    if let Some(parent) = dir.parent()
        && let Ok(d) = File::open(parent)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod swap_tests {
    use super::*;

    // review 2026-11-28 C21c: swap_in rolls back dir.old → dir when moving staging into place fails.
    #[test]
    fn swap_in_rolls_back_on_staging_rename_error() {
        let base = std::env::temp_dir().join(format!("parliq-swap-{}", ulid::Ulid::generate()));
        let dir = base.join("model");
        let missing_staging = base.join("model.partial");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("keep.txt"), "original").unwrap();

        let err = swap_in(&missing_staging, &dir).unwrap_err();
        assert!(matches!(err, ModelError::Io { .. }));
        assert_eq!(
            fs::read_to_string(dir.join("keep.txt")).unwrap(),
            "original",
            "existing directory must be restored on swap failure"
        );
        let _ = fs::remove_dir_all(&base);
    }
}
