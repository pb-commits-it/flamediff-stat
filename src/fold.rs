//! Canonical folded output: one line per distinct stack, sorted, zero weights dropped.

use std::fmt::Write as _;

use crate::profile::{FrameTable, Profile};

/// Render `profile` as canonical folded text: one line per distinct stack, sorted, zero weights
/// dropped; `fold(fold(x)) == fold(x)`.
///
/// Folded text cannot carry `;` inside a frame name (it is the separator) or control
/// characters, which perf and pprof names may contain (Go generic shapes hold `;`). They are
/// written as `⁏` (U+204F) and as the matching Control Pictures character (U+2400 to U+2421),
/// and the output then starts with [`ESCAPE_HEADER`].
/// To keep that encoding one-to-one, a name that already contains one of those characters, or a
/// C1 control character, is rejected with [`crate::Error::Input`].
pub fn to_folded(profile: &Profile, table: &FrameTable) -> Result<String, crate::Error> {
    let mut encoded: std::collections::HashMap<crate::FrameId, String> =
        std::collections::HashMap::new();
    let mut lines: Vec<(String, f64)> = Vec::with_capacity(profile.stacks.len());
    let mut escaped = false;
    for (frames, w) in &profile.stacks {
        if *w <= 0.0 {
            continue;
        }
        let mut s = String::new();
        for (i, f) in frames.iter().enumerate() {
            if i > 0 {
                s.push(';');
            }
            if let Some(e) = encoded.get(f) {
                s.push_str(e);
            } else {
                let name = table.name(*f);
                let e = encode_frame(name)?;
                escaped |= e != name;
                s.push_str(&e);
                encoded.insert(*f, e);
            }
        }
        lines.push((s, *w));
    }
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::new();
    if escaped {
        out.push_str(ESCAPE_HEADER);
        out.push('\n');
    }
    for (s, w) in lines {
        let _ = writeln!(out, "{s} {}", format_weight(w));
    }
    Ok(out)
}

/// First line of folded output whose frame names needed escaping. Only files that start with it
/// have their escapes decoded, so ordinary folded files keep `⁏` and Control Pictures literally.
pub const ESCAPE_HEADER: &str =
    "# flamediff-stat folded v1: U+204F is ';', U+2400-U+2421 are control characters";

/// Inverse of the escaping in [`to_folded`].
pub fn decode_frame(name: &str) -> std::borrow::Cow<'_, str> {
    if !name
        .chars()
        .any(|c| c == '\u{204F}' || ('\u{2400}'..='\u{2421}').contains(&c))
    {
        return std::borrow::Cow::Borrowed(name);
    }
    std::borrow::Cow::Owned(
        name.chars()
            .map(|c| match c {
                '\u{204F}' => ';',
                '\u{2421}' => '\u{7F}',
                c if ('\u{2400}'..='\u{241F}').contains(&c) => {
                    char::from_u32(c as u32 - 0x2400).unwrap_or(c)
                }
                c => c,
            })
            .collect(),
    )
}

fn encode_frame(name: &str) -> Result<String, crate::Error> {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        let u = c as u32;
        if c == '\u{204F}' || (0x2400..=0x2421).contains(&u) || (0x80..=0x9F).contains(&u) {
            return Err(crate::Error::Input(format!(
                "frame name {:?} contains U+{u:04X}, which folded output uses to escape `;` and control characters; use --json instead",
                crate::report::sanitize(name)
            )));
        }
        match c {
            ';' => out.push('\u{204F}'),
            '\u{7F}' => out.push('\u{2421}'),
            _ if u < 0x20 => out.push(char::from_u32(0x2400 + u).unwrap_or('\u{FFFD}')),
            c => out.push(c),
        }
    }
    Ok(out)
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
