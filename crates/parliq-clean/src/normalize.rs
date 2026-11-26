//! S0 steps 1–4 (07 §6.3): NFC, control removal, whitespace collapse, trim, and the
//! raw → source [`OffsetMap`] used for word alignment (07 §6.2.2).

use std::borrow::Cow;
use std::ops::Range;
use unicode_normalization::char::canonical_combining_class;
use unicode_normalization::{UnicodeNormalization, is_nfc};

use crate::wordlists::{SILENCE_MARKERS, has};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Seg {
    pub raw: Range<u32>,
    pub src: Range<u32>,
    /// Bytes copied unchanged (`src.len() == raw.len()`); otherwise an S0 edit.
    pub copied: bool,
}

/// Raw `Transcript.text` bytes → source bytes. Sorted, contiguous, covers the raw text.
#[derive(Clone, Debug, Default)]
pub(crate) struct OffsetMap {
    pub segs: Vec<Seg>,
}

impl OffsetMap {
    fn seg_at(&self, raw: u32) -> Option<&Seg> {
        let i = self.segs.partition_point(|s| s.raw.end <= raw);
        self.segs.get(i)
    }

    /// Maps a raw range start into source coordinates.
    pub fn map_start(&self, raw: u32) -> u32 {
        match self.seg_at(raw) {
            Some(s) if s.copied => s.src.start + (raw - s.raw.start),
            Some(s) => s.src.start,
            None => self.segs.last().map_or(0, |s| s.src.end),
        }
    }

    /// Maps a raw range end into source coordinates.
    pub fn map_end(&self, raw: u32) -> u32 {
        if raw == 0 {
            return 0;
        }
        match self.seg_at(raw - 1) {
            Some(s) if s.copied => s.src.start + (raw - s.raw.start),
            Some(s) => s.src.end,
            None => self.segs.last().map_or(0, |s| s.src.end),
        }
    }
}

pub(crate) struct Normalized<'a> {
    pub source: Cow<'a, str>,
    pub map: OffsetMap,
    pub control_removed: u32,
}

/// True when the trimmed text consists only of silence markers (S0 step 2).
pub(crate) fn is_silence(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() {
        return true;
    }
    let lower = t.to_lowercase();
    let mut rest = lower.as_str();
    let mut any = false;
    'outer: while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        for m in SILENCE_MARKERS {
            if let Some(r) = rest.strip_prefix(m) {
                rest = r;
                any = true;
                continue 'outer;
            }
        }
        return false;
    }
    debug_assert!(has(SILENCE_MARKERS, "♪"));
    any
}

fn is_hspace(c: char) -> bool {
    c != '\n' && c.is_whitespace()
}

/// Builder that tracks copied vs edited segments.
struct Builder {
    out: String,
    segs: Vec<Seg>,
}

impl Builder {
    fn push(&mut self, raw: Range<usize>, text: &str, copied: bool) {
        let src_start = self.out.len() as u32;
        self.out.push_str(text);
        let src_end = self.out.len() as u32;
        let raw = raw.start as u32..raw.end as u32;
        if let Some(last) = self.segs.last_mut()
            && last.copied == copied
            && last.raw.end == raw.start
            && last.src.end == src_start
        {
            last.raw.end = raw.end;
            last.src.end = src_end;
            return;
        }
        self.segs.push(Seg {
            raw,
            src: src_start..src_end,
            copied,
        });
    }
}

/// Runs S0 steps 1, 3 and 4. Step 2 (silence) is [`is_silence`].
pub(crate) fn normalize(raw: &str) -> Normalized<'_> {
    if fast_path_clean(raw) {
        let len = raw.len() as u32;
        return Normalized {
            source: Cow::Borrowed(raw),
            map: OffsetMap {
                segs: vec![Seg {
                    raw: 0..len,
                    src: 0..len,
                    copied: true,
                }],
            },
            control_removed: 0,
        };
    }
    let nfc_ok = is_nfc(raw);
    let mut b = Builder {
        out: String::with_capacity(raw.len()),
        segs: Vec::new(),
    };
    let mut control_removed = 0;
    // Leading trim: skip whitespace at the start.
    let bytes = raw.as_bytes();
    let mut iter = raw.char_indices().peekable();
    let mut pending_space: Option<Range<usize>> = None; // raw range of a whitespace run
    let mut started = false;
    let mut unit = String::new();
    while let Some((i, c)) = iter.next() {
        let clen = c.len_utf8();
        if c == '\r' && bytes.get(i + 1) == Some(&b'\n') {
            // `\r\n` → `\n`: the `\r` is an edit of zero output bytes, merged below.
            flush_space(&mut b, &mut pending_space, started, raw);
            b.push(i..i + 1, "", false);
            continue;
        }
        if c == '\n' {
            flush_space(&mut b, &mut pending_space, started, raw);
            if started {
                b.push(i..i + 1, "\n", true);
            } else {
                b.push(i..i + 1, "", false);
            }
            continue;
        }
        if is_hspace(c) {
            match &mut pending_space {
                Some(r) => r.end = i + clen,
                None => pending_space = Some(i..i + clen),
            }
            continue;
        }
        if c.is_control() {
            control_removed += 1;
            b.push(i..i + clen, "", false);
            continue;
        }
        flush_space(&mut b, &mut pending_space, started, raw);
        started = true;
        if nfc_ok {
            b.push(i..i + clen, &raw[i..i + clen], true);
            continue;
        }
        // NFC per combining sequence: a starter plus following non-starters.
        let mut end = i + clen;
        while let Some(&(j, d)) = iter.peek() {
            if canonical_combining_class(d) == 0 {
                break;
            }
            end = j + d.len_utf8();
            iter.next();
        }
        unit.clear();
        unit.extend(raw[i..end].nfc());
        let same = unit == raw[i..end];
        b.push(i..end, &unit, same);
    }
    // Trailing whitespace run is dropped (trim).
    if let Some(r) = pending_space.take() {
        b.push(r, "", false);
    }
    // Trim trailing newlines.
    while b.out.ends_with(['\n', ' ']) {
        b.out.pop();
        trim_last_output_byte(&mut b.segs);
    }
    let mut out = b.out;
    let mut segs = b.segs;
    // Cross-sequence compositions (rare) fall back to one coarse edit segment.
    if !is_nfc(&out) {
        out = out.nfc().collect();
        segs = vec![Seg {
            raw: 0..raw.len() as u32,
            src: 0..out.len() as u32,
            copied: false,
        }];
    }
    if out == raw {
        let len = raw.len() as u32;
        return Normalized {
            source: Cow::Borrowed(raw),
            map: OffsetMap {
                segs: vec![Seg {
                    raw: 0..len,
                    src: 0..len,
                    copied: true,
                }],
            },
            control_removed,
        };
    }
    Normalized {
        source: Cow::Owned(out),
        map: OffsetMap { segs },
        control_removed,
    }
}

fn flush_space(b: &mut Builder, pending: &mut Option<Range<usize>>, started: bool, raw: &str) {
    if let Some(r) = pending.take() {
        if !started {
            b.push(r, "", false);
        } else if &raw[r.clone()] == " " {
            b.push(r, " ", true);
        } else {
            b.push(r, " ", false);
        }
    }
}

/// Drops the last output byte (a trailing `\n`) from the segment table.
fn trim_last_output_byte(segs: &mut Vec<Seg>) {
    let Some(pos) = segs.iter().rposition(|s| !s.src.is_empty()) else {
        return;
    };
    let seg = &mut segs[pos];
    if seg.copied {
        // Split off the final raw byte as an edit that maps to nothing.
        seg.raw.end -= 1;
        seg.src.end -= 1;
        let raw_end = seg.raw.end;
        let src_end = seg.src.end;
        segs.insert(
            pos + 1,
            Seg {
                raw: raw_end..raw_end + 1,
                src: src_end..src_end,
                copied: false,
            },
        );
        // Later (empty) segments keep pointing at the new end.
        for s in segs.iter_mut().skip(pos + 2) {
            s.src = src_end..src_end;
        }
    } else {
        seg.src.end -= 1;
        let src_end = seg.src.end;
        for s in segs.iter_mut().skip(pos + 1) {
            s.src = src_end..src_end;
        }
    }
}

/// Text that S0 would leave unchanged: NFC, no controls, single ASCII spaces, trimmed.
fn fast_path_clean(raw: &str) -> bool {
    let b = raw.as_bytes();
    if b.is_empty() {
        return true;
    }
    let first = raw.chars().next();
    let last = raw.chars().next_back();
    if first.is_some_and(char::is_whitespace) || last.is_some_and(char::is_whitespace) {
        return false;
    }
    let mut prev_space = false;
    for c in raw.chars() {
        if c == ' ' {
            if prev_space {
                return false;
            }
            prev_space = true;
            continue;
        }
        prev_space = false;
        if c == '\n' {
            continue;
        }
        if c.is_whitespace() || c.is_control() {
            return false;
        }
    }
    raw.is_ascii() || is_nfc(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects C83 (byte_range mapped across an S0 whitespace collapse) and S0 steps 1–4.
    #[test]
    fn normalize_and_map() {
        let cases: &[(&str, &str)] = &[
            ("Port the HUD", "Port the HUD"),
            ("Port  the HUD", "Port the HUD"),
            ("  lead and trail \n", "lead and trail"),
            ("a\r\nb", "a\nb"),
            ("tab\there", "tab here"),
            ("ctl\u{7}x", "ctlx"),
            ("cafe\u{301} ok", "caf\u{e9} ok"),
            ("a \u{a0} b", "a b"),
        ];
        for (raw, want) in cases {
            let n = normalize(raw);
            assert_eq!(n.source, *want, "{raw:?}");
            assert!(
                matches!(n.source, Cow::Borrowed(_)) == (raw == want),
                "{raw:?}"
            );
        }
        // C83: "ruin" at raw 15..19 maps to source 14..18 after the collapse.
        let raw = "Port  the HUD to ruin later.";
        let n = normalize(raw);
        let r = raw.find("ruin").unwrap_or(0) as u32;
        let (s, e) = (n.map.map_start(r), n.map.map_end(r + 4));
        assert_eq!(&n.source[s as usize..e as usize], "ruin");
    }

    // Protects C65: whole-text silence markers only.
    #[test]
    fn silence_markers() {
        for (t, want) in [
            ("[BLANK_AUDIO]", true),
            (" [MUSIC] ♪ ", true),
            ("(silence)", true),
            ("thanks for watching", false),
            ("[BLANK_AUDIO] hello", false),
        ] {
            assert_eq!(is_silence(t), want, "{t}");
        }
    }
}
