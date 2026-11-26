//! S7 grammar, rendering, written reparse and verbalisation (07 §S7).
//!
//! Values are exact decimal strings ("2500", "2.5", "2.0"), so the proof compares
//! strings, never floats.

use parliq_core::text::NumKind;

pub(crate) fn unit(w: &str) -> Option<u64> {
    Some(match w {
        "zero" => 0,
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        _ => return None,
    })
}

fn teen(w: &str) -> Option<u64> {
    Some(match w {
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        _ => return None,
    })
}

fn tens(w: &str) -> Option<u64> {
    Some(match w {
        "twenty" => 20,
        "thirty" => 30,
        "forty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        _ => return None,
    })
}

fn magnitude(w: &str) -> Option<u64> {
    Some(match w {
        "thousand" => 1_000,
        "million" => 1_000_000,
        "billion" => 1_000_000_000,
        "trillion" => 1_000_000_000_000,
        _ => return None,
    })
}

/// Words of the number lexicon (hyphenated tens-units are split by the caller).
pub(crate) fn in_lexicon(w: &str) -> bool {
    unit(w).is_some()
        || teen(w).is_some()
        || tens(w).is_some()
        || magnitude(w).is_some()
        || matches!(
            w,
            "hundred" | "point" | "oh" | "a" | "and" | "percent" | "per" | "cent"
        )
}

/// A word that is itself a number value (not a joiner like `a`, `and`, `point`).
pub(crate) fn is_number_word(w: &str) -> bool {
    unit(w).is_some()
        || teen(w).is_some()
        || tens(w).is_some()
        || magnitude(w).is_some()
        || w == "hundred"
}

fn sub100(w: &[&str], i: usize) -> Option<(u64, usize)> {
    let x = *w.get(i)?;
    if let Some(t) = tens(x) {
        if let Some(u) = w.get(i + 1).and_then(|y| unit(y))
            && u > 0
        {
            return Some((t + u, i + 2));
        }
        return Some((t, i + 1));
    }
    if let Some(t) = teen(x) {
        return Some((t, i + 1));
    }
    unit(x).map(|u| (u, i + 1))
}

fn sub1000(w: &[&str], i: usize) -> Option<(u64, usize)> {
    let x = *w.get(i)?;
    let (h, j) = if w.get(i + 1) == Some(&"hundred") {
        match x {
            "a" => (100, i + 2),
            _ => match unit(x) {
                Some(u) if u > 0 => (u * 100, i + 2),
                _ => return sub100(w, i),
            },
        }
    } else if x == "hundred" {
        (100, i + 1)
    } else {
        return sub100(w, i);
    };
    if w.get(j) == Some(&"and") {
        let (s, k) = sub100(w, j + 1)?;
        return Some((h + s, k));
    }
    match sub100(w, j) {
        Some((s, k)) => Some((h + s, k)),
        None => Some((h, j)),
    }
}

/// Parses a whole run as one cardinal, or `None`.
pub(crate) fn cardinal(w: &[&str]) -> Option<u64> {
    if w.is_empty() {
        return None;
    }
    let mut total: u64 = 0;
    let mut i = 0;
    let mut last_mag = u64::MAX;
    while i < w.len() {
        let (g, j) = if w[i] == "a" && w.get(i + 1).and_then(|x| magnitude(x)).is_some() {
            (1, i + 1)
        } else {
            sub1000(w, i)?
        };
        if let Some(m) = w.get(j).and_then(|x| magnitude(x)) {
            if m >= last_mag {
                return None;
            }
            total = total.checked_add(g.checked_mul(m)?)?;
            last_mag = m;
            i = j + 1;
            if w.get(i) == Some(&"and") && m == 1_000 {
                i += 1;
                if i >= w.len() {
                    return None;
                }
            }
            continue;
        }
        total = total.checked_add(g)?;
        if j != w.len() {
            return None;
        }
        i = j;
    }
    Some(total)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Parsed {
    /// Exact decimal value, e.g. "2500", "2.5", "2500000".
    pub value: String,
    pub kind: NumKind,
    pub percent: bool,
    /// Rendered written form, e.g. "2,500", "2.5 million", "40%".
    pub rendered: String,
}

fn digits_word(w: &str) -> Option<char> {
    if w == "oh" {
        return Some('0');
    }
    unit(w).and_then(|u| char::from_digit(u as u32, 10))
}

/// Multiplies a decimal `int.frac` by 10^exp and normalises.
pub(crate) fn scale(int: &str, frac: &str, exp: u32) -> String {
    let mut digits: String = int.to_string();
    let mut f: Vec<char> = frac.chars().collect();
    for _ in 0..exp {
        if f.is_empty() {
            digits.push('0');
        } else {
            digits.push(f.remove(0));
        }
    }
    let trimmed = digits.trim_start_matches('0');
    let int_part = if trimmed.is_empty() { "0" } else { trimmed };
    if f.is_empty() {
        int_part.to_string()
    } else {
        format!("{int_part}.{}", f.iter().collect::<String>())
    }
}

fn group_thousands(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn mag_word(m: u64) -> &'static str {
    match m {
        1_000_000 => "million",
        1_000_000_000 => "billion",
        _ => "trillion",
    }
}

fn exp_of(m: u64) -> u32 {
    match m {
        1_000 => 3,
        1_000_000 => 6,
        1_000_000_000 => 9,
        _ => 12,
    }
}

/// Parses a run (lowercase words, hyphens already split) as exactly one value.
/// `year_cue`: the run directly follows a year cue word or a month name.
pub(crate) fn parse(w: &[&str], year_cue: bool) -> Option<Parsed> {
    if w.is_empty() {
        return None;
    }
    let (body, percent) = if w.last() == Some(&"percent") {
        (&w[..w.len() - 1], true)
    } else if w.len() >= 2 && w[w.len() - 2..] == ["per", "cent"] {
        (&w[..w.len() - 2], true)
    } else {
        (w, false)
    };
    if body.is_empty() {
        return None;
    }
    if let Some(p) = body.iter().position(|x| *x == "point") {
        let int = cardinal(&body[..p])?;
        let mut frac = String::new();
        let mut k = p + 1;
        while let Some(d) = body.get(k).and_then(|x| digits_word(x)) {
            frac.push(d);
            k += 1;
        }
        if frac.is_empty() {
            return None;
        }
        let mag = if k < body.len() {
            let m = magnitude(body[k])?;
            if m < 1_000_000 || k + 1 != body.len() || percent {
                return None;
            }
            Some(m)
        } else {
            None
        };
        let base = format!("{int}.{frac}");
        return Some(match (mag, percent) {
            (Some(m), _) => Parsed {
                value: scale(&int.to_string(), &frac, exp_of(m)),
                kind: NumKind::Magnitude,
                percent: false,
                rendered: format!("{base} {}", mag_word(m)),
            },
            (None, true) => Parsed {
                value: base.clone(),
                kind: NumKind::Percent,
                percent: true,
                rendered: format!("{base}%"),
            },
            (None, false) => Parsed {
                value: base.clone(),
                kind: NumKind::Decimal,
                percent: false,
                rendered: base,
            },
        });
    }
    if body.contains(&"oh") || body.contains(&"per") || body.contains(&"cent") {
        // `oh` outside decimals only appears in pair-style years.
        return if percent { None } else { year(body, year_cue) };
    }
    if let Some(v) = cardinal(body) {
        if percent {
            return Some(Parsed {
                value: v.to_string(),
                kind: NumKind::Percent,
                percent: true,
                rendered: format!("{v}%"),
            });
        }
        // "<group> <magnitude ≥ million>" renders as digits + word.
        if body.len() >= 2
            && let Some(m) = magnitude(body[body.len() - 1])
            && m >= 1_000_000
            && v % m == 0
            && v / m < 1000
            && cardinal(&body[..body.len() - 1]) == Some(v / m)
        {
            return Some(Parsed {
                value: v.to_string(),
                kind: NumKind::Magnitude,
                percent: false,
                rendered: format!("{} {}", v / m, mag_word(m)),
            });
        }
        let rendered = if v >= 10_000 {
            group_thousands(v)
        } else {
            v.to_string()
        };
        return Some(Parsed {
            value: v.to_string(),
            kind: NumKind::Cardinal,
            percent: false,
            rendered,
        });
    }
    if percent {
        return None;
    }
    year(body, year_cue)
}

fn year(w: &[&str], cue: bool) -> Option<Parsed> {
    if !cue || w.len() < 2 {
        return None;
    }
    let century = match w[0] {
        "nineteen" => 19,
        "twenty" => 20,
        _ => return None,
    };
    let rest = &w[1..];
    let yy = if rest[0] == "oh" {
        if rest.len() != 2 {
            return None;
        }
        match unit(rest[1]) {
            Some(u) if u > 0 => u,
            _ => return None,
        }
    } else {
        let (v, k) = sub100(rest, 0)?;
        if k != rest.len() || v < 10 {
            return None;
        }
        v
    };
    let y = century * 100 + yy;
    Some(Parsed {
        value: y.to_string(),
        kind: NumKind::Year,
        percent: false,
        rendered: y.to_string(),
    })
}

/// Reparses a written number with the written grammar (digits, `,` groups, `.`, `%`,
/// ` million`). Returns the exact value string.
pub(crate) fn reparse_written(r: &str) -> Option<(String, bool)> {
    let (num, mag) = match r.split_once(' ') {
        Some((n, m)) => (n, Some(m)),
        None => (r, None),
    };
    let (num, percent) = match num.strip_suffix('%') {
        Some(n) => (n, true),
        None => (num, false),
    };
    let (int, frac) = match num.split_once('.') {
        Some((i, f)) => (i, f),
        None => (num, ""),
    };
    let int: String = if int.contains(',') {
        let groups: Vec<&str> = int.split(',').collect();
        if groups.len() < 2
            || !(1..=3).contains(&groups[0].len())
            || groups[1..].iter().any(|g| g.len() != 3)
        {
            return None;
        }
        groups.concat()
    } else {
        int.to_string()
    };
    if int.is_empty()
        || !int.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let exp = match mag {
        None => 0,
        Some("million") => 6,
        Some("billion") => 9,
        Some("trillion") => 12,
        Some(_) => return None,
    };
    let v = if exp == 0 && frac.is_empty() {
        let t = int.trim_start_matches('0');
        if t.is_empty() { "0".into() } else { t.into() }
    } else if exp == 0 {
        format!("{}.{frac}", scale(&int, "", 0))
    } else {
        scale(&int, frac, exp)
    };
    Some((v, percent))
}

const UNITS: [&str; 10] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
];
const TEENS: [&str; 10] = [
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];

fn words_sub100(v: u64, out: &mut Vec<&'static str>) {
    match v {
        0..=9 => out.push(UNITS[v as usize]),
        10..=19 => out.push(TEENS[(v - 10) as usize]),
        _ => {
            out.push(TENS[(v / 10) as usize]);
            if !v.is_multiple_of(10) {
                out.push(UNITS[(v % 10) as usize]);
            }
        }
    }
}

fn words_sub1000(v: u64, out: &mut Vec<&'static str>) {
    if v >= 100 {
        out.push(UNITS[(v / 100) as usize]);
        out.push("hundred");
    }
    if !v.is_multiple_of(100) || v == 0 {
        words_sub100(v % 100, out);
    }
}

pub(crate) fn words_int(v: u64, out: &mut Vec<&'static str>) {
    if v == 0 {
        out.push("zero");
        return;
    }
    let mags: [(u64, &str); 4] = [
        (1_000_000_000_000, "trillion"),
        (1_000_000_000, "billion"),
        (1_000_000, "million"),
        (1_000, "thousand"),
    ];
    let mut rest = v;
    for (m, w) in mags {
        if rest >= m {
            words_sub1000(rest / m, out);
            out.push(w);
            rest %= m;
        }
    }
    if rest > 0 {
        words_sub1000(rest, out);
    }
}

/// Verbalises a rendered form back to canonical words (07 §S7 proof step 4).
pub(crate) fn verbalise(r: &str, kind: NumKind) -> Option<String> {
    let mut out: Vec<&'static str> = Vec::new();
    let (num, mag) = match r.split_once(' ') {
        Some((n, m)) => (n, Some(m)),
        None => (r, None),
    };
    let (num, percent) = match num.strip_suffix('%') {
        Some(n) => (n, true),
        None => (num, false),
    };
    let num: String = num.chars().filter(|c| *c != ',').collect();
    let (int, frac) = match num.split_once('.') {
        Some((i, f)) => (i.to_string(), f.to_string()),
        None => (num.clone(), String::new()),
    };
    let iv: u64 = int.parse().ok()?;
    if kind == NumKind::Year {
        let (c, yy) = (iv / 100, iv % 100);
        words_sub100(c, &mut out);
        if yy < 10 {
            out.push("oh");
            out.push(UNITS[yy as usize]);
        } else {
            words_sub100(yy, &mut out);
        }
        return Some(out.join(" "));
    }
    words_int(iv, &mut out);
    if !frac.is_empty() {
        out.push("point");
        for d in frac.chars() {
            out.push(UNITS[d.to_digit(10)? as usize]);
        }
    }
    if let Some(m) = mag {
        out.push(match m {
            "million" => "million",
            "billion" => "billion",
            "trillion" => "trillion",
            _ => return None,
        });
    }
    if percent {
        out.push("percent");
    }
    Some(out.join(" "))
}

/// Canonicalises a source run (07 §S7 proof step 4): lowercase, hyphens → spaces, drop
/// `and`, leading `a` → `one`, `oh` → `zero` after `point`, `per cent` → `percent`.
pub(crate) fn canonical_source(w: &[&str]) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut after_point = false;
    let mut i = 0;
    while i < w.len() {
        let x = w[i];
        if x == "and" {
            i += 1;
            continue;
        }
        if x == "point" {
            after_point = true;
            out.push(x);
        } else if x == "a" && out.is_empty() {
            out.push("one");
        } else if x == "oh" && after_point {
            out.push("zero");
        } else if x == "per" && w.get(i + 1) == Some(&"cent") {
            out.push("percent");
            i += 1;
        } else {
            if magnitude(x).is_some() || x == "percent" {
                after_point = false;
            }
            out.push(x);
        }
        i += 1;
    }
    out.join(" ")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Proof {
    pub parsed: Parsed,
    pub reparsed: String,
    pub verbalised: String,
}

/// Runs the four-step proof (parse, render, reparse, verbalise). `None` = stays words.
pub(crate) fn prove(w: &[&str], year_cue: bool) -> Option<Proof> {
    let parsed = parse(w, year_cue)?;
    let (reparsed, pct) = reparse_written(&parsed.rendered)?;
    if reparsed != parsed.value || pct != parsed.percent {
        return None;
    }
    let verbalised = verbalise(&parsed.rendered, parsed.kind)?;
    if verbalised != canonical_source(w) {
        return None;
    }
    Some(Proof {
        parsed,
        reparsed,
        verbalised,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conv(s: &str, cue: bool) -> Option<String> {
        let w: Vec<&str> = s.split([' ', '-']).collect();
        prove(&w, cue).map(|p| p.parsed.rendered)
    }

    // Protects the S7 render table and the one-value rule (C32–C45, C95).
    #[test]
    fn proof_table() {
        let cases: &[(&str, bool, Option<&str>)] = &[
            ("twenty five", false, Some("25")),
            ("twenty-five", false, Some("25")),
            ("six hundred", false, Some("600")),
            ("two thousand five hundred", false, Some("2500")),
            ("twelve thousand", false, Some("12,000")),
            ("two million", false, Some("2 million")),
            ("two point five million", false, Some("2.5 million")),
            ("five point five", false, Some("5.5")),
            ("three point one four", false, Some("3.14")),
            ("two point oh", false, Some("2.0")),
            ("forty percent", false, Some("40%")),
            ("five percent", false, Some("5%")),
            ("two point five per cent", false, Some("2.5%")),
            ("twenty twenty four", true, Some("2024")),
            ("nineteen ninety nine", true, Some("1999")),
            ("twenty oh five", true, Some("2005")),
            ("a hundred and twenty one", false, Some("121")),
            ("two thousand and ten", false, Some("2010")),
            // One value or nothing.
            ("three thirty", false, None),
            ("one two three four", false, None),
            ("twenty twenty four", false, None),
        ];
        for (s, cue, want) in cases {
            assert_eq!(conv(s, *cue).as_deref(), *want, "{s}");
        }
    }
}
