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
                s.push_str(table.name(*f));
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

/// Integers print without a fraction; other values use the shortest exact representation.
pub fn format_weight(w: f64) -> String {
    if w.fract() == 0.0 && w.abs() < 9_007_199_254_740_992.0 {
        format!("{}", w as i64)
    } else {
        format!("{w}")
    }
}

/// Sum several profiles into one (same frame table).
pub fn merge(profiles: &[Profile]) -> Option<Profile> {
    let mut iter = profiles.iter();
    let mut out = iter.next()?.clone();
    for p in iter {
        out.meta.records += p.meta.records;
        out.meta.total_weight += p.meta.total_weight;
        out.meta.unknown_weight += p.meta.unknown_weight;
        out.meta.skipped_records += p.meta.skipped_records;
        for (k, w) in &p.stacks {
            *out.stacks.entry(k.clone()).or_insert(0.0) += *w;
        }
    }
    Some(out)
}
