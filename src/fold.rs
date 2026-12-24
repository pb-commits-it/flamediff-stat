//! Canonical folded output: one line per distinct stack, sorted, zero weights dropped.

use std::fmt::Write as _;

use crate::profile::{FrameTable, Profile};

/// Render `profile` as canonical folded text. `fold(fold(x)) == fold(x)`.
pub fn to_folded(profile: &Profile, table: &FrameTable) -> String {
    let mut lines: Vec<(String, f64)> = profile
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
            (s, *w)
        })
        .collect();
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::new();
    for (s, w) in lines {
        let _ = writeln!(out, "{s} {}", format_weight(w));
    }
    out
}

/// Frame names from perf or pprof may hold characters folded text cannot carry: `;` (the frame
/// separator) and control characters are written as `\u{..}` escapes, so the output is one
/// record per line and safe to print to a terminal.
fn push_frame(out: &mut String, name: &str) {
    for c in name.chars() {
        if c == ';' || c.is_control() {
            out.push_str(&c.escape_unicode().to_string());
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
