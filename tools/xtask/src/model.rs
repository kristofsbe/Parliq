//! `cargo xtask model …`: the developer entry point to the model registry (04 §6, 08).
//! The agent itself migrates the S1 fetch at startup; these commands fetch, verify and
//! import by hand.

use anyhow::{Context, Result, bail};
use parliq_core::{ModelId, Profile};
use parliq_store::models::{self, ModelStatus, Registry, Step};
use std::path::PathBuf;

pub const USAGE: &str = "\
usage: cargo xtask model <status|fetch|verify|import> [--dev] [--root <app-support-dir>]
  status [<id>]                      what is installed, partial or missing (no hashing)
  fetch [<id>]                       download from the pinned HTTPS URLs (resumable), reusing
                                     verified files from $PARLIQ_MODELS/nemotron-en and
                                     ~/parliq-models/nemotron-en first; nothing is fetched twice
  verify [<id>]                      re-hash every artifact and rewrite the receipt
  import <dir> [--adapter <id>]      install a model directory: with a manifest.json, verified
                                     against it (catalog ids must match this build's pins);
                                     without one, matched to a catalog model by its files
<id> defaults to the default engine's model; --dev selects the Parliq Dev profile.
";

fn value<'a>(rest: &'a [String], flag: &str) -> Option<&'a str> {
    rest.iter()
        .position(|a| a == flag)
        .and_then(|i| rest.get(i + 1))
        .map(String::as_str)
}

/// The per-user application-support root: what the agent's `Paths` resolve on macOS,
/// and the XDG data dir elsewhere (M8 decides the Linux agent's).
fn app_support_root(rest: &[String]) -> Result<PathBuf> {
    if let Some(r) = value(rest, "--root") {
        return Ok(PathBuf::from(r));
    }
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else if let Some(x) = std::env::var_os("XDG_DATA_HOME") {
        PathBuf::from(x)
    } else {
        home.join(".local/share")
    })
}

pub fn model(rest: &[String]) -> Result<()> {
    let Some(sub) = rest.first() else {
        eprint!("{USAGE}");
        return Ok(());
    };
    let rest = &rest[1..];
    let profile = if rest.iter().any(|a| a == "--dev") {
        Profile::Dev
    } else {
        Profile::Normal
    };
    // Positionals: skip flags and the values of flags that take one.
    let mut positional = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--root" | "--adapter" => i += 2,
            a if a.starts_with("--") => i += 1,
            a => {
                positional.push(a);
                i += 1;
            }
        }
    }
    let data_dir = parliq_store::data_dir(profile, &app_support_root(rest)?);
    let reg = Registry::new(&data_dir);
    let id = || -> Result<ModelId> {
        Ok(ModelId::new(
            positional.first().copied().unwrap_or(models::DEFAULT_MODEL),
        )?)
    };
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let seeds = models::legacy_s1_dirs(std::env::var_os("PARLIQ_MODELS"), &home);
    println!("registry: {}", reg.root().display());
    let mut report = |a: &models::Artifact, s: Step<'_>| match s {
        Step::Kept => println!("  kept     {}", a.path),
        Step::Supplied(from) => println!("  verified {} ({from})", a.path),
    };
    match sub.as_str() {
        "status" => {
            let ids: Vec<ModelId> = match positional.first() {
                Some(_) => vec![id()?],
                None => models::catalog::all().map(|m| m.id).collect(),
            };
            for id in ids {
                let s = match reg.status(&id) {
                    ModelStatus::Ready {
                        receipt_current: true,
                    } => "ready".to_string(),
                    ModelStatus::Ready {
                        receipt_current: false,
                    } => "ready (receipt stale: next open re-hashes)".to_string(),
                    ModelStatus::Outdated => "outdated (other pins; run fetch)".to_string(),
                    ModelStatus::Partial {
                        present_bytes,
                        total_bytes,
                    } => format!(
                        "partial: {} of {} MB staged (run fetch to resume)",
                        present_bytes >> 20,
                        total_bytes >> 20
                    ),
                    ModelStatus::Missing => "missing".to_string(),
                };
                println!("{id}: {s}");
            }
            Ok(())
        }
        "fetch" => {
            let id = id()?;
            let on_bytes = Box::new(|path: &str, have: u64, total: u64| {
                println!("  download {path}: {} / {} MB", have >> 20, total >> 20);
            });
            let m = reg
                .fetch(&id, &seeds, on_bytes, None, &mut report)
                .with_context(|| {
                    format!("fetch {id} (staged files are kept; run again to resume)")
                })?;
            done(&m)
        }
        "verify" => done(&reg.verify(&id()?)?),
        "import" => {
            let Some(dir) = positional.first() else {
                bail!("import: missing <dir>\n{USAGE}");
            };
            if rest.iter().any(|a| a == "--in-place") {
                bail!(
                    "import --in-place is not implemented yet; imports are copied (cloned on APFS)"
                );
            }
            done(&reg.import(std::path::Path::new(dir), value(rest, "--adapter"))?)
        }
        other => bail!("model: unknown subcommand {other:?}\n{USAGE}"),
    }
}

fn done(m: &models::InstalledModel) -> Result<()> {
    println!(
        "ok: {} ({}) in {}\n    root_sha256 {}, {} files, {} MB, lead_in_ms {}",
        m.id,
        m.manifest.adapter_id,
        m.dir.display(),
        m.manifest.root_sha256,
        m.manifest.artifacts.len(),
        m.manifest.total_bytes() >> 20,
        m.manifest.audio.lead_in_ms
    );
    Ok(())
}
