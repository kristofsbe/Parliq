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
/// The repo copy on mini-m4, relative to its home. Parallel worktrees set
/// `PARLIQ_MINI_DIR` (e.g. `Code/t/parliq-store`) so their syncs never overwrite
/// each other; the main checkout uses `Code/p/Parliq`.
pub fn mini_dir() -> String {
    std::env::var("PARLIQ_MINI_DIR").unwrap_or_else(|_| "Code/p/Parliq".into())
}

/// Commands that install the shared `Parliq Dev.app` or drive TCC, the mic or the
/// screen. Only one may run on mini-m4 at a time, whatever checkout it comes from.
const EXCLUSIVE: &[&str] = &[
    "bundle", "update", "s8", "s9", "sui2", "deliver", "s10", "e2e", "perf",
];

/// Wraps a remote command in a mkdir mutex at `~/Code/t/locks/mini-app`; a lock
/// older than 30 min is treated as stale.
fn with_mini_lock(cmd: &str) -> String {
    format!(
        "mkdir -p ~/Code/t/locks; L=~/Code/t/locks/mini-app; \
         until mkdir \"$L\" 2>/dev/null; do \
           if [ $(( $(date +%s) - $(stat -f %m \"$L\" 2>/dev/null || date +%s) )) -gt 1800 ]; then rm -rf \"$L\"; fi; \
           echo \"waiting for mini-app lock ($(cat \"$L/owner\" 2>/dev/null))\"; sleep 10; done; \
         echo \"$(pwd)\" > \"$L/owner\"; trap 'rm -rf \"$L\"' EXIT; {cmd}"
    )
}

/// Keeps the mini-wide app lock fresh during a long run (`perf suite`): the lock counts as
/// stale after 30 min, so a run that outlasts that would lose it to the next waiter.
pub fn refresh_mini_lock() {
    if let Some(home) = std::env::var_os("HOME") {
        let lock = std::path::Path::new(&home).join("Code/t/locks/mini-app");
        if lock.is_dir() {
            let _ = cmd("touch", &[&lock.to_string_lossy()]).status();
        }
    }
}

/// Syncs the working tree to mini-m4 and runs one shell command line in the repo there.
pub fn mini_sh(args: &[String]) -> Result<()> {
    if args.is_empty() {
        bail!(
            "mini-sh: missing command, e.g. `cargo xtask mini-sh \"cargo test -p parliq-coreml\"`"
        );
    }
    sync_to_mini()?;
    let remote = format!("cd ~/{} && {}", mini_dir(), args.join(" "));
    run(&mut cmd("ssh", &[MINI_HOST, &remote]))
}

/// Syncs the working tree to mini-m4 and runs `cargo xtask <args>` there.
pub fn mini(args: &[String]) -> Result<()> {
    if args.is_empty() {
        bail!("mini: missing command, e.g. `cargo xtask mini bundle --dev --install`");
    }
    sync_to_mini()?;
    let quoted: Vec<String> = args.iter().map(|a| shell_quote(a)).collect();
    let inner = format!(
        "PARLIQ_GIT_REV={} cargo xtask {}",
        shell_quote(&git_rev()),
        quoted.join(" ")
    );
    let inner = if EXCLUSIVE.contains(&args[0].as_str()) {
        with_mini_lock(&inner)
    } else {
        inner
    };
    let remote = format!("cd ~/{} && mkdir -p results && {inner}", mini_dir());
    let result = run(&mut cmd("ssh", &[MINI_HOST, &remote]));
    // Bring proof back (results/ is never synced the other way or committed).
    let local = crate::root().join("results");
    std::fs::create_dir_all(&local)?;
    let _ = run(&mut cmd(
        "rsync",
        &[
            "-az",
            &format!("{MINI_HOST}:{}/results/", mini_dir()),
            &format!("{}/", local.display()),
        ],
    ));
    // `perf --record` and `bench --record` write committed numbers under
    // bench/perf/<host>/ and bench/labs/<host>/ on the remote.
    let recorded = match args[0].as_str() {
        "perf" => Some("perf"),
        "bench" => Some("labs"),
        _ => None,
    };
    if let Some(sub) = recorded.filter(|_| args.iter().any(|a| a == "--record")) {
        let bench = crate::root().join("bench").join(sub);
        std::fs::create_dir_all(&bench)?;
        let _ = run(&mut cmd(
            "rsync",
            &[
                "-az",
                &format!("{MINI_HOST}:{}/bench/{sub}/", mini_dir()),
                &format!("{}/", bench.display()),
            ],
        ));
    }
    result
}

pub fn sync_to_mini() -> Result<()> {
    run(&mut cmd(
        "ssh",
        &[MINI_HOST, &format!("mkdir -p ~/{}", mini_dir())],
    ))?;
    let root = crate::root();
    let src = format!("{}/", root.display());
    let dst = format!("{MINI_HOST}:{}/", mini_dir());
    // No `-t`: a file rsync rewrites gets the mini's current time, so cargo always
    // sees a changed source as newer than the last mini build. With `-a`, an edit
    // older than that build kept its old mtime and cargo silently reused stale code.
    // `-c` compares contents instead, so unchanged files aren't rewritten (the tree
    // without target/ is ~11 MB, so the checksum pass is cheap).
    run(&mut cmd(
        "rsync",
        &[
            "-rlpzc",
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
