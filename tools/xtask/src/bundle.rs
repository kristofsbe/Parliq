//! `bundle`, `sign`, `verify` and install (08 · Packaging and identities, Local signing).

use crate::sh::{cmd, output, output_any, run};
use anyhow::{Context, Result, bail, ensure};
use parliq_core::Profile;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const TARGET: &str = "aarch64-apple-darwin";
pub const MIN_MACOS: &str = "26.0";
pub const IDENTITY_NAME: &str = "Parliq Local Signing";
/// Pinned per-Mac identities (SHA-1 of the self-signed certificate). Each Mac has its own.
pub const KNOWN_IDENTITIES: &[(&str, &str)] = &[
    ("5840BF96DF3135AB226A93C6E9400E14B7564CBC", "mini-m4"),
    ("6FAD193A405E057F2EFC608A740E9ED698903991", "mbp-m1"),
];
const SIGNING_KEYCHAIN: &str = "Library/Keychains/parliq-signing.keychain-db";
const KEYCHAIN_PASS: &str = ".config/parliq-signing/keychain-pass";
const MIC_USAGE: &str = "Parliq records your microphone while you dictate.";

pub struct BundleOpts {
    pub profile: Profile,
    pub install: bool,
    pub harness: bool,
    /// Adds the S8 `cpal` comparator to the agent (12 §S8).
    pub s8: bool,
    pub release: bool,
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

pub fn installed_path(profile: Profile) -> Result<PathBuf> {
    Ok(home()?
        .join("Applications")
        .join(format!("{}.app", profile.app_name())))
}

fn require_macos() -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "this command needs the macOS SDK; run it on mini-m4: `cargo xtask mini <command…>`"
    );
    Ok(())
}

/// The signing identity's SHA-1: `PARLIQ_SIGNING_IDENTITY` if set, else the
/// `Parliq Local Signing` identity found in the code-signing search list.
pub fn signing_identity() -> Result<String> {
    if let Ok(id) = std::env::var("PARLIQ_SIGNING_IDENTITY") {
        return Ok(id.to_uppercase());
    }
    let out = output(&mut cmd(
        "security",
        &["find-identity", "-p", "codesigning"],
    ))?;
    out.lines()
        .filter(|l| l.contains(&format!("\"{IDENTITY_NAME}\"")))
        .find_map(|l| l.split_whitespace().nth(1).map(str::to_uppercase))
        .with_context(|| format!("no {IDENTITY_NAME:?} identity; see 08 §Local signing"))
}

/// Unlocks the dedicated signing keychain so SSH sessions can sign.
pub fn unlock_keychain() -> Result<Option<PathBuf>> {
    let home = home()?;
    let keychain = home.join(SIGNING_KEYCHAIN);
    let pass_file = home.join(KEYCHAIN_PASS);
    if !keychain.exists() {
        return Ok(None);
    }
    if pass_file.exists() {
        let pass = fs::read_to_string(&pass_file)?;
        let kc = keychain.to_string_lossy();
        run(&mut cmd(
            "security",
            &["unlock-keychain", "-p", pass.trim(), &kc],
        ))?;
    }
    Ok(Some(keychain))
}

pub fn requirement(identifier: &str, sha1: &str) -> String {
    format!("designated => identifier \"{identifier}\" and certificate leaf = H\"{sha1}\"")
}

struct Layout {
    app: PathBuf,
    agent_exe: PathBuf,
    studio_app: PathBuf,
    studio_exe: PathBuf,
    worker_exe: PathBuf,
}

fn layout(app: &Path, profile: Profile) -> Layout {
    let c = app.join("Contents");
    let studio_app = c
        .join("Helpers")
        .join(format!("{}.app", profile.studio_name()));
    Layout {
        app: app.to_path_buf(),
        agent_exe: c.join("MacOS/parliq"),
        studio_exe: studio_app.join("Contents/MacOS/parliq-studio"),
        studio_app,
        worker_exe: c.join("Helpers/parliq-worker"),
    }
}

pub fn bundle(o: &BundleOpts) -> Result<()> {
    require_macos()?;
    let root = crate::root();
    let profile_dir = if o.release { "release" } else { "debug" };

    // A fresh build id per bundle makes every install binary-changing (S9) and
    // shows in the menu so you can tell which build is running.
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let build_id = format!("{stamp}-{}", crate::sh::git_rev());

    let mut build = cmd("cargo", &["build", "--locked", "--target", TARGET]);
    build.current_dir(&root);
    if o.release {
        build.arg("--release");
    }
    build.args(["-p", "parliq", "-p", "parliq-studio", "-p", "parliq-worker"]);
    let mut features = Vec::new();
    if o.harness {
        ensure!(
            o.profile == Profile::Dev,
            "--harness exists only in dev bundles (08 §E2E)"
        );
        features.push("parliq/dev-harness");
        features.push("parliq-studio/dev-harness");
    }
    if o.s8 {
        ensure!(
            o.profile == Profile::Dev,
            "--s8 exists only in dev bundles (12 §S8)"
        );
        features.push("parliq/s8-cpal");
    }
    if !features.is_empty() {
        build.args(["--features", &features.join(",")]);
    }
    build
        .env("MACOSX_DEPLOYMENT_TARGET", MIN_MACOS)
        .env("PARLIQ_BUILD_ID", &build_id);
    run(&mut build)?;

    let bin = root.join("target").join(TARGET).join(profile_dir);
    let stage_root = root.join("target/bundle").join(o.profile.slug_for_dirs());
    let app = stage_root.join(format!("{}.app", o.profile.app_name()));
    let _ = fs::remove_dir_all(&stage_root);
    let l = layout(&app, o.profile);
    for d in [
        l.agent_exe.parent(),
        l.studio_exe.parent(),
        l.worker_exe.parent(),
        Some(&app.join("Contents/Resources")),
        Some(&l.studio_app.join("Contents/Resources")),
    ]
    .into_iter()
    .flatten()
    {
        fs::create_dir_all(d)?;
    }
    // Fonts and their licences go into each bundle's own Resources/Fonts (08, 13 §5.4).
    for res in [
        app.join("Contents/Resources"),
        l.studio_app.join("Contents/Resources"),
    ] {
        let fonts = res.join("Fonts");
        fs::create_dir_all(&fonts)?;
        for entry in fs::read_dir(root.join("assets/fonts"))? {
            let path = entry?.path();
            let keep = path
                .extension()
                .is_some_and(|e| e == "ttf" || e == "otf" || e == "txt");
            if let (true, Some(name)) = (keep, path.file_name()) {
                fs::copy(&path, fonts.join(name))?;
            }
        }
    }
    fs::copy(bin.join("parliq"), &l.agent_exe)?;
    fs::copy(bin.join("parliq-studio"), &l.studio_exe)?;
    fs::copy(bin.join("parliq-worker"), &l.worker_exe)?;
    let version = env!("CARGO_PKG_VERSION");
    fs::write(
        app.join("Contents/Info.plist"),
        agent_plist(o.profile, version, &build_id),
    )?;
    fs::write(
        l.studio_app.join("Contents/Info.plist"),
        studio_plist(o.profile, version, &build_id),
    )?;
    for p in [
        app.join("Contents/Info.plist"),
        l.studio_app.join("Contents/Info.plist"),
    ] {
        run(&mut cmd("plutil", &["-lint", "-s", &p.to_string_lossy()]))?;
    }
    println!("staged {} (build {build_id})", app.display());

    sign(&app, o.profile)?;
    verify(&app, o.profile)?;
    if o.install {
        install(&app, o.profile)?;
    }
    Ok(())
}

trait Slug {
    fn slug_for_dirs(self) -> &'static str;
}
impl Slug for Profile {
    fn slug_for_dirs(self) -> &'static str {
        match self {
            Profile::Normal => "normal",
            Profile::Dev => "dev",
        }
    }
}

fn plist(entries: &[(&str, PlistVal)]) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n",
    );
    for (k, v) in entries {
        s.push_str(&format!("\t<key>{k}</key>\n"));
        match v {
            PlistVal::Str(x) => s.push_str(&format!("\t<string>{}</string>\n", xml_escape(x))),
            PlistVal::Bool(b) => s.push_str(if *b { "\t<true/>\n" } else { "\t<false/>\n" }),
        }
    }
    s.push_str("</dict>\n</plist>\n");
    s
}

enum PlistVal {
    Str(String),
    Bool(bool),
}
use PlistVal::{Bool, Str};

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn agent_plist(p: Profile, version: &str, build: &str) -> String {
    plist(&[
        ("CFBundleExecutable", Str("parliq".into())),
        ("CFBundleName", Str(p.app_name().into())),
        ("CFBundleDisplayName", Str(p.app_name().into())),
        ("CFBundleIdentifier", Str(p.agent_bundle_id().into())),
        ("CFBundlePackageType", Str("APPL".into())),
        ("CFBundleShortVersionString", Str(version.into())),
        ("CFBundleVersion", Str(version.into())),
        ("ParliqBuildId", Str(build.into())),
        ("LSMinimumSystemVersion", Str(MIN_MACOS.into())),
        ("LSUIElement", Bool(true)),
        ("NSHighResolutionCapable", Bool(true)),
        ("NSMicrophoneUsageDescription", Str(MIC_USAGE.into())),
    ])
}

fn studio_plist(p: Profile, version: &str, build: &str) -> String {
    plist(&[
        ("CFBundleExecutable", Str("parliq-studio".into())),
        ("CFBundleName", Str(p.studio_name().into())),
        ("CFBundleDisplayName", Str(p.studio_name().into())),
        ("CFBundleIdentifier", Str(p.studio_bundle_id().into())),
        ("CFBundlePackageType", Str("APPL".into())),
        ("CFBundleShortVersionString", Str(version.into())),
        ("CFBundleVersion", Str(version.into())),
        ("ParliqBuildId", Str(build.into())),
        ("LSMinimumSystemVersion", Str(MIN_MACOS.into())),
        ("NSHighResolutionCapable", Bool(true)),
    ])
}

/// Signs inside-out: worker → Studio → outer app, each with an explicit
/// designated requirement pinned to the certificate leaf.
pub fn sign(app: &Path, profile: Profile) -> Result<()> {
    require_macos()?;
    let sha1 = signing_identity()?;
    let keychain = unlock_keychain()?;
    let l = layout(app, profile);
    let objects = [
        (&l.worker_exe, profile.worker_identifier()),
        (&l.studio_app, profile.studio_bundle_id()),
        (&l.app, profile.agent_bundle_id()),
    ];
    for (path, ident) in objects {
        let req = format!("={}", requirement(ident, &sha1));
        let mut c = cmd(
            "codesign",
            &["--force", "--sign", &sha1, "--timestamp=none"],
        );
        c.args(["--identifier", ident, "--requirements", &req]);
        if let Some(kc) = &keychain {
            c.arg("--keychain").arg(kc);
        }
        c.arg(path);
        run(&mut c).with_context(|| format!("signing {}", path.display()))?;
    }
    println!("signed with {IDENTITY_NAME} ({sha1})");
    Ok(())
}

fn normalize_req(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn plist_value(plist: &Path, key: &str) -> Result<String> {
    output(&mut cmd(
        "plutil",
        &["-extract", key, "raw", "-o", "-", &plist.to_string_lossy()],
    ))
}

/// Validates plists, architectures, designated requirements and the deep
/// signature. Returns the executable sizes for the report.
pub fn verify(app: &Path, profile: Profile) -> Result<Vec<(String, u64)>> {
    require_macos()?;
    let sha1 = signing_identity()?;
    let l = layout(app, profile);
    ensure!(app.exists(), "{} does not exist", app.display());

    let checks = [
        (
            app.join("Contents/Info.plist"),
            profile.agent_bundle_id(),
            "parliq",
        ),
        (
            l.studio_app.join("Contents/Info.plist"),
            profile.studio_bundle_id(),
            "parliq-studio",
        ),
    ];
    for (plist, id, exe) in &checks {
        run(&mut cmd(
            "plutil",
            &["-lint", "-s", &plist.to_string_lossy()],
        ))?;
        let got = plist_value(plist, "CFBundleIdentifier")?;
        ensure!(
            got == *id,
            "{}: CFBundleIdentifier {got:?}, expected {id:?}",
            plist.display()
        );
        let got = plist_value(plist, "CFBundleExecutable")?;
        ensure!(
            got == *exe,
            "{}: CFBundleExecutable {got:?}, expected {exe:?}",
            plist.display()
        );
        let min = plist_value(plist, "LSMinimumSystemVersion")?;
        ensure!(
            min == MIN_MACOS,
            "{}: LSMinimumSystemVersion {min}",
            plist.display()
        );
    }
    let ui_element = plist_value(&app.join("Contents/Info.plist"), "LSUIElement")?;
    ensure!(ui_element == "true", "agent must set LSUIElement=true");

    let mut sizes = Vec::new();
    for exe in [&l.agent_exe, &l.studio_exe, &l.worker_exe] {
        let archs = output(&mut cmd("lipo", &["-archs", &exe.to_string_lossy()]))?;
        ensure!(
            archs == "arm64",
            "{}: architectures {archs:?}, expected arm64",
            exe.display()
        );
        let name = exe
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        sizes.push((name, fs::metadata(exe)?.len()));
    }

    for (path, ident) in [
        (&l.worker_exe, profile.worker_identifier()),
        (&l.studio_app, profile.studio_bundle_id()),
        (&l.app, profile.agent_bundle_id()),
    ] {
        let (_, out) = output_any(&mut cmd(
            "codesign",
            &["-d", "-r-", &path.to_string_lossy()],
        ));
        let got = out
            .lines()
            .find_map(|l| l.trim_start_matches("# ").strip_prefix("designated => "))
            .map(|r| format!("designated => {r}"))
            .with_context(|| format!("{}: no designated requirement in {out:?}", path.display()))?;
        let want = requirement(ident, &sha1);
        ensure!(
            normalize_req(&got) == normalize_req(&want),
            "{}: designated requirement\n  got:  {got}\n  want: {want}",
            path.display()
        );
    }
    run(&mut cmd(
        "codesign",
        &[
            "--verify",
            "--deep",
            "--strict",
            "--verbose=2",
            &app.to_string_lossy(),
        ],
    ))?;

    // The macOS agent links no optional inference runtime (AGENTS.md · Agent stays light).
    let libs = output(&mut cmd("otool", &["-L", &l.agent_exe.to_string_lossy()]))?;
    for banned in ["onnxruntime", "whisper", "transcribe", "libggml"] {
        ensure!(!libs.contains(banned), "agent links {banned}:\n{libs}");
    }

    println!("verified {} ({})", app.display(), profile.agent_bundle_id());
    for (name, size) in &sizes {
        println!("  {name:<14} {:>8.2} MiB", *size as f64 / (1024.0 * 1024.0));
    }
    Ok(sizes)
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn renamex_np(from: *const std::ffi::c_char, to: *const std::ffi::c_char, flags: u32) -> i32;
}
#[cfg(target_os = "macos")]
const RENAME_SWAP: u32 = 0x2;

#[cfg(not(target_os = "macos"))]
fn swap(_: &Path, _: &Path) -> Result<()> {
    bail!("bundle swap is macOS-only")
}

#[cfg(target_os = "macos")]
fn swap(a: &Path, b: &Path) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let ca = std::ffi::CString::new(a.as_os_str().as_bytes())?;
    let cb = std::ffi::CString::new(b.as_os_str().as_bytes())?;
    // SAFETY: both pointers are valid NUL-terminated paths for the duration of the call.
    let rc = unsafe { renamex_np(ca.as_ptr(), cb.as_ptr(), RENAME_SWAP) };
    if rc != 0 {
        bail!(
            "renamex_np(RENAME_SWAP) failed: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

fn agent_running(dest: &Path) -> bool {
    let exe = dest.join("Contents/MacOS/parliq");
    output_any(&mut cmd("pgrep", &["-f", &exe.to_string_lossy()])).0
}

/// Quits the running agent, swaps the verified bundle into its stable path
/// (`RENAME_SWAP` on APFS), verifies the installed copy and launches it.
fn install(staged: &Path, profile: Profile) -> Result<()> {
    let dest = installed_path(profile)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if agent_running(&dest) {
        let script = format!(
            "tell application id \"{}\" to quit",
            profile.agent_bundle_id()
        );
        let _ = output_any(&mut cmd("osascript", &["-e", &script]));
        let t = Instant::now();
        while agent_running(&dest) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if agent_running(&dest) {
            let exe = dest.join("Contents/MacOS/parliq");
            let _ = output_any(&mut cmd("pkill", &["-f", &exe.to_string_lossy()]));
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    if dest.exists() {
        swap(staged, &dest)?;
        if let Err(e) = verify(&dest, profile) {
            swap(staged, &dest)?; // put the previous valid bundle back
            return Err(e.context("installed copy failed verification; previous bundle restored"));
        }
        fs::remove_dir_all(staged)?; // now holds the previous bundle
    } else {
        fs::rename(staged, &dest)?;
        verify(&dest, profile)?;
    }
    run(&mut cmd("open", &[&dest.to_string_lossy()]))?;
    println!("installed and launched {}", dest.display());
    Ok(())
}
