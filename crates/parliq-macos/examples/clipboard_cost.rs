//! What a clipboard snapshot costs (ADR-092): `changeCount` reads and full board reads
//! for typical and large boards, on the general pasteboard. Prints one JSON report.
//!
//! `cargo run --release -p parliq-macos --example clipboard_cost [out.json]` on mini-m4
//! (works over ssh). It overwrites the clipboard and leaves it empty.

#[cfg(target_os = "macos")]
fn main() {
    if let Err(e) = mac::run() {
        eprintln!("clipboard_cost: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("clipboard_cost runs on macOS only");
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::{NSData, NSString};
    use parliq_macos::deliver::MacClipboard;
    use parliq_platform::ClipboardTxn;
    use serde_json::{Value, json};
    use std::time::Instant;

    /// One board: a name and its flavors (type, bytes).
    type Board = (&'static str, Vec<(&'static str, Vec<u8>)>);

    fn stats(mut us: Vec<f64>) -> Value {
        us.sort_by(f64::total_cmp);
        let at = |q: f64| us[((us.len() - 1) as f64 * q).round() as usize];
        json!({ "n": us.len(), "median_us": at(0.5), "p95_us": at(0.95), "max_us": at(1.0) })
    }

    /// Fills the board with one item carrying `flavors` (type, bytes).
    fn fill(flavors: &[(&str, Vec<u8>)]) {
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        for (ty, data) in flavors {
            pb.setData_forType(Some(&NSData::with_bytes(data)), &NSString::from_str(ty));
        }
    }

    fn bytes(n: usize) -> Vec<u8> {
        // Printable and incompressible enough; content doesn't matter to the pasteboard.
        (0..n).map(|i| b'a' + ((i * 7919) % 26) as u8).collect()
    }

    pub fn run() -> Result<(), String> {
        let out = std::env::args().nth(1);
        let cb = MacClipboard;

        let mut gen_us = Vec::new();
        for _ in 0..2000 {
            let t = Instant::now();
            std::hint::black_box(cb.generation());
            gen_us.push(t.elapsed().as_secs_f64() * 1e6);
        }

        let text = |n| ("public.utf8-plain-text", bytes(n));
        let boards: Vec<Board> = vec![
            ("text_64B", vec![text(64)]),
            ("text_4KiB", vec![text(4 << 10)]),
            (
                "rich_text_html_rtf_3x20KiB",
                vec![
                    text(20 << 10),
                    ("public.html", bytes(20 << 10)),
                    ("public.rtf", bytes(20 << 10)),
                ],
            ),
            ("text_1MiB", vec![text(1 << 20)]),
            ("tiff_8MiB", vec![("public.tiff", bytes(8 << 20))]),
            ("tiff_30MiB", vec![("public.tiff", bytes(30 << 20))]),
        ];
        let mut reads = serde_json::Map::new();
        for (name, flavors) in &boards {
            fill(flavors);
            let mut us = Vec::new();
            let mut total = 0;
            for _ in 0..25 {
                let t = Instant::now();
                let (snap, _) = cb.snapshot().map_err(|e| format!("{name}: {e}"))?;
                us.push(t.elapsed().as_secs_f64() * 1e6);
                total = snap.bytes();
            }
            reads.insert(
                (*name).into(),
                json!({ "bytes": total, "snapshot": stats(us) }),
            );
        }
        fill(&[]);
        let report = json!({
            "what": "MacClipboard::generation() (changeCount) and ::snapshot() on the general pasteboard",
            "host": std::process::Command::new("hostname").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default(),
            "change_count": stats(gen_us),
            "snapshot_reads": reads,
        });
        let s = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        println!("{s}");
        if let Some(path) = out {
            std::fs::write(&path, s).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
