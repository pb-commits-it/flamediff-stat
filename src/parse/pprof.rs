//! pprof `profile.proto`, gzip-compressed or raw.
//!
//! A small hand-written protobuf reader (no code generation). Conformance rules:
//! varints are at most 10 bytes; lengths are bounds-checked; wire types 0, 1, 2 and 5 are
//! understood and unknown fields of those types are skipped; groups (3, 4) are rejected; repeated
//! integers are accepted packed and unpacked, fields in any order. `string_table[0]` must be `""`,
//! string indices are checked; function and location ids must be unique and non-zero and every
//! reference must resolve; every sample has exactly one value per `sample_type`; negative values
//! are rejected. The sample type is `default_sample_type` if set, else the last one (pprof's
//! convention), unless chosen by name or index. Values are used as stored (never re-multiplied by
//! the period). A location's lines are innermost-first (`profile.proto`), so frames are emitted
//! caller to callee. Locations without lines become `[unknown]`. Labels are aggregated away.
//! Profiles whose functions come from `.go` files keep compiler-like suffixes, because Go names
//! such as `main.cold` are real functions.
//!
//! gzip: concatenated members are accepted, CRC and length are verified, truncation or trailing
//! bytes that are not a gzip member are errors, and output is capped by
//! [`crate::Limits::max_decompressed_bytes`].

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use crate::error::Error;
use crate::limits::Limits;
use crate::parse::HashingTakeReader;
use crate::profile::{FrameId, FrameTable, Profile, UNKNOWN_FRAME};
use crate::{Format, ParseOptions};

/// Which pprof sample type to use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SampleTypeSelect {
    /// `default_sample_type`, else the last sample type.
    #[default]
    Default,
    /// By position in `sample_type`.
    Index(usize),
    /// By `type` name, e.g. `cpu` or `samples`.
    Name(String),
}

/// Options specific to pprof input.
#[derive(Clone, Debug, Default)]
pub struct PprofOptions {
    /// Sample type selection.
    pub sample_type: SampleTypeSelect,
}

pub(crate) fn is_gzip(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b
}

fn read_payload_and_hash<R: Read>(
    source: &str,
    mut reader: R,
    max_input_bytes: u64,
    max_decompressed_bytes: u64,
) -> Result<(Vec<u8>, u64), Error> {
    let mut head = [0u8; 2];
    let mut head_len = 0usize;
    while head_len < 2 {
        match reader.read(&mut head[head_len..]) {
            Ok(0) => break,
            Ok(n) => head_len += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(Error::Io {
                    source_name: source.to_string(),
                    error,
                });
            }
        }
    }
    if head_len as u64 > max_input_bytes {
        return Err(Error::limit(
            source,
            "input bytes (--max-input-bytes)",
            max_input_bytes,
        ));
    }
    let chained = Cursor::new(head[..head_len].to_vec()).chain(reader);
    let mut hashing = HashingTakeReader::new(chained, max_input_bytes);
    let mut out = Vec::new();
    if is_gzip(&head[..head_len]) {
        let cap = max_decompressed_bytes;
        let res = flate2::read::MultiGzDecoder::new(&mut hashing)
            .take(cap.saturating_add(1))
            .read_to_end(&mut out);
        if hashing.exceeded() {
            return Err(Error::limit(
                source,
                "input bytes (--max-input-bytes)",
                max_input_bytes,
            ));
        }
        if let Some(error) = hashing.take_io_error() {
            return Err(Error::Io {
                source_name: source.to_string(),
                error,
            });
        }
        res.map_err(|e| Error::parse(source, None, format!("gzip: {e}")))?;
        if out.len() as u64 > cap {
            return Err(Error::limit(
                source,
                "decompressed bytes (--max-decompressed-bytes)",
                cap,
            ));
        }
    } else {
        let res = hashing.read_to_end(&mut out);
        if hashing.exceeded() {
            return Err(Error::limit(
                source,
                "input bytes (--max-input-bytes)",
                max_input_bytes,
            ));
        }
        if let Some(error) = hashing.take_io_error() {
            return Err(Error::Io {
                source_name: source.to_string(),
                error,
            });
        }
        res.map_err(|error| Error::Io {
            source_name: source.to_string(),
            error,
        })?;
    }
    Ok((out, hashing.finish()))
}

struct Reader<'a, 's> {
    buf: &'a [u8],
    pos: usize,
    source: &'s str,
}

impl<'a, 's> Reader<'a, 's> {
    fn new(buf: &'a [u8], source: &'s str) -> Self {
        Reader {
            buf,
            pos: 0,
            source,
        }
    }

    fn err(&self, msg: &str) -> Error {
        Error::parse(
            self.source,
            None,
            format!("protobuf: {msg} at byte {}", self.pos),
        )
    }

    fn done(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn varint(&mut self) -> Result<u64, Error> {
        let mut v: u64 = 0;
        for i in 0..10 {
            let Some(&b) = self.buf.get(self.pos) else {
                return Err(self.err("truncated varint"));
            };
            self.pos += 1;
            if i == 9 && b > 1 {
                return Err(self.err("varint overflows 64 bits"));
            }
            v |= u64::from(b & 0x7f) << (7 * i);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(self.err("varint longer than 10 bytes"))
    }

    fn key(&mut self) -> Result<(u64, u8), Error> {
        let k = self.varint()?;
        let field = k >> 3;
        if field == 0 {
            return Err(self.err("field number 0"));
        }
        Ok((field, (k & 7) as u8))
    }

    fn bytes(&mut self) -> Result<&'a [u8], Error> {
        let len = self.varint()?;
        let end = usize::try_from(len)
            .ok()
            .and_then(|l| self.pos.checked_add(l))
            .filter(|&e| e <= self.buf.len())
            .ok_or_else(|| self.err("length exceeds message"))?;
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn fixed(&mut self, n: usize) -> Result<(), Error> {
        if self.buf.len() - self.pos < n {
            return Err(self.err("truncated fixed-width field"));
        }
        self.pos += n;
        Ok(())
    }

    fn skip(&mut self, wt: u8) -> Result<(), Error> {
        match wt {
            0 => self.varint().map(|_| ()),
            1 => self.fixed(8),
            2 => self.bytes().map(|_| ()),
            5 => self.fixed(4),
            _ => Err(self.err(&format!("unsupported wire type {wt}"))),
        }
    }

    /// One value or a packed run of values for a repeated integer field.
    fn repeated(&mut self, wt: u8, out: &mut Vec<u64>, max_len: usize) -> Result<(), Error> {
        let full = |source: &str| {
            Error::limit(
                source,
                "repeated field length (--max-stack-depth)",
                max_len as u64,
            )
        };
        match wt {
            0 => {
                if out.len() >= max_len {
                    return Err(full(self.source));
                }
                out.push(self.varint()?);
            }
            2 => {
                let data = self.bytes()?;
                let mut r = Reader::new(data, self.source);
                while !r.done() {
                    if out.len() >= max_len {
                        return Err(full(self.source));
                    }
                    out.push(r.varint()?);
                }
            }
            _ => return Err(self.err("repeated integer with unexpected wire type")),
        }
        Ok(())
    }

    fn int(&mut self, wt: u8) -> Result<u64, Error> {
        if wt != 0 {
            return Err(self.err("integer field with unexpected wire type"));
        }
        self.varint()
    }
}

struct RawSample {
    locations: Vec<u64>,
    values: Vec<u64>,
}

struct RawLocation {
    /// (function id, line) innermost first.
    lines: Vec<u64>,
}

struct RawFunction {
    name: u64,
    system_name: u64,
    filename: u64,
}

fn signed(v: u64) -> i64 {
    v as i64
}

pub(crate) fn parse(
    source: &str,
    bytes: &[u8],
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Profile, Error> {
    parse_reader(source, Cursor::new(bytes), opts, table)
}

/// List `(type, unit)` names of every `sample_type` in a raw or gzipped pprof payload.
pub fn sample_type_names(
    source: &str,
    bytes: &[u8],
    limits: &Limits,
) -> Result<Vec<(String, String)>, Error> {
    let (data, _) = read_payload_and_hash(
        source,
        Cursor::new(bytes),
        limits.max_input_bytes,
        limits.max_decompressed_bytes,
    )?;
    let decoded = decode_raw_profile(source, &data, limits)?;
    let mut out = Vec::with_capacity(decoded.sample_types.len());
    for &(ty, unit) in &decoded.sample_types {
        out.push((
            decoded.string(source, ty)?.to_string(),
            decoded.string(source, unit)?.to_string(),
        ));
    }
    Ok(out)
}

/// Parse multiple sample types from a pprof byte slice in a single bounded protobuf decode.
/// When `select` is empty, every sample type present in the profile is extracted.
pub fn parse_multi(
    source: &str,
    bytes: &[u8],
    select: &[SampleTypeSelect],
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Vec<(String, Profile)>, Error> {
    parse_multi_reader(source, Cursor::new(bytes), select, opts, table)
}

/// Stream-parse multiple sample types from a pprof reader in a single bounded protobuf decode.
/// When `select` is empty, every sample type present in the profile is extracted.
pub fn parse_multi_reader<R: Read>(
    source: &str,
    reader: R,
    select: &[SampleTypeSelect],
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Vec<(String, Profile)>, Error> {
    let (data, content_hash) = read_payload_and_hash(
        source,
        reader,
        opts.limits.max_input_bytes,
        opts.limits.max_decompressed_bytes,
    )?;
    decode_protobuf_multi(source, &data, content_hash, select, opts, table)
}

/// Stream-parse a raw or gzipped pprof protobuf profile from `reader` with bounded memory.
///
/// Gzipped streams are decompressed directly through [`flate2::read::MultiGzDecoder`] without
/// buffering a separate compressed copy; the decoded protobuf payload is bounded by
/// `max_decompressed_bytes` (gzip) or `max_input_bytes` (raw).
pub fn parse_reader<R: Read>(
    source: &str,
    reader: R,
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Profile, Error> {
    let (data, content_hash) = read_payload_and_hash(
        source,
        reader,
        opts.limits.max_input_bytes,
        opts.limits.max_decompressed_bytes,
    )?;
    let mut profiles = decode_protobuf_multi(
        source,
        &data,
        content_hash,
        std::slice::from_ref(&opts.pprof.sample_type),
        opts,
        table,
    )?;
    Ok(profiles.remove(0).1)
}

struct DecodedPprof<'a> {
    sample_types: Vec<(u64, u64)>,
    samples: Vec<RawSample>,
    locations: HashMap<u64, RawLocation>,
    functions: HashMap<u64, RawFunction>,
    strings: Vec<&'a [u8]>,
    default_sample_type: u64,
}

impl<'a> DecodedPprof<'a> {
    fn string(&self, source: &str, idx: u64) -> Result<&'a str, Error> {
        let s = usize::try_from(idx)
            .ok()
            .and_then(|i| self.strings.get(i))
            .ok_or_else(|| {
                Error::parse(source, None, format!("string index {idx} out of range"))
            })?;
        std::str::from_utf8(s).map_err(|_| Error::parse(source, None, "string is not UTF-8"))
    }
}

fn decode_raw_profile<'a>(
    source: &str,
    data: &'a [u8],
    limits: &Limits,
) -> Result<DecodedPprof<'a>, Error> {
    if data.is_empty() {
        return Err(Error::parse(source, None, "profile has no sample_type"));
    }
    let max_rep = limits.max_stack_depth;
    let mut sample_types: Vec<(u64, u64)> = Vec::new();
    let mut samples: Vec<RawSample> = Vec::new();
    let mut locations: HashMap<u64, RawLocation> = HashMap::new();
    let mut functions: HashMap<u64, RawFunction> = HashMap::new();
    let mut strings: Vec<&'a [u8]> = Vec::new();
    let mut default_sample_type: u64 = 0;

    // Every decoded element (sample, value, location id, line, function, string, type) counts
    // against one budget, checked before it is stored.
    let max_elements = limits.max_pprof_elements;
    let mut elements: u64 = 0;
    let mut count = |n: u64| -> Result<(), Error> {
        elements = elements.saturating_add(n);
        if elements > max_elements {
            return Err(Error::limit(
                source,
                "decoded pprof elements (--max-pprof-elements)",
                max_elements,
            ));
        }
        Ok(())
    };
    let mut r = Reader::new(data, source);
    while !r.done() {
        let (field, wt) = r.key()?;
        match (field, wt) {
            (1, 2) => {
                let mut m = Reader::new(r.bytes()?, source);
                let (mut ty, mut unit) = (0, 0);
                while !m.done() {
                    let (f, w) = m.key()?;
                    match f {
                        1 => ty = m.int(w)?,
                        2 => unit = m.int(w)?,
                        _ => m.skip(w)?,
                    }
                }
                count(1)?;
                sample_types.push((ty, unit));
            }
            (2, 2) => {
                let mut m = Reader::new(r.bytes()?, source);
                let mut s = RawSample {
                    locations: Vec::new(),
                    values: Vec::new(),
                };
                while !m.done() {
                    let (f, w) = m.key()?;
                    match f {
                        1 => m.repeated(w, &mut s.locations, max_rep)?,
                        2 => m.repeated(w, &mut s.values, max_rep)?,
                        _ => m.skip(w)?,
                    }
                }
                count(1 + s.locations.len() as u64 + s.values.len() as u64)?;
                samples.push(s);
            }
            (4, 2) => {
                let mut m = Reader::new(r.bytes()?, source);
                let mut id = 0;
                let mut lines = Vec::new();
                while !m.done() {
                    let (f, w) = m.key()?;
                    match (f, w) {
                        (1, _) => id = m.int(w)?,
                        (4, 2) => {
                            let mut l = Reader::new(m.bytes()?, source);
                            let mut func = 0;
                            while !l.done() {
                                let (lf, lw) = l.key()?;
                                match lf {
                                    1 => func = l.int(lw)?,
                                    _ => l.skip(lw)?,
                                }
                            }
                            lines.push(func);
                            if lines.len() > max_rep {
                                return Err(Error::limit(
                                    source,
                                    "inlined lines per location (--max-stack-depth)",
                                    max_rep as u64,
                                ));
                            }
                        }
                        (4, _) => return Err(m.err("location.line with unexpected wire type")),
                        _ => m.skip(w)?,
                    }
                }
                if id == 0 {
                    return Err(r.err("location id 0"));
                }
                count(1 + lines.len() as u64)?;
                if locations.insert(id, RawLocation { lines }).is_some() {
                    return Err(r.err(&format!("duplicate location id {id}")));
                }
            }
            (5, 2) => {
                let mut m = Reader::new(r.bytes()?, source);
                let (mut id, mut name, mut system_name, mut filename) = (0, 0, 0, 0);
                while !m.done() {
                    let (f, w) = m.key()?;
                    match f {
                        1 => id = m.int(w)?,
                        2 => name = m.int(w)?,
                        3 => system_name = m.int(w)?,
                        4 => filename = m.int(w)?,
                        _ => m.skip(w)?,
                    }
                }
                if id == 0 {
                    return Err(r.err("function id 0"));
                }
                count(1)?;
                if functions
                    .insert(
                        id,
                        RawFunction {
                            name,
                            system_name,
                            filename,
                        },
                    )
                    .is_some()
                {
                    return Err(r.err(&format!("duplicate function id {id}")));
                }
            }
            (6, 2) => {
                let s = r.bytes()?;
                if s.len() > limits.max_line_bytes {
                    return Err(Error::limit(
                        source,
                        "string_table entry bytes (--max-line-bytes)",
                        limits.max_line_bytes as u64,
                    ));
                }
                count(1)?;
                strings.push(s);
            }
            (14, _) => default_sample_type = r.int(wt)?,
            (1 | 2 | 4 | 5 | 6, _) => {
                return Err(r.err(&format!("field {field} with unexpected wire type {wt}")));
            }
            _ => r.skip(wt)?,
        }
    }

    if strings.first().is_some_and(|s| !s.is_empty()) {
        return Err(Error::parse(source, None, "string_table[0] must be empty"));
    }
    if sample_types.is_empty() {
        return Err(Error::parse(source, None, "profile has no sample_type"));
    }
    Ok(DecodedPprof {
        sample_types,
        samples,
        locations,
        functions,
        strings,
        default_sample_type,
    })
}

fn resolve_sample_type_index(
    source: &str,
    decoded: &DecodedPprof<'_>,
    sel: &SampleTypeSelect,
) -> Result<usize, Error> {
    match sel {
        SampleTypeSelect::Index(i) => {
            if *i >= decoded.sample_types.len() {
                return Err(Error::Input(format!(
                    "{source}: sample type index {i} out of range ({} types)",
                    decoded.sample_types.len()
                )));
            }
            Ok(*i)
        }
        SampleTypeSelect::Name(n) => {
            let mut found = None;
            for (i, &(ty, _)) in decoded.sample_types.iter().enumerate() {
                if decoded.string(source, ty)? == n {
                    found = Some(i);
                }
            }
            found.ok_or_else(|| {
                Error::Input(format!(
                    "{source}: no sample type named {}",
                    crate::report::sanitize(n)
                ))
            })
        }
        SampleTypeSelect::Default => {
            let mut idx = decoded.sample_types.len() - 1;
            if decoded.default_sample_type != 0 {
                let want = decoded.string(source, decoded.default_sample_type)?;
                for (i, &(ty, _)) in decoded.sample_types.iter().enumerate() {
                    if decoded.string(source, ty)? == want {
                        idx = i;
                    }
                }
            }
            Ok(idx)
        }
    }
}

fn decode_protobuf_multi(
    source: &str,
    data: &[u8],
    content_hash: u64,
    select: &[SampleTypeSelect],
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Vec<(String, Profile)>, Error> {
    let decoded = decode_raw_profile(source, data, &opts.limits)?;
    for &(t, u) in &decoded.sample_types {
        decoded.string(source, t)?;
        decoded.string(source, u)?;
    }
    let chosen_indices: Vec<usize> = if select.is_empty() {
        (0..decoded.sample_types.len()).collect()
    } else {
        let mut v = Vec::with_capacity(select.len());
        for sel in select {
            v.push(resolve_sample_type_index(source, &decoded, sel)?);
        }
        v
    };

    let unknown = table.intern_normalized(source, UNKNOWN_FRAME)?;
    // Go names legitimately end in `.cold` or `.part.1` (package-qualified functions), so
    // compiler-suffix stripping is off for profiles whose functions come from `.go` files.
    let mut is_go = false;
    for f in decoded.functions.values() {
        if decoded.string(source, f.filename)?.ends_with(".go") {
            is_go = true;
        }
    }
    // Resolve each function to a frame id once.
    // Intern in id order so frame ids (and everything derived from them) are deterministic.
    let mut func_ids: Vec<u64> = decoded.functions.keys().copied().collect();
    func_ids.sort_unstable();
    let mut func_frame: HashMap<u64, FrameId> = HashMap::with_capacity(decoded.functions.len());
    for id in func_ids {
        let f = &decoded.functions[&id];
        let system_name = decoded.string(source, f.system_name)?;
        let mut name = decoded.string(source, f.name)?;
        if name.is_empty() {
            name = system_name;
        }
        let fid = if name.is_empty() {
            unknown
        } else if is_go {
            table.intern_raw_keep_suffixes(source, name)?
        } else {
            table.intern_raw(source, name)?
        };
        func_frame.insert(id, fid);
    }
    // Resolve each location to its frames, caller first.
    let mut loc_frames: HashMap<u64, Vec<FrameId>> =
        HashMap::with_capacity(decoded.locations.len());
    for (&id, loc) in &decoded.locations {
        let mut frames = Vec::with_capacity(loc.lines.len().max(1));
        for func in loc.lines.iter().rev() {
            let f = func_frame.get(func).ok_or_else(|| {
                Error::parse(
                    source,
                    None,
                    format!("location {id} references missing function {func}"),
                )
            })?;
            frames.push(*f);
        }
        if frames.is_empty() {
            frames.push(unknown);
        }
        loc_frames.insert(id, frames);
    }

    // Build one Profile per chosen sample type with unique labels.
    let mut used_labels: HashSet<String> = HashSet::new();
    let mut out: Vec<(String, usize, Profile)> = Vec::with_capacity(chosen_indices.len());
    for &idx in &chosen_indices {
        let (ty, unit) = decoded.sample_types[idx];
        let ty_s = decoded.string(source, ty)?;
        let unit_s = decoded.string(source, unit)?;
        let unit_key = format!("pprof {ty_s}/{unit_s}");
        let mut label = ty_s.to_string();
        if label.is_empty() || !used_labels.insert(label.clone()) {
            label = format!("{ty_s}/{unit_s}");
            if !used_labels.insert(label.clone()) {
                label = format!("{ty_s}#{idx}");
                used_labels.insert(label.clone());
            }
        }
        let profile = Profile::new_with_hash(source, Format::Pprof, unit_key, content_hash);
        out.push((label, idx, profile));
    }

    let mut stack: Vec<FrameId> = Vec::new();
    for (n, s) in decoded.samples.iter().enumerate() {
        if s.values.len() != decoded.sample_types.len() {
            return Err(Error::parse(
                source,
                None,
                format!(
                    "sample {n} has {} values for {} sample types",
                    s.values.len(),
                    decoded.sample_types.len()
                ),
            ));
        }
        if s.values.iter().any(|&v| signed(v) < 0) {
            return Err(Error::parse(
                source,
                None,
                format!("sample {n} has a negative value"),
            ));
        }
        stack.clear();
        for loc in s.locations.iter().rev() {
            let frames = loc_frames.get(loc).ok_or_else(|| {
                Error::parse(
                    source,
                    None,
                    format!("sample {n} references missing location {loc}"),
                )
            })?;
            if stack.len() + frames.len() > opts.limits.max_stack_depth {
                return Err(Error::limit(
                    source,
                    "stack depth (--max-stack-depth)",
                    opts.limits.max_stack_depth as u64,
                ));
            }
            stack.extend_from_slice(frames);
        }
        if stack.is_empty() {
            stack.push(unknown);
        }
        for (_, idx, profile) in &mut out {
            let v = signed(s.values[*idx]);
            if v as u64 > 1 << 53 {
                return Err(Error::parse(source, None, "sample value exceeds 2^53"));
            }
            let w = v as f64;
            if w > crate::limits::MAX_EXACT_WEIGHT {
                return Err(Error::parse(source, None, "sample value exceeds 2^53"));
            }
            profile.add(&stack, w, Some(unknown), None)?;
        }
    }
    Ok(out.into_iter().map(|(label, _, p)| (label, p)).collect())
}
