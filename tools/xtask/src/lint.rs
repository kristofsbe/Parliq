//! `lint` and `check-portable` (02 · Portability rule, 08 · xtask).

use crate::sh::{cmd, output, run};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// Crates checked for Windows and Linux from M0 (08 · check-portable).
pub const PORTABLE: &[&str] = &[
    "parliq-core",
    "parliq-platform",
    "parliq-clean",
    "parliq-decode",
    "parliq-audio",
    "parliq-engine",
    "parliq-deliver",
    "parliq-ipc",
];

/// Also `cargo check`ed for Windows and Linux, without the portable-graph audit: the
/// M7/M8 daily engine (`parliq-ort`, whose `ort-sys` build script fetches a pinned,
/// hash-checked runtime) and the Labs client the agent and Studio will link.
pub const PORT_CHECKED: &[&str] = &["parliq-ort", "parliq-labs"];

/// First-party crates allowed to name the OS and bind native APIs.
const NATIVE_CRATES: &[&str] = &[
    "parliq-macos",
    "parliq-windows",
    "parliq-linux",
    "parliq-coreml",
    "parliq-ort",
    "parliq-backends",
];

/// Native binding crates banned as *direct* dependencies of non-native crates.
const NATIVE_DEP_PREFIXES: &[&str] = &[
    "objc2",
    "block2",
    "windows",
    "wayland",
    "x11",
    "zbus",
    "cpal",
    "libc",
    "core-foundation",
    "core-graphics",
    "cocoa",
    "accelerate",
    "coreaudio",
    "nix",
];

/// Source patterns banned in non-native crates.
const NATIVE_SOURCE_PATTERNS: &[&str] = &[
    "cfg(target_os",
    "target_os =",
    "objc2",
    "windows_sys",
    "libc::",
    "core_foundation",
    "extern \"C\"",
];

/// Third-party native crates audited and allowed in a portable crate's resolved
/// graph, with the reason. Anything new fails `lint` until reviewed and added.
const PORTABLE_GRAPH_ALLOW: &[(&str, &str)] = &[
    ("libc", "getrandom (ulid IDs) on unix"),
    ("windows-sys", "getrandom (ulid IDs) on Windows"),
    ("windows-targets", "getrandom (ulid IDs) on Windows"),
    ("windows-link", "getrandom (ulid IDs) on Windows"),
    ("windows_x86_64_msvc", "getrandom (ulid IDs) on Windows"),
];

/// HTTP clients (AGENTS.md privacy rule). Only parliq-store's optional `download`
/// feature (04 §6.3) and xtask may depend on one; no portable crate may contain one. The
/// agent's graph may contain [`AGENT_HTTP`] only, and only through parliq-store's
/// `download` (onboarding's in-app model fetch, AC-17.1).
const HTTP_CLIENTS: &[&str] = &[
    "ureq",
    "reqwest",
    "hyper",
    "curl",
    "isahc",
    "attohttpc",
    "surf",
];
const HTTP_ALLOWED: &[&str] = &["parliq-store", "xtask"];
/// The one HTTP client the agent may link (parliq-store `download`, pinned HTTPS).
const AGENT_HTTP: &str = "ureq";

/// Optional inference runtimes the macOS agent must never link (04 §5: on macOS they
/// belong to `parliq-worker` only, behind cargo features).
const AGENT_BANNED_MACOS: &[&str] = &[
    "ort",
    "ort-sys",
    "parliq-ort",
    "parliq-backends",
    "transcribe-cpp",
    "transcribe-rs",
    "whisper-rs",
    "gpui",
];
/// On Windows/Linux the agent's daily engine is ORT; the others stay out.
const AGENT_BANNED_PORTS: &[&str] = &["transcribe-cpp", "transcribe-rs", "whisper-rs", "gpui"];

pub fn lint() -> Result<()> {
    let root = crate::root();
    println!("== boundaries");
    let mut problems = Vec::new();
    check_sources_and_direct_deps(&root, &mut problems)?;
    check_http_deps(&root, &mut problems)?;
    check_portable_graphs(&root, &mut problems)?;
    check_agent_graphs(&root, &mut problems)?;
    check_studio_features(&root, &mut problems)?;
    if !problems.is_empty() {
        for p in &problems {
            eprintln!("  FAIL {p}");
        }
        bail!("{} boundary problem(s)", problems.len());
    }
    println!("== generated assets");
    crate::tokens::check(&root)?;
    crate::piq::check(&root)?;
    println!("== README numbers");
    crate::readme::readme(&["--check".to_owned()])?;
    println!("== fmt");
    run(cmd("cargo", &["fmt", "--all", "--check"]).current_dir(&root))?;
    println!("== clippy");
    run(cmd(
        "cargo",
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
    )
    .current_dir(&root))?;
    // The dev bundles' harness code (`xtask e2e`, Studio's `--harness-script`) sits behind
    // `dev-harness`, which the workspace pass never enables. Both crates build wherever
    // the workspace pass does; their macOS-only harness parts are linted by `xtask mini
    // lint`, as every other macOS-only path is.
    println!("== clippy (dev-harness)");
    run(cmd(
        "cargo",
        &[
            "clippy",
            "-p",
            "parliq",
            "-p",
            "parliq-studio",
            "--features",
            "parliq/dev-harness,parliq-studio/dev-harness",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
    )
    .current_dir(&root))?;
    println!("lint passed");
    Ok(())
}

fn metadata(root: &Path) -> Result<Value> {
    let out = output(
        cmd(
            "cargo",
            &["metadata", "--format-version", "1", "--no-deps", "--locked"],
        )
        .current_dir(root),
    )?;
    serde_json::from_str(&out).context("parsing cargo metadata")
}

fn check_sources_and_direct_deps(root: &Path, problems: &mut Vec<String>) -> Result<()> {
    let meta = metadata(root)?;
    let packages = meta["packages"].as_array().context("metadata.packages")?;
    for pkg in packages {
        let name = pkg["name"].as_str().unwrap_or_default();
        let manifest = Path::new(pkg["manifest_path"].as_str().unwrap_or_default());
        let Some(dir) = manifest.parent() else {
            continue;
        };
        // Executables are composition roots; xtask is tooling.
        let is_lib_crate = dir.parent().is_some_and(|p| p.ends_with("crates"));
        if !is_lib_crate || NATIVE_CRATES.contains(&name) {
            continue;
        }
        for dep in pkg["dependencies"].as_array().into_iter().flatten() {
            if dep["kind"].as_str() == Some("dev") {
                continue;
            }
            let dep_name = dep["name"].as_str().unwrap_or_default();
            if NATIVE_DEP_PREFIXES.iter().any(|p| dep_name.starts_with(p)) {
                problems.push(format!("{name}: direct native dependency `{dep_name}`"));
            }
        }
        scan_dir(&dir.join("src"), name, problems)?;
    }
    Ok(())
}

fn check_http_deps(root: &Path, problems: &mut Vec<String>) -> Result<()> {
    let meta = metadata(root)?;
    for pkg in meta["packages"].as_array().into_iter().flatten() {
        let name = pkg["name"].as_str().unwrap_or_default();
        for dep in pkg["dependencies"].as_array().into_iter().flatten() {
            let dep_name = dep["name"].as_str().unwrap_or_default();
            if dep["kind"].as_str() == Some("dev") || !HTTP_CLIENTS.contains(&dep_name) {
                continue;
            }
            if !HTTP_ALLOWED.contains(&name) {
                problems.push(format!("{name}: HTTP client `{dep_name}` (only parliq-store `download` may fetch models)"));
            } else if name == "parliq-store" && dep["optional"].as_bool() != Some(true) {
                problems.push(format!(
                    "parliq-store: `{dep_name}` must stay behind the optional `download` feature"
                ));
            }
        }
    }
    Ok(())
}

fn scan_dir(dir: &Path, krate: &str, problems: &mut Vec<String>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            scan_dir(&path, krate, problems)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            let text = fs::read_to_string(&path)?;
            for (i, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or_default();
                for pat in NATIVE_SOURCE_PATTERNS {
                    if code.contains(pat) {
                        problems.push(format!("{krate}: `{pat}` at {}:{}", path.display(), i + 1));
                    }
                }
            }
        }
    }
    Ok(())
}

fn tree(root: &Path, package: &str, target: &str) -> Result<Vec<String>> {
    tree_with(root, package, target, &[])
}

fn tree_with(root: &Path, package: &str, target: &str, extra: &[&str]) -> Result<Vec<String>> {
    let mut args = vec![
        "tree",
        "--locked",
        "-p",
        package,
        "--target",
        target,
        "-e",
        "normal,build",
        "--prefix",
        "none",
        "-f",
        "{p}",
    ];
    args.extend_from_slice(extra);
    let out = output(cmd("cargo", &args).current_dir(root))?;
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

fn check_portable_graphs(root: &Path, problems: &mut Vec<String>) -> Result<()> {
    for target in [
        "x86_64-pc-windows-msvc",
        "x86_64-unknown-linux-gnu",
        "aarch64-apple-darwin",
    ] {
        for krate in PORTABLE {
            for dep in tree(root, krate, target)? {
                if HTTP_CLIENTS.contains(&dep.as_str()) {
                    problems.push(format!(
                        "{krate} ({target}): HTTP client `{dep}` in a portable crate"
                    ));
                    continue;
                }
                if dep == *krate || !NATIVE_DEP_PREFIXES.iter().any(|p| dep.starts_with(p)) {
                    continue;
                }
                if !PORTABLE_GRAPH_ALLOW.iter().any(|(a, _)| *a == dep) {
                    problems.push(format!(
                        "{krate} ({target}): native crate `{dep}` in the resolved graph needs review (add to PORTABLE_GRAPH_ALLOW with a reason, or move it behind a platform crate)"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn check_agent_graphs(root: &Path, problems: &mut Vec<String>) -> Result<()> {
    let cases: [(&str, &[&str]); 3] = [
        ("aarch64-apple-darwin", AGENT_BANNED_MACOS),
        ("x86_64-pc-windows-msvc", AGENT_BANNED_PORTS),
        ("x86_64-unknown-linux-gnu", AGENT_BANNED_PORTS),
    ];
    for (target, banned) in cases {
        for dep in tree(root, "parliq", target)? {
            let http = HTTP_CLIENTS.contains(&dep.as_str()) && dep != AGENT_HTTP;
            if banned.contains(&dep.as_str()) || http {
                problems.push(format!("agent ({target}) links `{dep}`"));
            }
        }
    }
    // Canary for the check above: the macOS worker graph must show `ort` with its default
    // `backend-ort` feature (so the query really sees ORT when it is linked) and must not
    // without it (so the runtime stays behind the feature).
    let mac = "aarch64-apple-darwin";
    if !tree(root, "parliq-worker", mac)?.iter().any(|d| d == "ort") {
        problems.push(format!(
            "worker ({mac}): `ort` missing with backend-ort; the agent ORT check would be vacuous"
        ));
    }
    if tree_with(root, "parliq-worker", mac, &["--no-default-features"])?
        .iter()
        .any(|d| d == "ort" || d == "parliq-ort")
    {
        problems.push(format!(
            "worker ({mac}): ORT linked without the backend-ort feature"
        ));
    }
    Ok(())
}

/// `name version` → enabled features, for every crate in `package`'s resolved graph.
fn features(
    root: &Path,
    package: &str,
    target: &str,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let out = output(
        cmd(
            "cargo",
            &[
                "tree",
                "--locked",
                "-p",
                package,
                "--target",
                target,
                "-e",
                "normal,build",
                "--prefix",
                "none",
                "-f",
                "{p}|{f}",
            ],
        )
        .current_dir(root),
    )?;
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for line in out.lines() {
        let Some((pkg, feats)) = line.split_once('|') else {
            continue;
        };
        let key = pkg.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
        // `{f}` is empty for a crate without features; ` (*)` marks a repeat.
        let feats = feats
            .split_whitespace()
            .next()
            .filter(|f| !f.starts_with('('))
            .unwrap_or_default();
        map.entry(key).or_default().extend(
            feats
                .split(',')
                .filter(|f| !f.is_empty())
                .map(str::to_owned),
        );
    }
    Ok(map)
}

/// Studio must not change the agent (AGENTS.md · Agent stays light). Cargo unifies features
/// across packages built in one invocation, so every crate both graphs share must get no
/// feature from Studio that the agent doesn't enable itself.
fn check_studio_features(root: &Path, problems: &mut Vec<String>) -> Result<()> {
    for target in ["aarch64-apple-darwin", "x86_64-unknown-linux-gnu"] {
        let agent = features(root, "parliq", target)?;
        let studio = features(root, "parliq-studio", target)?;
        for (krate, feats) in &studio {
            let Some(theirs) = agent.get(krate) else {
                continue;
            };
            let extra: Vec<&String> = feats.difference(theirs).collect();
            if !extra.is_empty() {
                problems.push(format!(
                    "parliq-studio ({target}) adds features {extra:?} to `{krate}`, which the agent links"
                ));
            }
        }
    }
    Ok(())
}

pub fn check_portable() -> Result<()> {
    let root = crate::root();
    for target in ["x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"] {
        println!("== cargo check --target {target}");
        let mut c = cmd("cargo", &["check", "--locked", "--target", target]);
        for k in PORTABLE.iter().chain(PORT_CHECKED) {
            c.args(["-p", k]);
        }
        run(c.current_dir(&root))?;
    }
    println!(
        "check-portable passed ({} portable + {} port-checked crates × 2 targets)",
        PORTABLE.len(),
        PORT_CHECKED.len()
    );
    Ok(())
}
