//! Rendering patches over the source with per-byte origins (07 §6.4 rule zero).

use parliq_core::text::{Patch, Stage};
use std::ops::Range;

/// Where one output byte came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Orig {
    Src(u32),
    /// Index into the rendered patch list.
    Pat(u16),
}

fn stage_rank(s: Stage) -> u8 {
    s as u8
}

/// Sorts patch references for rendering: by start, insertions first, then stage.
pub(crate) fn sort_patches(ps: &mut [&Patch]) {
    ps.sort_by_key(|p| (p.span.start, p.span.end, stage_rank(p.stage)));
}

/// Renders `src[range]` with `patches` (sorted, inside `range`). Returns `Err` with a
/// description when patches overlap or fall outside the range (a render bug).
pub(crate) fn render(
    src: &str,
    range: Range<u32>,
    patches: &[&Patch],
    out: &mut String,
    orig: &mut Vec<Orig>,
) -> Result<(), String> {
    out.clear();
    orig.clear();
    let mut pos = range.start;
    for (pi, p) in patches.iter().enumerate() {
        if p.span.start < pos || p.span.end > range.end || p.span.start > p.span.end {
            return Err(format!(
                "patch {:?} {} at {:?} overlaps or leaves the chunk",
                p.id, p.rule, p.span
            ));
        }
        if !src.is_char_boundary(p.span.start as usize)
            || !src.is_char_boundary(p.span.end as usize)
        {
            return Err(format!("patch {:?} splits a character", p.id));
        }
        copy(src, pos..p.span.start, out, orig);
        out.push_str(&p.replacement);
        orig.extend(std::iter::repeat_n(
            Orig::Pat(pi as u16),
            p.replacement.len(),
        ));
        pos = p.span.end;
    }
    copy(src, pos..range.end, out, orig);
    Ok(())
}

fn copy(src: &str, r: Range<u32>, out: &mut String, orig: &mut Vec<Orig>) {
    if r.start >= r.end {
        return;
    }
    out.push_str(&src[r.start as usize..r.end as usize]);
    orig.extend(r.map(Orig::Src));
}
