//! Model registry (04 §6) over small local fixture files: verification, atomic
//! install, resume, migration from the S1 fetch and manual import. No network.

#![allow(clippy::unwrap_used)] // fixture helpers outside #[test] fns

use parliq_core::{ModelId, Sha256};
use parliq_store::models::{
    Artifact, ArtifactSource, InstalledModel, LocalDir, Location, Manifest, ModelError,
    ModelStatus, Registry, manifest,
};
use sha2::Digest;
use std::fs;
use std::path::{Path, PathBuf};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("parliq-models-test-{}", ulid::Ulid::generate()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const FILES: &[(&str, &[u8])] = &[
    (
        "encoder-v2/1120ms/enc.mlmodelc/weights/weight.bin",
        &[7u8; 3000],
    ),
    ("encoder-v2/1120ms/enc.mlmodelc/model.mil", b"program(1.0)"),
    (
        "nemotron_coreml_1120ms/tokenizer.json",
        b"{\"0\":\"<unk>\"}",
    ),
];

fn manifest_for(id: &str, files: &[(&str, &[u8])]) -> Manifest {
    let artifacts: Vec<Artifact> = files
        .iter()
        .map(|(p, b)| Artifact {
            role: "encoder".into(),
            path: (*p).into(),
            bytes: b.len() as u64,
            sha256: Sha256(sha2::Sha256::digest(b).into()),
        })
        .collect();
    let text = serde_json::json!({
        "schema_version": 1,
        "id": id,
        "display_name": "Fixture",
        "adapter_id": "coreml-nemotron-en-v2",
        "family": "fastconformer-rnnt",
        "backend": "coreml-ane",
        "license": { "upstream": "MIT" },
        "source": { "upstream_repo": "fixture/fixture", "upstream_sha": "0" },
        "audio": { "sample_rate": 16000, "lead_in_ms": 240, "n_mels": 128 },
        "root_sha256": manifest::root_sha256(&artifacts),
        "artifacts": artifacts,
    });
    Manifest::parse(&text.to_string()).unwrap()
}

fn write_tree(root: &Path, files: &[(&str, &[u8])]) {
    for (p, b) in files {
        let f = root.join(p);
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(f, b).unwrap();
    }
}

fn id(s: &str) -> ModelId {
    ModelId::new(s).unwrap()
}

/// A source that writes `upto` bytes of each file and then fails, like a dropped
/// connection, or appends the rest when `upto` is `None` (counting resumed bytes).
struct Flaky {
    files: Vec<(String, Vec<u8>)>,
    upto: Option<usize>,
    resumed_from: Vec<u64>,
}
impl ArtifactSource for Flaky {
    fn label(&self) -> &str {
        "flaky"
    }
    fn supply(&mut self, art: &Artifact, dst: &Path) -> Result<bool, ModelError> {
        let Some((_, bytes)) = self.files.iter().find(|(p, _)| p == &art.path) else {
            return Ok(false);
        };
        let have = fs::metadata(dst).map_or(0, |m| m.len()) as usize;
        let end = self.upto.map_or(bytes.len(), |u| u.min(bytes.len()));
        if have > 0 {
            self.resumed_from.push(have as u64);
        }
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dst)
            .unwrap();
        std::io::Write::write_all(&mut f, &bytes[have.min(end)..end]).unwrap();
        if end < bytes.len() {
            return Err(ModelError::Http {
                url: art.path.clone(),
                reason: "connection reset".into(),
            });
        }
        Ok(true)
    }
}

fn owned(files: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
    files
        .iter()
        .map(|(p, b)| ((*p).into(), b.to_vec()))
        .collect()
}

// AC-18.2: a file that fails its SHA-256 never becomes visible; the install stays
// staged, and only the bad file is dropped.
#[test]
fn bad_hash_never_installs() {
    let tmp = TempDir::new();
    let m = manifest_for("fixture-en", FILES);
    let reg = Registry::with_catalog(&tmp.0, vec![m.clone()]);
    let src_dir = tmp.0.join("src");
    let mut tampered = owned(FILES);
    tampered[0].1[10] ^= 1;
    for (p, b) in &tampered {
        write_tree(&src_dir, &[(p.as_str(), b.as_slice())]);
    }
    let err = reg
        .install(
            &m,
            Location::Catalog,
            &m.id,
            &mut [&mut LocalDir::new(&src_dir)],
            &mut |_, _| {},
        )
        .unwrap_err();
    assert!(
        matches!(err, ModelError::HashMismatch { ref path, .. } if path == FILES[0].0),
        "{err}"
    );
    let final_dir = reg.root().join("catalog/fixture-en");
    assert!(!final_dir.exists());
    assert!(
        !reg.root()
            .join("catalog/fixture-en.partial")
            .join(FILES[0].0)
            .exists()
    );
    assert_eq!(
        reg.open(&m.id).unwrap_err().to_string(),
        "model fixture-en is not installed"
    );
    assert!(matches!(reg.status(&m.id), ModelStatus::Partial { .. }));
}

// AC-18.2: an interrupted download resumes from the bytes already on disk, and the
// result is verified and installed atomically with a receipt.
#[test]
fn interrupted_install_resumes() {
    let tmp = TempDir::new();
    let m = manifest_for("fixture-en", FILES);
    let reg = Registry::with_catalog(&tmp.0, vec![m.clone()]);
    let mut first = Flaky {
        files: owned(FILES),
        upto: Some(1000),
        resumed_from: vec![],
    };
    assert!(matches!(
        reg.install(
            &m,
            Location::Catalog,
            &m.id,
            &mut [&mut first],
            &mut |_, _| {}
        ),
        Err(ModelError::Http { .. })
    ));
    assert_eq!(
        reg.status(&m.id),
        ModelStatus::Partial {
            present_bytes: 1000,
            total_bytes: m.total_bytes()
        }
    );
    let mut second = Flaky {
        files: owned(FILES),
        upto: None,
        resumed_from: vec![],
    };
    let got = reg
        .install(
            &m,
            Location::Catalog,
            &m.id,
            &mut [&mut second],
            &mut |_, _| {},
        )
        .unwrap();
    assert_eq!(second.resumed_from, vec![1000]);
    assert_eq!(got.dir, reg.root().join("catalog/fixture-en"));
    assert!(!reg.root().join("catalog/fixture-en.partial").exists());
    assert!(got.dir.join("receipt.verified.json").is_file());
    assert_eq!(
        reg.status(&m.id),
        ModelStatus::Ready {
            receipt_current: true
        }
    );
    assert_eq!(fs::read(got.dir.join(FILES[0].0)).unwrap(), FILES[0].1);
}

// The S1 fetch migrates into the registry without a download, through a symlinked
// source (the MBP's ~/parliq-models -> ~/Code/p/Parliq/models), and the manifest's
// lead_in_ms is what the engine gets. Later opens trust the receipt; a changed file is
// re-hashed, caught, and replaced from the source again.
#[test]
fn migrates_from_symlinked_s1_fetch() {
    let tmp = TempDir::new();
    let m = manifest_for("fixture-en", FILES);
    let reg = Registry::with_catalog(&tmp.0.join("Parliq Dev"), vec![m.clone()]);
    let real = tmp.0.join("Code/p/Parliq/models");
    write_tree(&real.join("nemotron-en"), FILES);
    let home = tmp.0.join("home");
    fs::create_dir_all(&home).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real, home.join("parliq-models")).unwrap();
    #[cfg(not(unix))]
    copy_dir(&real, &home.join("parliq-models"));
    let legacy = parliq_store::models::legacy_s1_dirs(None, &home);
    assert_eq!(legacy, vec![home.join("parliq-models/nemotron-en")]);
    let missing = reg.resolve(&m.id, &[tmp.0.join("nowhere")]).unwrap_err();
    assert!(
        matches!(missing, ModelError::Unavailable { .. }),
        "{missing}"
    );

    let got: InstalledModel = reg.resolve(&m.id, &legacy).unwrap();
    assert_eq!(got.manifest.audio.lead_in_ms, 240);
    assert_eq!(got.model_ref().sha256, m.root_sha256);
    assert_eq!(got.location, Location::Catalog);
    // An independent copy: the source stays untouched and usable.
    assert!(real.join("nemotron-en").join(FILES[1].0).is_file());
    assert!(
        !fs::symlink_metadata(got.dir.join(FILES[1].0))
            .unwrap()
            .file_type()
            .is_symlink()
    );

    assert!(!reg.open(&m.id).unwrap().rehashed);
    // Same bytes rewritten: new mtime, so the next open re-hashes and refreshes the receipt.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(got.dir.join(FILES[1].0), FILES[1].1).unwrap();
    assert!(reg.open(&m.id).unwrap().rehashed);
    assert!(!reg.open(&m.id).unwrap().rehashed);
    // Same size, different bytes: caught, then healed from the S1 fetch.
    fs::write(got.dir.join(FILES[1].0), b"program(2.0)").unwrap();
    assert!(matches!(
        reg.open(&m.id),
        Err(ModelError::HashMismatch { .. })
    ));
    assert!(reg.resolve(&m.id, &legacy).unwrap().rehashed);
    assert_eq!(fs::read(got.dir.join(FILES[1].0)).unwrap(), FILES[1].1);
    assert!(!reg.root().join("catalog/fixture-en.old").exists());
}

#[cfg(not(unix))]
fn copy_dir(from: &Path, to: &Path) {
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dst = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            fs::create_dir_all(&dst).unwrap();
            copy_dir(&e.path(), &dst);
        } else {
            fs::copy(e.path(), dst).unwrap();
        }
    }
}

// AC-15.5: an import with a manifest is verified against pins; a catalog id must
// carry this build's pins, other ids land in custom/, unknown adapters are refused,
// and a bare S1-layout directory is recognised by its files.
#[test]
fn import_rules() {
    let tmp = TempDir::new();
    let pinned = manifest_for("fixture-en", FILES);
    let reg = Registry::with_catalog(&tmp.0, vec![pinned.clone()]);
    let dir = |name: &str, m: &Manifest, files: &[(&str, &[u8])]| {
        let d = tmp.0.join("imports").join(name);
        write_tree(&d, files);
        fs::write(d.join("manifest.json"), serde_json::to_vec(m).unwrap()).unwrap();
        d
    };

    let mut other_adapter = manifest_for("custom-thing", FILES);
    other_adapter.adapter_id = "gguf-unknown".into();
    let d = dir("adapter", &other_adapter, FILES);
    assert!(
        matches!(reg.import(&d, None), Err(ModelError::UnsupportedAdapter(a)) if a == "gguf-unknown")
    );
    assert!(matches!(
        reg.import(&d, Some("coreml-nemotron-en-v2")),
        Err(ModelError::AdapterMismatch { .. })
    ));

    let changed: Vec<(&str, &[u8])> = vec![FILES[0], FILES[1], (FILES[2].0, b"{}")];
    let d = dir("repinned", &manifest_for("fixture-en", &changed), &changed);
    assert!(matches!(
        reg.import(&d, None),
        Err(ModelError::PinMismatch(_))
    ));

    let custom = manifest_for("my-export", &changed);
    let d = dir("custom", &custom, &changed);
    let got = reg.import(&d, None).unwrap();
    assert_eq!(got.location, Location::Custom);
    let want_id = format!("custom-{}", &custom.root_sha256.to_string()[..16]);
    assert_eq!(got.id, id(&want_id));
    assert!(reg.open(&id(&want_id)).is_ok());

    // A manifest that lies about a file's bytes is caught at the file, not trusted.
    let mut lying = manifest_for("liar", FILES);
    lying.artifacts[2].sha256 = Sha256([1; 32]);
    lying.root_sha256 = manifest::root_sha256(&lying.artifacts);
    let d = dir("liar", &lying, FILES);
    assert!(matches!(
        reg.import(&d, None),
        Err(ModelError::HashMismatch { .. })
    ));

    let bare = tmp.0.join("imports/bare");
    write_tree(&bare, FILES);
    assert_eq!(reg.import(&bare, None).unwrap().id, id("fixture-en"));
    let partial = tmp.0.join("imports/partial");
    write_tree(&partial, &FILES[..2]);
    assert!(matches!(
        reg.import(&partial, None),
        Err(ModelError::Unrecognized(_))
    ));
}

// AC-18.2: a model installed against other pins is never loaded as if current.
#[test]
fn outdated_pins_are_not_loaded() {
    let tmp = TempDir::new();
    let old = manifest_for("fixture-en", FILES);
    let src = tmp.0.join("src");
    write_tree(&src, FILES);
    Registry::with_catalog(&tmp.0, vec![old.clone()])
        .install(
            &old,
            Location::Catalog,
            &old.id,
            &mut [&mut LocalDir::new(&src)],
            &mut |_, _| {},
        )
        .unwrap();
    let newer: Vec<(&str, &[u8])> = vec![FILES[0], FILES[1], (FILES[2].0, b"{}")];
    let reg = Registry::with_catalog(&tmp.0, vec![manifest_for("fixture-en", &newer)]);
    assert_eq!(reg.status(&old.id), ModelStatus::Outdated);
    assert!(matches!(reg.open(&old.id), Err(ModelError::Outdated(_))));
}

// 13 §2.11 delete: an installed model and a paused download's prefix both go, with the
// freed size; only pinned artifacts and the registry's own files are removed, so a file
// someone else put in the directory stays (and keeps its directory).
#[test]
fn remove_deletes_pinned_files_only() {
    let tmp = TempDir::new();
    let m = manifest_for("fixture-en", FILES);
    let reg = Registry::with_catalog(&tmp.0, vec![m.clone()]);
    let src_dir = tmp.0.join("src");
    write_tree(&src_dir, FILES);
    let got = reg
        .install(
            &m,
            Location::Catalog,
            &m.id,
            &mut [&mut LocalDir::new(&src_dir)],
            &mut |_, _| {},
        )
        .unwrap();
    let stray = got.dir.join("nemotron_coreml_1120ms/notes.txt");
    fs::write(&stray, b"mine").unwrap();
    let freed = reg.remove(&m.id).unwrap();
    assert!(freed >= m.total_bytes(), "{freed}");
    assert_eq!(reg.status(&m.id), ModelStatus::Missing);
    assert!(stray.is_file(), "a file outside the pins stays");
    assert!(
        !got.dir.join("encoder-v2").exists(),
        "emptied directories go"
    );

    // A paused download: the prefix in `.partial/` goes too.
    let mut first = Flaky {
        files: owned(FILES),
        upto: Some(1000),
        resumed_from: vec![],
    };
    let _ = reg.install(
        &m,
        Location::Catalog,
        &m.id,
        &mut [&mut first],
        &mut |_, _| {},
    );
    assert!(matches!(reg.status(&m.id), ModelStatus::Partial { .. }));
    assert_eq!(reg.remove(&m.id).unwrap(), 1000);
    assert_eq!(reg.status(&m.id), ModelStatus::Missing);
    assert!(matches!(
        reg.remove(&m.id),
        Err(ModelError::NotInstalled(_))
    ));
}

/// A synthetic GGUF v3 file: a whisper header (as handy-computer's files declare it) and a
/// few bytes standing in for the tensors.
fn gguf_file(path: &Path, arch: &str) {
    let mut b = Vec::new();
    b.extend_from_slice(b"GGUF");
    b.extend_from_slice(&3u32.to_le_bytes());
    b.extend_from_slice(&0u64.to_le_bytes());
    let kv: [(&str, &str); 3] = [
        ("general.architecture", arch),
        ("general.name", "Fixture Whisper"),
        ("general.license", "mit"),
    ];
    b.extend_from_slice(&(kv.len() as u64 + 1).to_le_bytes());
    let s = |b: &mut Vec<u8>, v: &str| {
        b.extend_from_slice(&(v.len() as u64).to_le_bytes());
        b.extend_from_slice(v.as_bytes());
    };
    for (k, v) in kv {
        s(&mut b, k);
        b.extend_from_slice(&8u32.to_le_bytes());
        s(&mut b, v);
    }
    s(&mut b, "general.languages");
    b.extend_from_slice(&9u32.to_le_bytes());
    b.extend_from_slice(&8u32.to_le_bytes());
    b.extend_from_slice(&2u64.to_le_bytes());
    s(&mut b, "en");
    s(&mut b, "nl");
    b.extend_from_slice(&[0u8; 512]);
    fs::write(path, b).unwrap();
}

// ADR-111 (add a GGUF file from disk): the file is hashed, its header checked, and it
// installs under custom/ by digest; it deletes like any model and leaves no pins behind.
#[test]
fn gguf_from_disk_installs_and_deletes() {
    let tmp = TempDir::new();
    let reg = Registry::with_catalog(&tmp.0, Vec::new());
    let file = tmp.0.join("my-whisper-Q8_0.gguf");
    gguf_file(&file, "whisper");
    let m = reg.import_gguf_file(&file).unwrap();
    assert_eq!(m.location, Location::Custom);
    assert!(m.id.as_str().starts_with("custom-"));
    assert_eq!(m.manifest.caps().languages, vec!["en", "nl"]);
    assert!(m.manifest.download.is_none());
    assert_eq!(reg.custom_installed(), vec![m.id.clone()]);
    assert!(matches!(reg.open(&m.id), Ok(o) if !o.rehashed));
    assert!(reg.remove(&m.id).unwrap() > 0);
    assert!(reg.custom_installed().is_empty());
    // An architecture with no adapter is refused before anything is copied.
    let llama = tmp.0.join("llama.gguf");
    gguf_file(&llama, "llama");
    assert!(matches!(
        reg.import_gguf_file(&llama),
        Err(ModelError::Gguf(
            parliq_store::models::gguf::GgufError::Unsupported(_)
        ))
    ));
    assert!(reg.custom_installed().is_empty());
}

// ADR-111 (models from Hugging Face): a user pin set is listed, resolves like a catalog
// entry (status, install, open), and deleting the model also forgets the pins, even when
// only a paused prefix exists.
#[test]
fn user_pins_install_and_forget() {
    use parliq_store::models::gguf;
    let tmp = TempDir::new();
    let reg = Registry::with_catalog(&tmp.0, Vec::new());
    let file = tmp.0.join("w.gguf");
    gguf_file(&file, "whisper");
    let bytes = fs::read(&file).unwrap();
    let header = gguf::read_file_header(&file).unwrap();
    let m = gguf::user_manifest(
        &header,
        &gguf::FileOrigin {
            repo: Some("org/repo".into()),
            commit: Some("9dd46e00ef0577e354e658c07b3ac5580e9cd211".into()),
            path: "w.gguf".into(),
            bytes: bytes.len() as u64,
            sha256: Sha256(sha2::Sha256::digest(&bytes).into()),
            card_license: None,
        },
    )
    .unwrap();
    reg.add_user(&m).unwrap();
    assert_eq!(reg.user_entries().len(), 1);
    assert_eq!(reg.status(&m.id), ModelStatus::Missing);
    // A paused download keeps its prefix; delete removes it and the pins.
    let mut flaky = Flaky {
        files: vec![("w.gguf".into(), bytes.clone())],
        upto: Some(100),
        resumed_from: vec![],
    };
    let _ = reg.install(
        &m,
        Location::Custom,
        &m.id,
        &mut [&mut flaky],
        &mut |_, _| {},
    );
    assert!(matches!(
        reg.status(&m.id),
        ModelStatus::Partial {
            present_bytes: 100,
            ..
        }
    ));
    assert_eq!(reg.remove(&m.id).unwrap(), 100);
    assert!(reg.user_entries().is_empty());
    // Added again and installed in full, it opens from custom/.
    reg.add_user(&m).unwrap();
    let mut full = Flaky {
        files: vec![("w.gguf".into(), bytes)],
        upto: None,
        resumed_from: vec![],
    };
    reg.install(
        &m,
        Location::Custom,
        &m.id,
        &mut [&mut full],
        &mut |_, _| {},
    )
    .unwrap();
    assert!(matches!(reg.status(&m.id), ModelStatus::Ready { .. }));
    assert_eq!(reg.open(&m.id).unwrap().location, Location::Custom);
}

// review 2026-11-28 C10: importing a directory whose manifest matches a user-added HF pin
// installs under custom/ (matching locate()), not catalog/ (where status() would report Missing).
#[test]
fn import_matching_user_hf_pin_installs_under_custom() {
    use parliq_store::models::{MANIFEST_FILE, gguf};

    let tmp = TempDir::new();
    let reg = Registry::with_catalog(&tmp.0, vec![]);
    let file = tmp.0.join("w.gguf");
    gguf_file(&file, "whisper");
    let bytes = fs::read(&file).unwrap();
    let header = gguf::read_file_header(&file).unwrap();
    let m = gguf::user_manifest(
        &header,
        &gguf::FileOrigin {
            repo: Some("org/repo".into()),
            commit: Some("9dd46e00ef0577e354e658c07b3ac5580e9cd211".into()),
            path: "w.gguf".into(),
            bytes: bytes.len() as u64,
            sha256: Sha256(sha2::Sha256::digest(&bytes).into()),
            card_license: None,
        },
    )
    .unwrap();
    reg.add_user(&m).unwrap();

    let src = tmp.0.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("w.gguf"), &bytes).unwrap();
    fs::write(
        src.join(MANIFEST_FILE),
        serde_json::to_string_pretty(&m).unwrap(),
    )
    .unwrap();

    let installed = reg.import(&src, None).unwrap();
    assert_eq!(installed.location, Location::Custom);
    assert_eq!(
        reg.status(&m.id),
        ModelStatus::Ready {
            receipt_current: true
        }
    );
    assert_eq!(reg.open(&m.id).unwrap().location, Location::Custom);
}

// review 2026-11-28 C12: concurrent verify() calls must not collide on a fixed .tmp filename.
#[test]
fn concurrent_verify_calls_do_not_race_on_receipt_tmp() {
    let tmp = TempDir::new();
    let files: &[(&str, &[u8])] = &[("a.bin", b"alpha"), ("b.bin", b"beta")];
    let m = manifest_for("conc-model", files);
    let src = tmp.0.join("src");
    write_tree(&src, files);
    let reg = Registry::with_catalog(&tmp.0, vec![m.clone()]);
    reg.import(&src, None).unwrap();

    let threads: Vec<_> = (0..8)
        .map(|_| {
            let r = reg.clone();
            let id = m.id.clone();
            std::thread::spawn(move || {
                for _ in 0..5 {
                    r.verify(&id).unwrap();
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(
        reg.status(&m.id),
        ModelStatus::Ready {
            receipt_current: true
        }
    );
}

// review 2026-11-28 C16: remove() deletes an Outdated model's installed files and a Missing
// user-added model's pin file.
#[test]
fn remove_handles_outdated_and_missing_user_models() {
    use parliq_store::models::gguf;

    let tmp = TempDir::new();
    let old_files: &[(&str, &[u8])] = &[("old.bin", b"old-weights")];
    let new_files: &[(&str, &[u8])] = &[("new.bin", b"new-weights-longer")];
    let v1 = manifest_for("outdated-m", old_files);
    let src1 = tmp.0.join("src1");
    write_tree(&src1, old_files);
    let reg_v1 = Registry::with_catalog(&tmp.0, vec![v1]);
    reg_v1.import(&src1, None).unwrap();

    let v2 = manifest_for("outdated-m", new_files);
    let reg_v2 = Registry::with_catalog(&tmp.0, vec![v2.clone()]);
    assert_eq!(reg_v2.status(&v2.id), ModelStatus::Outdated);
    let freed = reg_v2.remove(&v2.id).unwrap();
    assert!(freed >= b"old-weights".len() as u64);
    assert_eq!(reg_v2.status(&v2.id), ModelStatus::Missing);

    let file = tmp.0.join("w.gguf");
    gguf_file(&file, "whisper");
    let bytes = fs::read(&file).unwrap();
    let header = gguf::read_file_header(&file).unwrap();
    let u = gguf::user_manifest(
        &header,
        &gguf::FileOrigin {
            repo: Some("org/repo".into()),
            commit: Some("9dd46e00ef0577e354e658c07b3ac5580e9cd211".into()),
            path: "w.gguf".into(),
            bytes: bytes.len() as u64,
            sha256: Sha256(sha2::Sha256::digest(&bytes).into()),
            card_license: None,
        },
    )
    .unwrap();
    reg_v2.add_user(&u).unwrap();
    assert_eq!(reg_v2.status(&u.id), ModelStatus::Missing);
    assert_eq!(reg_v2.remove(&u.id).unwrap(), 0);
    assert!(reg_v2.user_entries().is_empty());
}

// ADR-111: the live Hugging Face contract the add flow relies on (revision → commit, LFS
// SHA-256 in the listing, a Range read through the CDN redirect). Network: run by hand.
#[cfg(feature = "download")]
#[test]
#[ignore = "network: cargo test -p parliq-store --features download -- --ignored hf_live"]
fn hf_live() {
    use parliq_store::models::{gguf, hf};
    let link =
        hf::parse_link("https://huggingface.co/handy-computer/whisper-tiny.en-gguf").unwrap();
    let c = hf::HfClient::new();
    let listing = c.resolve(&link).unwrap();
    assert!(hf::is_commit(&listing.commit));
    let f = listing
        .files
        .iter()
        .find(|f| f.path == "whisper-tiny.en-Q8_0.gguf")
        .unwrap();
    assert_eq!(f.bytes, 45_904_544);
    let head = c
        .head(&link.repo, &listing.commit, &f.path, 4 << 20)
        .unwrap();
    assert_eq!(head.len(), 4 << 20);
    let h = gguf::parse_header(&head).unwrap();
    assert_eq!(gguf::supported(&h), Ok("whisper"));
}
