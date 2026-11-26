//! Small process helpers and the mini-m4 relay.

use anyhow::{Context, Result, bail};
use std::process::{Command, Stdio};

/// Runs a command, inheriting stdio; fails on non-zero exit.
pub fn run(cmd: &mut Command) -> Result<()> {
    let shown = format!("{cmd:?}");
    let status = cmd.status().with_context(|| format!("spawning {shown}"))?;
    if !status.success() {
        bail!("{shown} exited with {status}");
    }
    Ok(())
}

/// Runs a command and returns trimmed stdout; fails on non-zero exit.
pub fn output(cmd: &mut Command) -> Result<String> {
    let shown = format!("{cmd:?}");
    let out = cmd
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("spawning {shown}"))?;
    if !out.status.success() {
        bail!(
            "{shown} exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Like [`output`] but returns stdout+stderr and never fails on exit status.
pub fn output_any(cmd: &mut Command) -> (bool, String) {
    match cmd.output() {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            (o.status.success(), s.trim().to_string())
        }
        Err(e) => (false, e.to_string()),
    }
}

pub fn cmd(program: &str, args: &[&str]) -> Command {
    let mut c = Command::new(program);
    c.args(args);
    c
}

pub const MINI_HOST: &str = "mini-m4";
pub const MINI_DIR: &str = "Code/p/Parliq";

/// Syncs the working tree to mini-m4 and runs one shell command line in the repo there.
pub fn mini_sh(args: &[String]) -> Result<()> {
    if args.is_empty() {
        bail!(
            "mini-sh: missing command, e.g. `cargo xtask mini-sh \"cargo test -p parliq-coreml\"`"
        );
    }
    sync_to_mini()?;
    let remote = format!("cd ~/{MINI_DIR} && {}", args.join(" "));
    run(&mut cmd("ssh", &[MINI_HOST, &remote]))
}

/// Syncs the working tree to mini-m4 and runs `cargo xtask <args>` there.
pub fn mini(args: &[String]) -> Result<()> {
    if args.is_empty() {
        bail!("mini: missing command, e.g. `cargo xtask mini bundle --dev --install`");
    }
    sync_to_mini()?;
    let quoted: Vec<String> = args.iter().map(|a| shell_quote(a)).collect();
    let remote = format!(
        "cd ~/{MINI_DIR} && mkdir -p results && PARLIQ_GIT_REV={} cargo xtask {}",
        shell_quote(&git_rev()),
        quoted.join(" ")
    );
    let result = run(&mut cmd("ssh", &[MINI_HOST, &remote]));
    // Bring proof back (results/ is never synced the other way or committed).
    let local = crate::root().join("results");
    std::fs::create_dir_all(&local)?;
    let _ = run(&mut cmd(
        "rsync",
        &[
            "-az",
            &format!("{MINI_HOST}:{MINI_DIR}/results/"),
            &format!("{}/", local.display()),
        ],
    ));
    result
}

pub fn sync_to_mini() -> Result<()> {
    let root = crate::root();
    let src = format!("{}/", root.display());
    let dst = format!("{MINI_HOST}:{MINI_DIR}/");
    run(&mut cmd(
        "rsync",
        &[
            "-az",
            "--delete",
            "--exclude",
            "/target",
            "--exclude",
            "/results",
            "--exclude",
            ".git",
            "--exclude",
            "/fixtures/personal",
            &src,
            &dst,
        ],
    ))
}

pub fn shell_quote(s: &str) -> String {
    if s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_./=:,@".contains(&b))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Short commit id plus `-dirty` for uncommitted changes. On mini-m4 (no `.git`)
/// the relay passes the desk-1 value in `PARLIQ_GIT_REV`.
pub fn git_rev() -> String {
    if let Ok(rev) = std::env::var("PARLIQ_GIT_REV") {
        return rev;
    }
    let (ok, rev) = output_any(&mut cmd("git", &["rev-parse", "--short", "HEAD"]));
    if !ok {
        return "nogit".into();
    }
    let (_, status) = output_any(&mut cmd("git", &["status", "--porcelain"]));
    if status.is_empty() {
        rev
    } else {
        format!("{rev}-dirty")
    }
}
