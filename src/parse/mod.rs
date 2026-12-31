//! Input formats. [`crate::parse_profile`] and [`crate::parse_profile_reader`] are the entry
//! points.

pub(crate) mod collapsed;
pub mod perf;
pub mod pprof;

use std::io::{BufRead, BufReader, Cursor, Read};

use crate::Format;
use crate::error::Error;
use crate::profile::Fnv1a64;

/// Maximum bytes peeked for format auto-detection.
const DETECT_PEEK_BYTES: usize = 64 * 1024;

/// Guess the format of `bytes`: gzip or binary data is pprof; text with indented frame lines in its
/// first 64 records is `perf script`; other text is folded stacks.
pub fn detect_format(bytes: &[u8]) -> Format {
    if pprof::is_gzip(bytes) {
        return Format::Pprof;
    }
    let head = &bytes[..bytes.len().min(DETECT_PEEK_BYTES)];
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

/// Streaming line reader enforcing per-input and per-line byte caps while hashing every raw byte.
pub(crate) struct BoundedLineReader<'a, R: BufRead> {
    reader: R,
    source: &'a str,
    max_input_bytes: u64,
    max_line_bytes: usize,
    bytes_read: u64,
    hasher: Fnv1a64,
    eof: bool,
}

impl<'a, R: BufRead> BoundedLineReader<'a, R> {
    pub(crate) fn new(
        reader: R,
        source: &'a str,
        max_input_bytes: u64,
        max_line_bytes: usize,
    ) -> Self {
        BoundedLineReader {
            reader,
            source,
            max_input_bytes,
            max_line_bytes,
            bytes_read: 0,
            hasher: Fnv1a64::new(),
            eof: false,
        }
    }

    /// Read the next line (excluding the trailing `\n`, retaining `\r` if present) into `buf`.
    /// Returns `Ok(true)` if a line was read or `Ok(false)` at EOF.
    pub(crate) fn read_line(&mut self, buf: &mut Vec<u8>) -> Result<bool, Error> {
        buf.clear();
        if self.eof {
            return Ok(false);
        }
        let mut any = false;
        loop {
            let chunk = match self.reader.fill_buf() {
                Ok(c) => c,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    return Err(Error::Io {
                        source_name: self.source.to_string(),
                        error,
                    });
                }
            };
            if chunk.is_empty() {
                self.eof = true;
                return Ok(any);
            }
            any = true;
            let nl_pos = chunk.iter().position(|&b| b == b'\n');
            let take_raw = match nl_pos {
                Some(p) => p + 1,
                None => chunk.len(),
            };
            let content_len = nl_pos.unwrap_or(chunk.len());
            let rem_in = self.max_input_bytes.saturating_sub(self.bytes_read);
            let rem_line = self.max_line_bytes.saturating_sub(buf.len()) as u64;
            let raw_len = take_raw as u64;
            let content_len_u64 = content_len as u64;

            if content_len_u64 > rem_line && rem_line < rem_in {
                return Err(Error::limit(
                    self.source,
                    "line bytes (--max-line-bytes)",
                    self.max_line_bytes as u64,
                ));
            }
            if raw_len > rem_in {
                return Err(Error::limit(
                    self.source,
                    "input bytes (--max-input-bytes)",
                    self.max_input_bytes,
                ));
            }
            if content_len_u64 > rem_line {
                return Err(Error::limit(
                    self.source,
                    "line bytes (--max-line-bytes)",
                    self.max_line_bytes as u64,
                ));
            }

            self.hasher.update(&chunk[..take_raw]);
            self.bytes_read += raw_len;
            buf.extend_from_slice(&chunk[..content_len]);
            self.reader.consume(take_raw);
            if nl_pos.is_some() {
                return Ok(true);
            }
        }
    }

    /// Finish hashing all bytes read so far.
    pub(crate) fn finish_hash(self) -> u64 {
        self.hasher.finish()
    }
}

/// Streaming reader that hashes raw bytes through [`Fnv1a64`] while enforcing `max_input_bytes`.
pub(crate) struct HashingTakeReader<R: Read> {
    inner: R,
    max_bytes: u64,
    bytes_read: u64,
    hasher: Fnv1a64,
    exceeded: bool,
    io_error: Option<std::io::Error>,
}

impl<R: Read> HashingTakeReader<R> {
    pub(crate) fn new(inner: R, max_bytes: u64) -> Self {
        HashingTakeReader {
            inner,
            max_bytes,
            bytes_read: 0,
            hasher: Fnv1a64::new(),
            exceeded: false,
            io_error: None,
        }
    }

    pub(crate) fn exceeded(&self) -> bool {
        self.exceeded
    }

    pub(crate) fn take_io_error(&mut self) -> Option<std::io::Error> {
        self.io_error.take()
    }

    pub(crate) fn finish(self) -> u64 {
        self.hasher.finish()
    }
}

impl<R: Read> Read for HashingTakeReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.exceeded {
            return Err(std::io::Error::other("input byte limit exceeded"));
        }
        let allow_u64 = self
            .max_bytes
            .saturating_add(1)
            .saturating_sub(self.bytes_read);
        if allow_u64 == 0 {
            self.exceeded = true;
            return Err(std::io::Error::other("input byte limit exceeded"));
        }
        let allow = buf.len().min(allow_u64.min(usize::MAX as u64) as usize);
        match self.inner.read(&mut buf[..allow]) {
            Ok(n) => {
                self.bytes_read = self.bytes_read.saturating_add(n as u64);
                if self.bytes_read > self.max_bytes {
                    self.exceeded = true;
                    return Err(std::io::Error::other("input byte limit exceeded"));
                }
                self.hasher.update(&buf[..n]);
                Ok(n)
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Err(e),
            Err(e) => {
                let msg = e.to_string();
                let kind = e.kind();
                self.io_error = Some(e);
                Err(std::io::Error::new(kind, msg))
            }
        }
    }
}

/// Accumulates up to 64 KiB from an arbitrary [`Read`] stream for format auto-detection, then
/// replays those exact bytes ahead of the remaining stream.
pub(crate) struct PeekReader<R: Read> {
    peeked: Vec<u8>,
    inner: R,
}

impl<R: Read> PeekReader<R> {
    pub(crate) fn new(source: &str, mut inner: R, max_input_bytes: u64) -> Result<Self, Error> {
        let target = DETECT_PEEK_BYTES
            .min(max_input_bytes.saturating_add(1).min(usize::MAX as u64) as usize);
        let mut peeked = Vec::with_capacity(target.min(8 * 1024));
        let mut tmp = [0u8; 8 * 1024];
        while peeked.len() < target {
            let want = (target - peeked.len()).min(tmp.len());
            match inner.read(&mut tmp[..want]) {
                Ok(0) => break,
                Ok(n) => peeked.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    return Err(Error::Io {
                        source_name: source.to_string(),
                        error,
                    });
                }
            }
        }
        if peeked.len() as u64 > max_input_bytes {
            return Err(Error::limit(
                source,
                "input bytes (--max-input-bytes)",
                max_input_bytes,
            ));
        }
        Ok(PeekReader { peeked, inner })
    }

    pub(crate) fn detect(&self) -> Format {
        detect_format(&self.peeked)
    }

    pub(crate) fn into_buf_reader(self) -> BufReader<std::io::Chain<Cursor<Vec<u8>>, R>> {
        BufReader::new(Cursor::new(self.peeked).chain(self.inner))
    }
}
