//! Input formats. [`crate::parse_profile`] is the entry point.

pub(crate) mod collapsed;
pub mod perf;
pub mod pprof;

use crate::Format;

/// Guess the format of `bytes`: gzip or binary data is pprof; text with indented frame lines in its
/// first 64 records is `perf script`; other text is folded stacks.
pub fn detect_format(bytes: &[u8]) -> Format {
    if pprof::is_gzip(bytes) {
        return Format::Pprof;
    }
    let head = &bytes[..bytes.len().min(64 * 1024)];
    if head
        .iter()
        .any(|&b| b < 0x09 || (0x0e..0x20).contains(&b) || b == 0x0b || b == 0x0c || b == 0x7f)
    {
        return Format::Pprof;
    }
    let text = match std::str::from_utf8(head) {
        Ok(t) => t,
        Err(e) if e.valid_up_to() + 4 >= head.len() => {
            // Cut in the middle of a character at the 64 KiB boundary.
            std::str::from_utf8(&head[..e.valid_up_to()]).unwrap_or("")
        }
        Err(_) => return Format::Pprof,
    };
    // perf frame lines are indented; folded text has no indented lines except py-spy's
    // empty-stack records (` 12`), which are a bare number.
    let is_number = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let perf_frame = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .take(64)
        .any(|l| l.starts_with([' ', '\t']) && !is_number(l.trim()));
    if perf_frame {
        Format::PerfScript
    } else {
        Format::Collapsed
    }
}
