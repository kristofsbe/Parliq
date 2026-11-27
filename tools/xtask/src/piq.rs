//! Piq's sprite atlases (13 §6.2–6.3), built by `cargo xtask assets`.
//!
//! Sources are plain-text grids in `assets/piq/<state>.piq`: a header `# state fps loop`,
//! then one 12-line block per frame, blocks separated by a blank line. Palette indices:
//! `.` transparent, `#` ink, `o` paper, `e` ember, `a` ash. Outputs, all committed:
//! - `assets/piq/piq_hud.png`: the HUD states, coloured with the HUD palette;
//! - `assets/piq/piq_studio.png`: every state, coloured with the light palette;
//! - `assets/piq/piq.json`: frame rects and fps per atlas;
//! - `crates/parliq-core/src/piq_atlas.rs`: the same tables as Rust, with the PNG bytes.
//!
//! RGBA, 1 art px = 1 texel, one row per state, frames left to right. Renderers scale by
//! an integer with nearest sampling and step frames by source rect.

use anyhow::{Context, Result, bail, ensure};
use parliq_core::design::sprite::CELL;
use parliq_core::design::{Appearance, Rgb, palette, roles};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::Path;

pub const SRC_DIR: &str = "assets/piq";
pub const RUST_OUT: &str = "crates/parliq-core/src/piq_atlas.rs";

/// The HUD atlas (13 §6.3: `arming` frames were dropped with ADR-038's empty arming bubble).
pub const HUD_STATES: &[&str] = &["listening", "thinking", "done", "held", "error"];
/// Studio-only states, before the HUD states in the Studio atlas.
pub const STUDIO_ONLY: &[&str] = &["idle", "blink", "sleep", "egg", "fly"];
/// 13 §8: each atlas ≤ 8 KB.
pub const ATLAS_BUDGET: usize = 8 * 1024;
/// 13 §5.8: ≤ 8 frames per state.
const MAX_FRAMES: usize = 8;

#[derive(Clone, Debug)]
pub struct Sprite {
    pub name: String,
    pub fps: u32,
    pub mode: &'static str,
    /// Frames of 12 rows of 12 palette indices.
    pub frames: Vec<Vec<Vec<u8>>>,
}

const MODES: &[&str] = &["still", "loop", "once", "hold", "bucket", "progress"];

pub fn parse(name: &str, text: &str) -> Result<Sprite> {
    let mut lines = text.lines();
    let header = lines.next().context("empty file")?;
    let h: Vec<&str> = header
        .strip_prefix('#')
        .context("first line must be `# state fps loop`")?
        .split_whitespace()
        .collect();
    let [state, fps, mode] = h.as_slice() else {
        bail!("header {header:?} is not `# state fps loop`");
    };
    ensure!(*state == name, "header names {state:?}, file is {name}.piq");
    let fps = if *fps == "-" {
        0
    } else {
        fps.parse().with_context(|| format!("fps {fps:?}"))?
    };
    let mode = MODES
        .iter()
        .copied()
        .find(|m| m == mode)
        .with_context(|| format!("loop {mode:?} is not one of {MODES:?}"))?;
    let body: Vec<&str> = lines.collect();
    let mut frames = Vec::new();
    for (i, block) in body.split(|l| l.trim().is_empty()).enumerate() {
        if block.is_empty() {
            continue;
        }
        ensure!(
            block.len() == CELL as usize,
            "frame {i}: {} rows, want {CELL}",
            block.len()
        );
        let mut rows = Vec::new();
        for (y, row) in block.iter().enumerate() {
            let cells: Vec<u8> = row.bytes().collect();
            ensure!(
                cells.len() == CELL as usize,
                "frame {i} row {y}: {} cells, want {CELL}",
                cells.len()
            );
            if let Some(c) = cells.iter().find(|c| !b".#oea".contains(c)) {
                bail!("frame {i} row {y}: {:?} is not a palette index", *c as char);
            }
            rows.push(cells);
        }
        frames.push(rows);
    }
    ensure!(
        (1..=MAX_FRAMES).contains(&frames.len()),
        "{} frames (1..={MAX_FRAMES})",
        frames.len()
    );
    ensure!(
        (fps > 0) == matches!(mode, "loop" | "once" | "hold"),
        "fps {fps} doesn't suit loop {mode:?}"
    );
    Ok(Sprite {
        name: name.to_owned(),
        fps,
        mode,
        frames,
    })
}

pub fn load(root: &Path) -> Result<Vec<Sprite>> {
    STUDIO_ONLY
        .iter()
        .chain(HUD_STATES)
        .map(|name| {
            let path = root.join(SRC_DIR).join(format!("{name}.piq"));
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("read {}", path.display()))?;
            parse(name, &text).with_context(|| format!("{}", path.display()))
        })
        .collect()
}

/// The ink, paper, ember and ash an atlas is coloured with.
fn colors(a: Appearance) -> [Rgb; 4] {
    let r = roles(a);
    [palette::INK, palette::PAPER, r.accent.0, r.muted.0]
}

pub struct Atlas {
    pub w: u32,
    pub h: u32,
    pub png: Vec<u8>,
    pub sprites: Vec<Sprite>,
}

pub fn pack(sprites: &[Sprite], appearance: Appearance) -> Result<Atlas> {
    let cols = sprites.iter().map(|s| s.frames.len()).max().unwrap_or(1) as u32;
    let (w, h) = (cols * CELL, sprites.len() as u32 * CELL);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let [ink, paper, ember, ash] = colors(appearance);
    for (row, s) in sprites.iter().enumerate() {
        for (col, frame) in s.frames.iter().enumerate() {
            for (y, cells) in frame.iter().enumerate() {
                for (x, c) in cells.iter().enumerate() {
                    let color = match c {
                        b'#' => ink,
                        b'o' => paper,
                        b'e' => ember,
                        b'a' => ash,
                        _ => continue,
                    };
                    let px = col * CELL as usize + x;
                    let py = row * CELL as usize + y;
                    let i = (py * w as usize + px) * 4;
                    rgba[i..i + 4].copy_from_slice(&[color.0, color.1, color.2, 255]);
                }
            }
        }
    }
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::High);
        let mut writer = enc.write_header()?;
        writer.write_image_data(&rgba)?;
    }
    Ok(Atlas {
        w,
        h,
        png,
        sprites: sprites.to_vec(),
    })
}

pub struct Outputs {
    pub hud: Atlas,
    pub studio: Atlas,
    pub json: String,
    pub rust: String,
}

pub fn build(root: &Path) -> Result<Outputs> {
    let all = load(root)?;
    let hud_sprites: Vec<Sprite> = all
        .iter()
        .filter(|s| HUD_STATES.contains(&s.name.as_str()))
        .cloned()
        .collect();
    let hud = pack(&hud_sprites, Appearance::Hud)?;
    let studio = pack(&all, Appearance::Light)?;
    for (name, a) in [("piq_hud.png", &hud), ("piq_studio.png", &studio)] {
        ensure!(
            a.png.len() <= ATLAS_BUDGET,
            "{name} is {} B, over the 13 §8 budget of {ATLAS_BUDGET} B",
            a.png.len()
        );
    }
    let json = serde_json::to_string_pretty(&json!({
        "generated_by": "cargo xtask assets",
        "cell": CELL,
        "atlases": {
            "hud": atlas_json("piq_hud.png", &hud),
            "studio": atlas_json("piq_studio.png", &studio),
        },
    }))? + "\n";
    let rust = rustfmt(&rust(&hud, &studio))?;
    Ok(Outputs {
        hud,
        studio,
        json,
        rust,
    })
}

fn atlas_json(file: &str, a: &Atlas) -> Value {
    json!({
        "file": file,
        "w": a.w,
        "h": a.h,
        "states": a.sprites.iter().enumerate().map(|(row, s)| json!({
            "name": s.name,
            "frames": (0..s.frames.len()).map(|i| [i as u32 * CELL, row as u32 * CELL, CELL, CELL]).collect::<Vec<_>>(),
            "fps": s.fps,
            "loop": s.mode,
        })).collect::<Vec<_>>(),
    })
}

/// The generated module as `cargo fmt` leaves it, so `fmt --check` and `assets --check`
/// agree.
fn rustfmt(src: &str) -> Result<String> {
    use std::io::Write;
    let mut child = std::process::Command::new("rustfmt")
        .args(["--edition", "2024", "--emit", "stdout"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .context("rustfmt")?;
    child
        .stdin
        .take()
        .context("rustfmt stdin")?
        .write_all(src.as_bytes())?;
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success(),
        "rustfmt failed on the generated atlas module"
    );
    String::from_utf8(out.stdout).context("rustfmt output")
}

fn mode_ident(m: &str) -> &'static str {
    match m {
        "loop" => "Loop",
        "once" => "Once",
        "hold" => "Hold",
        "bucket" => "Bucket",
        "progress" => "Progress",
        _ => "Still",
    }
}

fn rust(hud: &Atlas, studio: &Atlas) -> String {
    let mut s = String::from(
        "//! @generated by `cargo xtask assets` from `assets/piq/*.piq` (13 §6.2). Do not edit:\n\
         //! change the grids and re-run.\n\n\
         use super::sprite::{Atlas, Mode, State};\n",
    );
    for (module, file, a) in [
        ("hud", "piq_hud.png", hud),
        ("studio", "piq_studio.png", studio),
    ] {
        let _ = write!(
            s,
            "\npub mod {module} {{\n    use super::*;\n\n    pub const ATLAS: Atlas = Atlas {{\n        png: include_bytes!(\"../../../assets/piq/{file}\"),\n        w: {},\n        h: {},\n        states: STATES,\n    }};\n\n    pub const STATES: &[State] = &[",
            a.w, a.h
        );
        for (i, sp) in a.sprites.iter().enumerate() {
            let _ = write!(
                s,
                "{}{}",
                if i == 0 { "" } else { ", " },
                sp.name.to_uppercase()
            );
        }
        s.push_str("];\n");
        for (row, sp) in a.sprites.iter().enumerate() {
            let _ = write!(
                s,
                "    pub const {}: State = State {{\n        name: \"{}\",\n        row: {row},\n        frames: {},\n        fps: {},\n        mode: Mode::{},\n    }};\n",
                sp.name.to_uppercase(),
                sp.name,
                sp.frames.len(),
                sp.fps,
                mode_ident(sp.mode)
            );
        }
        s.push_str("}\n");
    }
    s
}

/// The committed outputs, each with what the sources generate.
pub fn files(root: &Path, o: &Outputs) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    vec![
        (root.join(SRC_DIR).join("piq_hud.png"), o.hud.png.clone()),
        (
            root.join(SRC_DIR).join("piq_studio.png"),
            o.studio.png.clone(),
        ),
        (
            root.join(SRC_DIR).join("piq.json"),
            o.json.clone().into_bytes(),
        ),
        (root.join(RUST_OUT), o.rust.clone().into_bytes()),
    ]
}

pub fn write(root: &Path) -> Result<()> {
    let o = build(root)?;
    for (path, bytes) in files(root, &o) {
        std::fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))?;
        println!("wrote {}", path.display());
    }
    println!(
        "piq: hud {}×{} ({} B), studio {}×{} ({} B)",
        o.hud.w,
        o.hud.h,
        o.hud.png.len(),
        o.studio.w,
        o.studio.h,
        o.studio.png.len()
    );
    Ok(())
}

/// Fails when a committed output differs from what the grids generate.
pub fn check(root: &Path) -> Result<()> {
    let o = build(root)?;
    let stale: Vec<String> = files(root, &o)
        .into_iter()
        .filter(|(p, want)| std::fs::read(p).ok().as_deref() != Some(want.as_slice()))
        .map(|(p, _)| p.strip_prefix(root).unwrap_or(&p).display().to_string())
        .collect();
    if !stale.is_empty() {
        bail!(
            "stale Piq outputs (run `cargo xtask assets`): {}",
            stale.join(", ")
        );
    }
    println!("piq: atlases, piq.json and {RUST_OUT} match assets/piq/*.piq");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 13 §6.2/§6.3 and §8: every grid parses (12 × 12, palette, ≤ 8 frames), the
    // HUD atlas holds the five HUD states without `arming` (ADR-038), both atlases fit
    // 8 KB, and the committed outputs are what the grids generate.
    #[test]
    fn atlases_build_and_are_current() {
        let root = crate::root();
        check(&root).unwrap_or_else(|e| panic!("{e:#}"));
        let o = build(&root).unwrap_or_else(|e| panic!("{e:#}"));
        let names: Vec<&str> = o.hud.sprites.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, HUD_STATES);
        let listening = &o.hud.sprites[0];
        assert_eq!((listening.frames.len(), listening.mode), (3, "bucket"));
    }

    // Protects 13 §6.2: malformed grids are refused with a reason, never packed.
    #[test]
    fn bad_grids_are_refused() {
        let row = "............\n";
        let frame = row.repeat(12);
        for (text, why) in [
            (format!("# x 6 loop\n{frame}"), "header names"),
            (format!("# done 6 spin\n{frame}"), "loop"),
            (format!("# done 6 once\n{}", row.repeat(11)), "rows"),
            (
                format!("# done 6 once\n{}", frame.replacen('.', "z", 1)),
                "palette",
            ),
            (format!("# done - once\n{frame}"), "fps"),
        ] {
            let e = parse("done", &text).err().map(|e| format!("{e:#}"));
            assert!(
                e.as_deref().is_some_and(|e| e.contains(why)),
                "{why}: {e:?}"
            );
        }
    }
}
