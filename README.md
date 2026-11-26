# Parliq

Local voice dictation in Rust. Hold a key, wait for the bubble to say **listening**, speak, let go: your exact words are pasted into the focused app. Local models only, no cloud and no telemetry, and never reworded. Cleanup edits are typed patches checked by meaning guards; anything it can't prove safe is kept as said.

macOS (Apple silicon) first; Windows and Linux ports are planned (M7/M8). A personal side and portfolio project: MIT licence, public source, no releases.

**Status:** milestone M0 (workspace skeleton and blocking spikes). Not usable for dictation yet.

## Docs

The build plan is in [`docs/plan/`](docs/plan/README.md): the spec is in [`docs/plan/docs/`](docs/plan/docs/00-overview.md), and the build order is in [`14-milestones.md`](docs/plan/docs/14-milestones.md). The working agreement for coding agents is [`AGENTS.md`](AGENTS.md).

## Building

```sh
cargo xtask doctor                      # toolchain, SDK, signing identity
cargo xtask bundle --dev --install      # build, sign and install ~/Applications/Parliq Dev.app (macOS)
cargo xtask lint                        # fmt, clippy, dependency-boundary checks
cargo xtask check-portable              # portable crates for Windows and Linux targets
cargo xtask mini <command…>             # run any of the above on the macOS build host from Linux
```

Signing uses a local self-signed identity (see `docs/plan/docs/08-platform-build.md`). Performance claims in this repo only ever come from `cargo xtask perf` output.

## Licence

MIT. Fonts: Space Grotesk and Departure Mono, SIL OFL 1.1 (`assets/fonts/`).
