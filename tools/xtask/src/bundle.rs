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

fn format_unlock_error(keychain: &Path, status: std::process::ExitStatus) -> String {
    format!(
        "security unlock-keychain for {} exited with {status}",
        keychain.display()
    )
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
        // Run directly instead of `sh::run` so the keychain password is never formatted into an error.
        let status = cmd("security", &["unlock-keychain", "-p", pass.trim(), &kc])
            .status()
            .with_context(|| {
                format!(
                    "spawning security unlock-keychain for {}",
                    keychain.display()
                )
            })?;
        if !status.success() {
            bail!("{}", format_unlock_error(&keychain, status));
        }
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

    // Build agent + Studio together (xtask lint verifies Studio adds no features to any
    // crate the agent links), and build `parliq-worker` separately so worker features
    // (such as ort-sys's `ureq/socks-proxy`) can never unify into the agent (review #14).
    let mut build = cmd("cargo", &["build", "--locked", "--target", TARGET]);
    build.current_dir(&root);
    if o.release {
        build.arg("--release");
    }
    build.args(["-p", "parliq", "-p", "parliq-studio"]);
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

    let mut worker_build = cmd("cargo", &["build", "--locked", "--target", TARGET]);
    worker_build.current_dir(&root);
    if o.release {
        worker_build.arg("--release");
    }
    worker_build
        .args(["-p", "parliq-worker"])
        .env("MACOSX_DEPLOYMENT_TARGET", MIN_MACOS)
        .env("PARLIQ_BUILD_ID", &build_id);
    run(&mut worker_build)?;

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

fn running(exe: &Path) -> bool {
    output_any(&mut cmd("pgrep", &["-f", &exe.to_string_lossy()])).0
}

fn agent_running(dest: &Path) -> bool {
    running(&dest.join("Contents/MacOS/parliq"))
}

/// How long an install waits for a take to finish before it gives up (the new bundle stays
/// staged and the running Parliq keeps going).
const IDLE_WAIT: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuitPlan {
    WaitIdle { busy: bool },
    LegacyAppleEvent,
    Abort,
}

fn classify_quit_reply(reply: &Result<parliq_ipc::IpcResponse>) -> QuitPlan {
    match reply {
        Ok(parliq_ipc::IpcResponse::Quitting { busy }) => QuitPlan::WaitIdle { busy: *busy },
        Ok(parliq_ipc::IpcResponse::Error {
            code: parliq_ipc::ErrorCode::Unsupported | parliq_ipc::ErrorCode::Malformed,
            ..
        }) => QuitPlan::LegacyAppleEvent,
        _ => QuitPlan::Abort,
    }
}

/// Quits the running agent without cutting a take short (08 §Install): IPC `QuitWhenIdle`
/// makes the agent run its menu Quit drain at the first moment no take is held, in flight
/// or being delivered. Only an agent that explicitly rejects `QuitWhenIdle` as
/// `Unsupported`/`Malformed` gets the legacy Apple Event quit; any IPC timeout or I/O
/// error aborts cleanly without killing the running agent.
/// A running Studio (which only reads through the agent) is closed too.
fn quit_running(dest: &Path, profile: Profile) -> Result<()> {
    let studio = layout(dest, profile).studio_exe;
    if running(&studio) {
        let _ = output_any(&mut cmd(
            "pkill",
            &["-TERM", "-f", &studio.to_string_lossy()],
        ));
    }
    if !agent_running(dest) {
        return Ok(());
    }
    let asked = crate::ipc::socket_path(profile).and_then(|p| {
        let mut c = crate::ipc::IpcClient::connect(&p, Duration::from_secs(3))?;
        c.call(parliq_ipc::IpcRequest::QuitWhenIdle)
    });
    match classify_quit_reply(&asked) {
        QuitPlan::WaitIdle { busy } => {
            if busy {
                println!(
                    "{} is in the middle of a take; it quits as soon as the take is done \
                     (^C keeps the running version)",
                    profile.app_name()
                );
            } else {
                println!("asked {} to quit", profile.app_name());
            }
            let t = Instant::now();
            let mut said = Instant::now();
            while agent_running(dest) {
                if t.elapsed() > IDLE_WAIT {
                    bail!(
                        "{} didn't quit within {} min: the new build stays staged and the \
                         running one keeps going; quit it from its menu and run this again",
                        profile.app_name(),
                        IDLE_WAIT.as_secs() / 60
                    );
                }
                if said.elapsed() > Duration::from_secs(30) {
                    println!("still waiting for the take to finish…");
                    said = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            println!("{} quit cleanly", profile.app_name());
        }
        QuitPlan::LegacyAppleEvent => {
            println!("the running agent predates quit-when-idle; asking it to quit");
            let script = format!(
                "tell application id \"{}\" to quit",
                profile.agent_bundle_id()
            );
            let _ = output_any(&mut cmd("osascript", &["-e", &script]));
            let t = Instant::now();
            while agent_running(dest) && t.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(100));
            }
            if agent_running(dest) {
                bail!(
                    "{} didn't quit after Apple Event: the new build stays staged and the \
                     running one keeps going; quit it from its menu and run this again",
                    profile.app_name()
                );
            }
        }
        QuitPlan::Abort => {
            let reason = match asked {
                Ok(resp) => format!("unexpected reply {resp:?}"),
                Err(e) => format!("{e:#}"),
            };
            bail!(
                "could not ask {} to quit cleanly ({reason}): refusing to kill it; the new \
                 build stays staged — retry or quit it from its menu and run this again",
                profile.app_name()
            );
        }
    }
    Ok(())
}

/// The designated requirement macOS checks a TCC grant against, as `codesign` reports it.
pub fn installed_requirement(app: &Path) -> Option<String> {
    let (_, out) = output_any(&mut cmd("codesign", &["-d", "-r-", &app.to_string_lossy()]));
    out.lines()
        .find_map(|l| l.trim_start_matches("# ").strip_prefix("designated => "))
        .map(|r| format!("designated => {r}"))
}

/// Quits the running agent once it's idle, swaps the verified bundle into its stable path
/// (`RENAME_SWAP` on APFS), verifies the installed copy and launches it. The data
/// directory is never touched, and the designated requirement is compared with the one
/// installed before, because that is what keeps the permission grants.
fn install(staged: &Path, profile: Profile) -> Result<()> {
    let dest = installed_path(profile)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let before = dest
        .exists()
        .then(|| installed_requirement(&dest))
        .flatten();
    quit_running(&dest, profile)?;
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
    let after = installed_requirement(&dest);
    match (&before, &after) {
        (Some(b), Some(a)) if normalize_req(b) == normalize_req(a) => {
            println!("designated requirement unchanged: permission grants carry over\n  {a}");
        }
        (Some(b), Some(a)) => println!(
            "warning: the designated requirement changed, so macOS will ask for Microphone, \
             Accessibility and Input Monitoring again\n  was: {b}\n  now: {a}"
        ),
        (None, Some(a)) => println!("first install: {a}"),
        _ => {}
    }
    run(&mut cmd("open", &[&dest.to_string_lossy()]))?;
    println!("installed and launched {}", dest.display());
    Ok(())
}

/// `cargo xtask update [--dev]`: the daily update (08 §Daily install). Refuses a checkout
/// with local changes, fast-forwards it from its upstream, then runs the pulled tree's own
/// `cargo xtask bundle --install`, which waits for Parliq to be idle, swaps the bundle,
/// checks that the designated requirement (and so the permission grants) carried over and
/// relaunches it. Settings, History, vocabulary and models stay in the data directory.
pub fn update(profile: Profile) -> Result<()> {
    require_macos()?;
    let root = crate::root();
    let git = |args: &[&str]| {
        let mut c = cmd("git", args);
        c.current_dir(&root);
        c
    };
    let dirty = output(&mut git(&[
        "status",
        "--porcelain",
        "--untracked-files=normal",
    ]))?;
    ensure!(
        dirty.is_empty(),
        "the checkout at {} has local changes; commit or stash them first:\n{dirty}",
        root.display()
    );
    let before = output(&mut git(&["rev-parse", "--short", "HEAD"]))?;
    run(&mut git(&["pull", "--ff-only"])).context("git pull --ff-only")?;
    let after = output(&mut git(&["rev-parse", "--short", "HEAD"]))?;
    if before == after {
        println!("already at {after}; rebuilding anyway");
    } else {
        println!("updated {before} → {after}");
        let range = format!("{before}..{after}");
        let _ = run(&mut git(&["log", "--oneline", "--no-decorate", &range]));
    }
    // The pulled tree's xtask does the install, so a change to the install steps applies
    // to this update too.
    let mut install = cmd("cargo", &["xtask", "bundle", "--install"]);
    if profile == Profile::Dev {
        install.arg("--dev");
    }
    install.current_dir(&root).env_remove("PARLIQ_GIT_REV");
    run(&mut install)
}

#[cfg(test)]
mod tests {
    use super::*;

    // review 2026-11-28 C3: IPC timeout or I/O error must abort instead of falling back to
    // osascript/pkill; only explicit Unsupported/Malformed selects the legacy Apple Event.
    #[test]
    fn quit_reply_classification_never_treats_timeout_as_legacy_agent() {
        assert_eq!(
            classify_quit_reply(&Ok(parliq_ipc::IpcResponse::Quitting { busy: true })),
            QuitPlan::WaitIdle { busy: true }
        );
        assert_eq!(
            classify_quit_reply(&Ok(parliq_ipc::IpcResponse::Error {
                code: parliq_ipc::ErrorCode::Unsupported,
                current_revision: None,
                message: "unknown".into(),
            })),
            QuitPlan::LegacyAppleEvent
        );
        assert_eq!(
            classify_quit_reply(&Ok(parliq_ipc::IpcResponse::Error {
                code: parliq_ipc::ErrorCode::Malformed,
                current_revision: None,
                message: "unknown variant".into(),
            })),
            QuitPlan::LegacyAppleEvent
        );
        assert_eq!(
            classify_quit_reply(&Err(anyhow::anyhow!("timed out reading reply"))),
            QuitPlan::Abort
        );
        assert_eq!(
            classify_quit_reply(&Ok(parliq_ipc::IpcResponse::Error {
                code: parliq_ipc::ErrorCode::Timeout,
                current_revision: None,
                message: "busy".into(),
            })),
            QuitPlan::Abort
        );
    }

    // review 2026-11-28 C19: unlock-keychain failure messages must never include the password.
    #[test]
    fn unlock_error_redacts_password() {
        let status = std::process::Command::new("false").status().unwrap();
        let msg = format_unlock_error(Path::new("/tmp/test.keychain-db"), status);
        assert!(msg.contains("test.keychain-db"));
        assert!(!msg.contains("-p"));
    }
}
