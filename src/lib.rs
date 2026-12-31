//! flamediff-stat: statistical differential flame graphs.
//!
//! Parse N baseline and N candidate profiles (folded stacks, `perf script`, pprof), normalize
//! symbols so frames align across builds, and test every call path for a change beyond
//! run-to-run noise.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod compare;
pub mod error;
pub mod fold;
pub mod limits;
pub mod multi;
pub mod normalize;
pub mod parse;
pub mod profile;
pub mod report;
pub mod sarif;
pub mod stats;
pub mod svg;
pub mod tree;

pub use compare::{CompareOptions, Comparison, Metric, Verdict, compare};
pub use error::Error;
pub use limits::Limits;
pub use multi::{
    AttributionTree, ChannelResult, CrossMetricEntry, CrossMetricPath, MetricChannel, MetricKind,
    MultiCompareOptions, MultiComparison, PathAttribution, TradeoffKind, compare_multi,
};
pub use profile::{Fnv1a64, Format, FrameId, FrameTable, Profile, ProfileMeta};

/// Options for [`parse_profile`].
#[derive(Clone, Debug, Default)]
pub struct ParseOptions {
    /// Resource bounds.
    pub limits: Limits,
    /// Unit label for folded inputs (default `samples`).
    pub unit: Option<String>,
    /// `perf script` options.
    pub perf: parse::perf::PerfOptions,
    /// pprof options.
    pub pprof: parse::pprof::PprofOptions,
}

/// Parse one profile. `format = None` auto-detects.
pub fn parse_profile(
    source: &str,
    bytes: &[u8],
    format: Option<Format>,
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Profile, Error> {
    if bytes.len() as u64 > opts.limits.max_input_bytes {
        return Err(Error::limit(
            source,
            "input bytes (--max-input-bytes)",
            opts.limits.max_input_bytes,
        ));
    }
    let format = format.unwrap_or_else(|| detect_format(bytes));
    match format {
        Format::Collapsed => parse::collapsed::parse(source, bytes, opts, table),
        Format::PerfScript => parse::perf::parse(source, bytes, opts, table),
        Format::Pprof => parse::pprof::parse(source, bytes, opts, table),
    }
}

/// Parse one profile from a buffered stream. `format = None` auto-detects from up to the first
/// 64 KiB of the stream.
///
/// Memory bounds per format:
/// - `collapsed` and `perf script`: `O(max_line_bytes + profile)` (no whole-file buffer).
/// - gzipped `pprof`: `O(max_decompressed_bytes + profile)` (compressed bytes stream directly into
///   `MultiGzDecoder` without a duplicate copy).
/// - raw `pprof`: `O(max_input_bytes + profile)`.
pub fn parse_profile_reader<R: std::io::BufRead>(
    source: &str,
    reader: R,
    format: Option<Format>,
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Profile, Error> {
    match format {
        Some(Format::Collapsed) => parse::collapsed::parse_reader(source, reader, opts, table),
        Some(Format::PerfScript) => parse::perf::parse_reader(source, reader, opts, table),
        Some(Format::Pprof) => parse::pprof::parse_reader(source, reader, opts, table),
        None => {
            let peek = parse::PeekReader::new(source, reader, opts.limits.max_input_bytes)?;
            let detected = peek.detect();
            let replay = peek.into_buf_reader();
            match detected {
                Format::Collapsed => parse::collapsed::parse_reader(source, replay, opts, table),
                Format::PerfScript => parse::perf::parse_reader(source, replay, opts, table),
                Format::Pprof => parse::pprof::parse_reader(source, replay, opts, table),
            }
        }
    }
}

pub use parse::detect_format;
