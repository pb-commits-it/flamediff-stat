//! Parsed profiles: interned frame names, stacks and per-run metadata.

use std::collections::HashMap;

use crate::error::Error;
use crate::limits::{Limits, MAX_EXACT_WEIGHT};
use crate::normalize::{NormalizeOptions, normalize_symbol};

/// Interned frame id.
pub type FrameId = u32;

/// Name of the frame used for unsymbolized addresses.
pub const UNKNOWN_FRAME: &str = "[unknown]";

/// Input format of a profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    /// Folded stacks: `root;child;leaf weight` per line.
    Collapsed,
    /// Text output of `perf script`.
    PerfScript,
    /// pprof protobuf, gzip-compressed or raw.
    Pprof,
}

impl Format {
    /// Stable lowercase name used in CLI flags and JSON.
    pub fn name(self) -> &'static str {
        match self {
            Format::Collapsed => "collapsed",
            Format::PerfScript => "perf",
            Format::Pprof => "pprof",
        }
    }
}

/// Shared table of normalized frame names. One table is used for every profile in a comparison
/// so that equal names get equal ids.
#[derive(Debug)]
pub struct FrameTable {
    opts: NormalizeOptions,
    names: Vec<Box<str>>,
    by_name: HashMap<Box<str>, FrameId>,
    by_raw: HashMap<Box<str>, FrameId>,
    by_raw_keep_suffixes: HashMap<Box<str>, FrameId>,
    max_unique: usize,
}

impl FrameTable {
    /// Empty table applying `opts` to every interned raw name.
    pub fn new(opts: NormalizeOptions) -> Self {
        FrameTable {
            opts,
            names: Vec::new(),
            by_name: HashMap::new(),
            by_raw: HashMap::new(),
            by_raw_keep_suffixes: HashMap::new(),
            max_unique: Limits::default().max_unique_frames,
        }
    }

    /// Set the maximum number of distinct normalized names.
    pub fn set_max_unique(&mut self, max: usize) {
        self.max_unique = max;
    }

    /// Normalization applied by this table.
    pub fn options(&self) -> &NormalizeOptions {
        &self.opts
    }

    /// Intern a raw (un-normalized) frame name.
    pub fn intern_raw(&mut self, source: &str, raw: &str) -> Result<FrameId, Error> {
        if let Some(&id) = self.by_raw.get(raw) {
            return Ok(id);
        }
        let norm = normalize_symbol(raw, &self.opts);
        let id = self.intern_normalized(source, &norm)?;
        if self.by_raw.len() < self.max_unique.saturating_mul(2) {
            self.by_raw.insert(raw.into(), id);
        }
        Ok(id)
    }

    /// Intern a raw name with compiler-suffix stripping turned off, for inputs known to come from
    /// a language whose names legitimately end in `.cold` or `.part.1` (Go).
    pub fn intern_raw_keep_suffixes(&mut self, source: &str, raw: &str) -> Result<FrameId, Error> {
        if !self.opts.strip_suffixes {
            return self.intern_raw(source, raw);
        }
        if let Some(&id) = self.by_raw_keep_suffixes.get(raw) {
            return Ok(id);
        }
        let opts = NormalizeOptions {
            strip_suffixes: false,
            ..self.opts
        };
        let norm = normalize_symbol(raw, &opts);
        let id = self.intern_normalized(source, &norm)?;
        if self.by_raw_keep_suffixes.len() < self.max_unique.saturating_mul(2) {
            self.by_raw_keep_suffixes.insert(raw.into(), id);
        }
        Ok(id)
    }

    /// Intern an already normalized name.
    pub fn intern_normalized(&mut self, source: &str, name: &str) -> Result<FrameId, Error> {
        if let Some(&id) = self.by_name.get(name) {
            return Ok(id);
        }
        if self.names.len() >= self.max_unique {
            return Err(Error::limit(
                source,
                "distinct frame names (--max-unique-frames)",
                self.max_unique as u64,
            ));
        }
        let id = FrameId::try_from(self.names.len())
            .map_err(|_| Error::limit(source, "distinct frame names", u64::from(u32::MAX)))?;
        self.names.push(name.into());
        self.by_name.insert(name.into(), id);
        Ok(id)
    }

    /// Normalized name of `id`.
    pub fn name(&self, id: FrameId) -> &str {
        &self.names[id as usize]
    }

    /// Id of a normalized name, if present.
    pub fn lookup(&self, name: &str) -> Option<FrameId> {
        self.by_name.get(name).copied()
    }

    /// Number of distinct names.
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// True when nothing is interned.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// Metadata kept for every run.
#[derive(Clone, Debug)]
pub struct ProfileMeta {
    /// Input name (file path as given).
    pub source: String,
    /// Detected or forced format.
    pub format: Format,
    /// What one unit of weight means, e.g. `samples`, `cycles:u period`, `cpu/nanoseconds`.
    pub unit: String,
    /// Stack records read (lines, perf samples, pprof samples).
    pub records: u64,
    /// Sum of all weights.
    pub total_weight: f64,
    /// Weight of stacks whose leaf frame is unsymbolized.
    pub unknown_weight: f64,
    /// Non-sample lines or records skipped (perf `PERF_RECORD_*`, lost-event notices).
    pub skipped_records: u64,
    /// FNV-1a 64 of the input bytes, used to reject duplicate inputs.
    pub content_hash: u64,
}

/// One run: stacks (root first) with summed weights.
#[derive(Clone, Debug)]
pub struct Profile {
    /// Run metadata.
    pub meta: ProfileMeta,
    /// Root-first frame ids to summed weight.
    pub stacks: HashMap<Box<[FrameId]>, f64>,
}

impl Profile {
    pub(crate) fn new(source: &str, format: Format, unit: String, bytes: &[u8]) -> Self {
        Self::new_with_hash(source, format, unit, fnv1a64(bytes))
    }

    pub(crate) fn new_with_hash(
        source: &str,
        format: Format,
        unit: String,
        content_hash: u64,
    ) -> Self {
        Profile {
            meta: ProfileMeta {
                source: source.to_string(),
                format,
                unit,
                records: 0,
                total_weight: 0.0,
                unknown_weight: 0.0,
                skipped_records: 0,
                content_hash,
            },
            stacks: HashMap::new(),
        }
    }

    /// Build a profile from already interned stacks (root first). Weights must be finite and
    /// non-negative. The content hash covers `source` and the stacks, so two calls differ when
    /// either differs.
    pub fn from_stacks(
        source: &str,
        format: Format,
        unit: &str,
        stacks: &[(Vec<FrameId>, f64)],
    ) -> Result<Profile, Error> {
        let mut key = source.as_bytes().to_vec();
        for (frames, w) in stacks {
            for f in frames {
                key.extend_from_slice(&f.to_le_bytes());
            }
            key.extend_from_slice(&w.to_le_bytes());
        }
        let mut p = Profile::new(source, format, unit.to_string(), &key);
        for (frames, w) in stacks {
            if !w.is_finite() || *w < 0.0 || *w > MAX_EXACT_WEIGHT {
                return Err(Error::parse(
                    source,
                    None,
                    "weight must be finite and non-negative",
                ));
            }
            p.add(frames, *w, None, None)?;
        }
        Ok(p)
    }

    /// Add one stack record. `weight` must already be validated as finite and non-negative.
    pub(crate) fn add(
        &mut self,
        frames: &[FrameId],
        weight: f64,
        unknown: Option<FrameId>,
        line: Option<u64>,
    ) -> Result<(), Error> {
        self.meta.records += 1;
        if weight == 0.0 || frames.is_empty() {
            return Ok(());
        }
        if weight > MAX_EXACT_WEIGHT - self.meta.total_weight {
            return Err(Error::parse(
                &self.meta.source,
                line,
                "total weight exceeds 2^53 and cannot be summed exactly",
            ));
        }
        self.meta.total_weight += weight;
        if unknown.is_some() && frames.last().copied() == unknown {
            self.meta.unknown_weight += weight;
        }
        *self.stacks.entry(frames.into()).or_insert(0.0) += weight;
        Ok(())
    }
}

/// Streaming FNV-1a 64-bit hasher. Stable across platforms and versions.
#[derive(Clone, Copy, Debug)]
pub struct Fnv1a64(u64);

impl Fnv1a64 {
    /// Start a new FNV-1a 64-bit hash.
    pub fn new() -> Self {
        Fnv1a64(0xcbf2_9ce4_8422_2325)
    }

    /// Feed `bytes` into the hash state.
    pub fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    /// Finalize and return the 64-bit hash value.
    pub fn finish(self) -> u64 {
        self.0
    }
}

impl Default for Fnv1a64 {
    fn default() -> Self {
        Self::new()
    }
}

/// FNV-1a, 64-bit. Stable across platforms and versions; used for content and path hashing.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = Fnv1a64::new();
    h.update(bytes);
    h.finish()
}
