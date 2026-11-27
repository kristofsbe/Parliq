//! `cargo xtask`: build, bundle, sign, verify, lint and portability checks (08 · Local signing and `xtask`).
//!
//! Commands that need the macOS SDK run on mini-m4 (or the MBP). From desk-1,
//! `cargo xtask mini <command…>` syncs the tree and runs the command there.

mod assets;
mod bench;
mod bundle;
mod deliver;
mod doctor;
mod e2e;
mod ipc;
mod lint;
mod model;
mod perf;
mod physical;
mod piq;
mod readme;
mod s10;
mod s8;
mod s9;
mod sh;
mod studio;
mod tokens;

use anyhow::{Result, bail};
use parliq_core::Profile;
use std::path::PathBuf;

const USAGE: &str = "\
usage: cargo xtask <command>

  doctor                         toolchain, SDK, signing identity, installed bundles
  bundle [--dev] [--install] [--harness] [--s8] [--debug]
                                 build + stage + sign + verify Parliq.app (macOS)
  update [--dev]                 daily update: refuse local changes, git pull --ff-only, bundle
                                 --install (quits Parliq once no take runs, keeps data and grants)
  sign <bundle> [--dev]          sign a staged bundle inside-out
  verify <bundle> [--dev]        plists, archs, designated requirements, deep verify
  lint                           fmt, clippy, dependency-boundary checks
  check-portable                 cargo check of portable crates for Windows and Linux
  assets [--check] [--check-glyphs] [--report]
                                 Piq atlases (assets/piq/*.piq → piq_hud.png, piq_studio.png, piq.json,
                                 parliq_core::design::piq); --check: generated files are current;
                                 --check-glyphs: every HUD string and 13 §5.6 glyph is in Departure
                                 Mono or Parliq Glyphs; --report: asset sizes against 13 §8
  tokens [--check]               design tokens → assets/tokens.css (13 §5.2, from parliq_core::design);
                                 --check: the CSS and 13 §5.2's block match the Rust tokens
  s9 [--request] [--physical-wait <s>] [--normal]
                                 S9 TCC probes from the installed dev agent (macOS)
  deliver [--bundle] [--normal]  delivery probe (paste, 100 cycles, secure field, TextEdit)
                                 from the installed dev agent (macOS)
  s10 [--bundle] [--only <target>]
                                 S10 paste route × app fixtures from the installed dev agent (macOS)
  sui2 [--rune-hud]              S-UI2 machine measurements from the installed dev agent (macOS)
  s8 [--bundle] [--label <host>] [--trials N] [--warm-secs S] [--baseline-secs S]
     [--device <uid>]… [--bluetooth] [--backends auhal,auhal-prepared,cpal] [--phases cold,warm,signal]
     [--tone] [--out <file>]
                                 S8 capture measurements from the installed dev agent (macOS)
  e2e <scenario> [--rune-hud] [--model <id>]
                                 mini-m4: dev bundle + harness edges + BlackHole fixture, MP4 + verdict
                                 (run without a scenario for the list); --rune-hud draws the HUD with the Rune overlay
  perf [m1|ready-cue|end-to-end-target|residency|long-take] [--gpu-load] [--physical] [--takes N] [--trials N] [--idle-secs S] [--no-bundle] [--no-clock-boost] [--model <id>] [--record]
                                 perf harness (10 §3): harness takes, signposts, target app, rusage;
                                 results/perf/<run>/report.json (+ bench/perf/<host>/ with --record)
  bench <spec> | --corpus <id> --models <ids> | cleanup-ab …
                                 Labs bench through parliq-worker (offline replay) over a spec
                                 (bench/specs/<spec>.json) or a History corpus; 09 scorecard in
                                 results/bench/<run>/scorecard.{json,md,csv} (`bench --help`)
  model <status|fetch|verify|import> [<id>|<dir>] [--dev] [--adapter <id>] [--root <dir>]
                                 model registry (04 §6): pinned HTTPS fetch, verify, import
  perf suite [--gate] [--record] [--no-bundle] | --rejudge <summary.json>
                                 perf CI (10 §4): every scenario with a 10 budget in a fixed order, one
                                 summary (results/perf/<run>-suite/summary.{json,md}; bench/perf/<host>/ with --record)
  perf compare-hex [--takes N] [--blocks N] [--idle-secs S] [--record] [--setup] [--check-hex]
                                 same-Mac comparison with Hex at its pinned rev (10 §5): release → text,
                                 idle and active footprint, alternating blocks
  perf ort-stream [--arms cpu-int8,cuda-fp32|all] [--passes N] [--idle-secs S] [--no-bundle] [--record]
                                 desk-1 (Linux): the M7/M8 ORT pipeline headless on fixtures, CPU EP vs
                                 CUDA EP in fresh alternating processes; PARLIQ_CUDA_LIBS adds CUDA 13 / cuDNN 9 dirs
  readme [--check]               rewrite README.md's perf block from the committed perf summaries
  perf physical [--file <path>] [--normal] [--record]
                                 10 §1.2 p50/p95 from the agent's physical-take log (default: the dev
                                 profile's timings.jsonl); budget_eligible only for physical M1 Pro takes
  ipc <status|get [key]|set <key> <value>|watch [topics]> [--normal] [--socket <path>]
                                 dev client for the running agent's IPC socket (02b; macOS)
  mini <command…>                rsync this tree to mini-m4 and run `cargo xtask <command…>` there
  mini-sh <shell command…>       rsync this tree to mini-m4 and run a shell command in the repo
";

fn main() {
    if let Err(e) = run() {
        eprintln!("xtask: error: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        eprint!("{USAGE}");
        return Ok(());
    };
    let rest = &args[1..];
    let flag = |f: &str| rest.iter().any(|a| a == f);
    let profile = if flag("--dev") {
        Profile::Dev
    } else {
        Profile::Normal
    };
    let positional = || {
        rest.iter()
            .find(|a| !a.starts_with("--"))
            .map(PathBuf::from)
    };
    // `e2e`/`perf --model <id>`: every agent launch asks for that catalogue model.
    if ["e2e", "perf"].contains(&cmd.as_str())
        && let Some(id) = rest
            .iter()
            .position(|a| a == "--model")
            .and_then(|i| rest.get(i + 1))
    {
        e2e::use_agent_model(id);
    }
    match cmd.as_str() {
        "doctor" => doctor::run(),
        "bundle" => bundle::bundle(&bundle::BundleOpts {
            profile,
            install: flag("--install"),
            harness: flag("--harness"),
            s8: flag("--s8"),
            release: !flag("--debug"),
        }),
        "update" => bundle::update(profile),
        "sign" => match positional() {
            Some(p) => bundle::sign(&p, profile),
            None => bail!("sign: missing <bundle>"),
        },
        "verify" => match positional() {
            Some(p) => bundle::verify(&p, profile).map(|_| ()),
            None => bail!("verify: missing <bundle>"),
        },
        "lint" => lint::lint(),
        "check-portable" => lint::check_portable(),
        "assets" => assets::assets(rest),
        "tokens" => tokens::tokens(rest),
        "s9" => s9::s9(
            flag("--request"),
            rest.iter()
                .position(|a| a == "--physical-wait")
                .and_then(|i| rest.get(i + 1))
                .and_then(|s| s.parse().ok()),
            if flag("--normal") {
                Profile::Normal
            } else {
                Profile::Dev
            },
        ),
        "deliver" => deliver::deliver(
            if flag("--normal") {
                Profile::Normal
            } else {
                Profile::Dev
            },
            flag("--bundle"),
        ),
        "s10" => s10::s10(
            flag("--bundle"),
            rest.iter()
                .position(|a| a == "--only")
                .and_then(|i| rest.get(i + 1))
                .map(String::as_str),
        ),
        "sui2" => s9::sui2(
            if flag("--normal") {
                Profile::Normal
            } else {
                Profile::Dev
            },
            flag("--rune-hud"),
        ),
        "s8" => s8::s8(rest),
        "e2e" => match positional() {
            Some(sc) => e2e::e2e(&sc.to_string_lossy(), Profile::Dev, flag("--rune-hud")),
            None => bail!("e2e: missing <scenario> ({})", e2e::SCENARIOS),
        },
        "perf" if positional().is_some_and(|p| p.as_os_str() == "physical") => physical::physical(
            rest.iter()
                .position(|a| a == "--file")
                .and_then(|i| rest.get(i + 1))
                .map(std::path::Path::new),
            if flag("--normal") {
                Profile::Normal
            } else {
                Profile::Dev
            },
            flag("--record"),
        ),
        "perf" => perf::perf(&perf::PerfOpts::parse(rest)?),
        "model" => model::model(rest),
        "readme" => readme::readme(rest),
        "bench" => bench::bench(rest),
        "ipc" => ipc::ipc(rest),
        "mini" => sh::mini(rest),
        "mini-sh" => sh::mini_sh(rest),
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
            Ok(())
        }
        other => bail!("unknown command {other:?}\n{USAGE}"),
    }
}

/// Repository root (the parent of `tools/xtask`).
pub fn root() -> PathBuf {
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    here.ancestors().nth(2).map(PathBuf::from).unwrap_or(here)
}
