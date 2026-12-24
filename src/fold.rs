//! Canonical folded output: one line per distinct stack, sorted, zero weights dropped.

use std::fmt::Write as _;

use crate::profile::{FrameTable, Profile};

/// Render `profile` as canonical folded text: one line per distinct stack, sorted, zero weights
/// dropped; `fold(fold(x)) == fold(x)`.
///
/// Folded text cannot carry `;` inside a frame name (it is the separator) or control
/// characters, which perf and pprof names may contain (Go generic shapes hold `;`). They are
/// written as `⁏` (U+204F) and `�` (U+FFFD). If that maps two different stacks to the same text,
/// the result would be ambiguous, so this returns [`crate::Error::Input`] instead.
pub fn to_folded(profile: &Profile, table: &FrameTable) -> Result<String, crate::Error> {
    let mut lines: Vec<(String, &[crate::FrameId], f64)> = profile
        .stacks
        .iter()
        .filter(|(_, w)| **w > 0.0)
        .map(|(frames, w)| {
            let mut s = String::new();
            for (i, f) in frames.iter().enumerate() {
                if i > 0 {
                    s.push(';');
                }
                push_frame(&mut s, table.name(*f));
            }
            (s, &frames[..], *w)
        })
        .collect();
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    for pair in lines.windows(2) {
        if pair[0].0 == pair[1].0 && pair[0].1 != pair[1].1 {
            return Err(crate::Error::Input(format!(
                "two different stacks fold to the same text ({}); frame names contain `;` or control characters that collide after escaping",
                crate::report::sanitize(&pair[0].0)
            )));
        }
    }
    let mut out = String::new();
    for (s, _, w) in lines {
        let _ = writeln!(out, "{s} {}", format_weight(w));
    }
    Ok(out)
}

fn push_frame(out: &mut String, name: &str) {
    for c in name.chars() {
        if c == ';' {
            out.push('\u{204F}');
        } else if c.is_control() {
            out.push('\u{FFFD}');
        } else {
            out.push(c);
        }
    }
}

/// Integers print without a fraction; other values use the shortest exact representation.
pub fn format_weight(w: f64) -> String {
    if w.fract() == 0.0 && w.abs() < 9_007_199_254_740_992.0 {
        format!("{}", w as i64)
    } else {
        format!("{w}")
    }
}

/// Sum several profiles into one (same frame table). `None` for no input; an error when the
/// sum would exceed 2^53.
pub fn merge(profiles: &[Profile]) -> Option<Result<Profile, crate::Error>> {
    let mut iter = profiles.iter();
    let mut out = iter.next()?.clone();
    for p in iter {
        if p.meta.total_weight > crate::limits::MAX_EXACT_WEIGHT - out.meta.total_weight {
            return Some(Err(crate::Error::Input(
                "merged total weight exceeds 2^53 and cannot be summed exactly".into(),
            )));
        }
        out.meta.records += p.meta.records;
        out.meta.total_weight += p.meta.total_weight;
        out.meta.unknown_weight += p.meta.unknown_weight;
        out.meta.skipped_records += p.meta.skipped_records;
        for (k, w) in &p.stacks {
            *out.stacks.entry(k.clone()).or_insert(0.0) += *w;
        }
    }
    Some(Ok(out))
}
