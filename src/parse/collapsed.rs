//! Folded ("collapsed") stacks, as written by `stackcollapse-*.pl`, inferno and py-spy `--format raw`.
//!
//! Contract: one record per line, `frame;frame;...;leaf<space or tab>weight`. The weight is the last
//! whitespace-separated token and must be a plain non-negative decimal (`12`, `0.5`; no sign,
//! exponent, `nan` or `inf`) no larger than 2^53. Frames may contain spaces but not be empty.
//! `#` comment lines and blank lines are skipped, `\r\n` is accepted, duplicate stacks are summed.
//! In files that start with [`crate::fold::ESCAPE_HEADER`] (written by `flamediff-stat fold`
//! when a name needed escaping), `⁏` (U+204F) and Control Pictures (U+2400 to U+2421) are read
//! back as `;` and control characters, so folded output round-trips; elsewhere they are literal.
//! A line with an empty stack (` 3`, written by py-spy for samples outside Python code) counts as
//! one `[unknown]` frame.

use std::io::{BufRead, Cursor};

use crate::error::Error;
use crate::limits::MAX_EXACT_WEIGHT;
use crate::parse::BoundedLineReader;
use crate::profile::{FrameTable, Profile, UNKNOWN_FRAME};
use crate::{Format, ParseOptions};

pub(crate) fn parse(
    source: &str,
    bytes: &[u8],
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Profile, Error> {
    parse_reader(source, Cursor::new(bytes), opts, table)
}

pub(crate) fn parse_reader<R: BufRead>(
    source: &str,
    reader: R,
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Profile, Error> {
    let unit = opts.unit.clone().unwrap_or_else(|| "samples".to_string());
    let mut profile = Profile::new_with_hash(source, Format::Collapsed, unit, 0);
    let unknown = table.intern_normalized(source, UNKNOWN_FRAME)?;
    let mut frames = Vec::new();
    let mut escaped = false;
    let mut line_reader = BoundedLineReader::new(
        reader,
        source,
        opts.limits.max_input_bytes,
        opts.limits.max_line_bytes,
    );
    let mut raw_buf = Vec::new();
    let mut line_no = 0u64;
    while line_reader.read_line(&mut raw_buf)? {
        line_no += 1;
        if line_no == 1 {
            escaped = raw_buf.starts_with(crate::fold::ESCAPE_HEADER.as_bytes());
        }
        let raw_line = raw_buf.strip_suffix(b"\r").unwrap_or(&raw_buf);
        let line = std::str::from_utf8(raw_line)
            .map_err(|_| Error::parse(source, Some(line_no), "invalid UTF-8"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let line = line.trim_end();
        let split = line
            .rfind([' ', '\t'])
            .ok_or_else(|| Error::parse(source, Some(line_no), "missing weight"))?;
        let stack = line[..split].trim_end_matches([' ', '\t']);
        let weight =
            parse_weight(&line[split + 1..]).map_err(|m| Error::parse(source, Some(line_no), m))?;
        frames.clear();
        if stack.is_empty() {
            // py-spy writes samples taken outside any Python frame as ` <weight>`.
            profile.add(&[unknown], weight, Some(unknown), Some(line_no))?;
            continue;
        }
        for frame in stack.split(';') {
            if frame.is_empty() {
                return Err(Error::parse(source, Some(line_no), "empty frame name"));
            }
            if frames.len() >= opts.limits.max_stack_depth {
                return Err(Error::limit(
                    source,
                    "stack depth (--max-stack-depth)",
                    opts.limits.max_stack_depth as u64,
                ));
            }
            if escaped {
                frames.push(table.intern_raw(source, &crate::fold::decode_frame(frame))?);
            } else {
                frames.push(table.intern_raw(source, frame)?);
            }
        }
        profile.add(&frames, weight, Some(unknown), Some(line_no))?;
    }
    profile.meta.content_hash = line_reader.finish_hash();
    Ok(profile)
}

/// Plain non-negative decimal, at most 2^53.
pub(crate) fn parse_weight(tok: &str) -> Result<f64, String> {
    let (int, frac) = match tok.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (tok, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(int) || frac.is_some_and(|f| !digits(f)) {
        return Err(format!(
            "weight {:?} is not a non-negative decimal number",
            crate::report::sanitize(tok)
        ));
    }
    let too_big = || format!("weight {tok} exceeds 2^53");
    if frac.is_none() {
        let v: u64 = int.parse().map_err(|_| too_big())?;
        if v > 1 << 53 {
            return Err(too_big());
        }
        return Ok(v as f64);
    }
    // integer part checked before any floating-point rounding
    let int_part: u64 = int.parse().map_err(|_| too_big())?;
    if int_part > 1 << 53
        || (int_part == 1 << 53 && frac.is_some_and(|f| f.bytes().any(|b| b != b'0')))
    {
        return Err(too_big());
    }
    let v: f64 = tok.parse().map_err(|_| too_big())?;
    if !v.is_finite() || v > MAX_EXACT_WEIGHT {
        return Err(too_big());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::parse_weight;

    #[test]
    fn weights() {
        assert_eq!(parse_weight("0").unwrap(), 0.0);
        assert_eq!(parse_weight("007").unwrap(), 7.0);
        assert_eq!(parse_weight("2.50").unwrap(), 2.5);
        assert_eq!(
            parse_weight("9007199254740992").unwrap(),
            9_007_199_254_740_992.0
        );
        for bad in [
            "",
            ".5",
            "5.",
            "-1",
            "+1",
            "1e3",
            "nan",
            "inf",
            "1.2.3",
            "9007199254740993",
        ] {
            assert!(parse_weight(bad).is_err(), "{bad}");
        }
    }
}
