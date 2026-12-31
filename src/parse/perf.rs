//! Text output of `perf script`.
//!
//! Supported captures: `perf record -g` (frame pointer, `--call-graph dwarf` or `lbr`) followed by
//! `perf script` with the default fields, or with `-F` selecting a subset of
//! `comm,pid,tid,cpu,time,period,event,ip,sym,dso,symoff`. `perf script --no-inline` is
//! recommended: with inline expansion perf sometimes prints the inlined chain *instead of* the
//! physical symbol, which names the same function two ways. Inlined lines are collapsed to one
//! frame per address by default (see [`PerfOptions::keep_inlined`]).
//!
//! A sample block is a non-indented header line followed by indented frame lines (leaf first) and
//! ends at a blank line or end of input. Header: `comm pid[/tid] [cpu] time: [period] event: ...`.
//! The event is the first `name:` token after the time (or the last `name:` token when there is no
//! time field); the period is the integer token right before it. Frame line: optional hex address,
//! symbol (may contain spaces), optional `(dso)`, optional ` (inlined)` marker.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, Cursor};

use crate::error::Error;
use crate::parse::BoundedLineReader;
use crate::profile::{FrameId, FrameTable, Profile, UNKNOWN_FRAME};
use crate::{Format, ParseOptions};

/// How perf samples are weighted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PerfWeight {
    /// Each sample counts 1.
    #[default]
    Samples,
    /// Each sample counts its period (e.g. cycles); a sample without a period is an error.
    Period,
}

/// Options specific to `perf script` input.
#[derive(Clone, Debug)]
pub struct PerfOptions {
    /// Sample weighting.
    pub weight: PerfWeight,
    /// Keep only samples of this event (required when a file mixes events).
    pub event: Option<String>,
    /// Put the command name (`comm`) at the root of every stack, like `stackcollapse-perf.pl`.
    pub comm_root: bool,
    /// Keep every inlined frame line instead of one frame per address.
    pub keep_inlined: bool,
}

impl Default for PerfOptions {
    fn default() -> Self {
        PerfOptions {
            weight: PerfWeight::Samples,
            event: None,
            comm_root: true,
            keep_inlined: false,
        }
    }
}

struct Header<'a> {
    comm: &'a str,
    period: Option<u64>,
    event: Option<&'a str>,
}

fn is_time_token(t: &str) -> bool {
    t.strip_suffix(':').is_some_and(|b| {
        let mut parts = b.splitn(2, '.');
        let int = parts.next().unwrap_or("");
        let frac = parts.next();
        !int.is_empty()
            && int.bytes().all(|c| c.is_ascii_digit())
            && frac.is_some_and(|f| !f.is_empty() && f.bytes().all(|c| c.is_ascii_digit()))
    })
}

fn is_pid_token(t: &str) -> bool {
    let mut it = t.splitn(2, '/');
    let a = it.next().unwrap_or("");
    let ok = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    ok(a) && it.next().is_none_or(ok)
}

fn is_event_token(t: &str) -> bool {
    t.len() > 1 && t.ends_with(':') && !is_time_token(t) && !t.starts_with('[')
}

fn parse_header(line: &str) -> Header<'_> {
    // Token positions, so comm (which may contain spaces) can be sliced from the original line.
    let mut toks: Vec<(usize, &str)> = Vec::new();
    let mut i = 0;
    let b = line.as_bytes();
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i > start {
            toks.push((start, &line[start..i]));
        }
    }
    let pid_idx = toks.iter().position(|(_, t)| is_pid_token(t));
    let comm = match pid_idx {
        Some(0) | None => toks.first().map_or("", |t| t.1),
        Some(p) => line[..toks[p].0].trim_end(),
    };
    let time_idx = toks.iter().position(|(_, t)| is_time_token(t));
    let after = time_idx.map_or(pid_idx.map_or(1, |p| p + 1), |t| t + 1);
    let event_idx = if time_idx.is_some() {
        (after..toks.len()).find(|&k| is_event_token(toks[k].1))
    } else {
        (after..toks.len())
            .rev()
            .find(|&k| is_event_token(toks[k].1))
    };
    let event = event_idx.map(|k| toks[k].1.trim_end_matches(':'));
    let period = event_idx.and_then(|k| {
        if k > after {
            toks[k - 1].1.parse::<u64>().ok()
        } else {
            None
        }
    });
    Header {
        comm,
        period,
        event,
    }
}

/// A side-band record: `PERF_RECORD_*` right after the `time:` token.
fn is_side_band(line: &str) -> bool {
    // Record type names are upper case: PERF_RECORD_LOST, PERF_RECORD_COMM, ...
    let is_record = |t: &str| {
        t.trim_end_matches(':')
            .strip_prefix("PERF_RECORD_")
            .is_some_and(|r| {
                !r.is_empty()
                    && r.bytes()
                        .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
            })
    };
    // Only the token right after `time:` identifies a record; a command may be named anything.
    // Without a time field records cannot be told from sample headers, so captures that include
    // side-band records need the time field (it is in perf's default field set).
    let toks: Vec<&str> = line.split_ascii_whitespace().take(64).collect();
    toks.iter()
        .position(|t| is_time_token(t))
        .and_then(|i| toks.get(i + 1))
        .is_some_and(|t| is_record(t))
}

struct FrameLine<'a> {
    addr: Option<&'a str>,
    sym: &'a str,
    inlined: bool,
}

fn parse_frame(line: &str) -> FrameLine<'_> {
    let mut s = line.trim();
    let mut inlined = false;
    if let Some(rest) = s.strip_suffix(" (inlined)") {
        s = rest.trim_end();
        inlined = true;
    }
    let mut addr = None;
    if let Some((first, rest)) = s.split_once(|c: char| c.is_ascii_whitespace()) {
        if !first.is_empty() && first.bytes().all(|c| c.is_ascii_hexdigit()) {
            addr = Some(first);
            s = rest.trim_start();
        }
    } else if !s.is_empty() && s.bytes().all(|c| c.is_ascii_hexdigit()) && s.len() >= 4 {
        // Address only (no symbol field).
        return FrameLine {
            addr: Some(s),
            sym: UNKNOWN_FRAME,
            inlined,
        };
    }
    if !inlined && s.ends_with(')') {
        if let Some(open) = s.rfind(" (") {
            s = s[..open].trim_end();
        } else if s.starts_with('(') {
            // Only a dso: `(/lib/libc.so.6)`.
            s = "";
        }
    }
    if s.is_empty() {
        s = UNKNOWN_FRAME;
    }
    FrameLine {
        addr,
        sym: s,
        inlined,
    }
}

/// Lines like `  src/main.rs:42` printed by `-F +srcline` under a frame.
fn is_srcline(trimmed: &str) -> bool {
    match trimmed.rsplit_once(':') {
        Some((file, line)) => {
            !file.is_empty()
                && !file.contains(char::is_whitespace)
                && !line.is_empty()
                && line.bytes().all(|c| c.is_ascii_digit())
        }
        None => false,
    }
}

struct OwnedFrameLine {
    addr: Option<String>,
    sym: String,
    inlined: bool,
}

pub(crate) fn parse(
    source: &str,
    bytes: &[u8],
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Profile, Error> {
    parse_reader(source, Cursor::new(bytes), opts, table)
}

/// Stream-parse `perf script` text line-by-line from `reader` with bounded memory.
///
/// UTF-8 and syntax are validated incrementally line-by-line, so inputs with multiple defects report
/// the earliest defect encountered.
pub fn parse_reader<R: BufRead>(
    source: &str,
    reader: R,
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Profile, Error> {
    let p = &opts.perf;
    let unknown = table.intern_normalized(source, UNKNOWN_FRAME)?;

    let mut profile = Profile::new_with_hash(source, Format::PerfScript, String::new(), 0);
    let mut seen_event: Option<String> = None;
    let mut leaf_first: Vec<FrameId> = Vec::new();
    let mut root_first: Vec<FrameId> = Vec::new();
    let mut group: Vec<OwnedFrameLine> = Vec::new();
    let mut in_block = false;
    let mut group_physical = false;
    let mut keep_block = false;
    let mut block_line = 0u64;
    let mut block_weight = 0.0;
    let mut block_comm = String::new();

    let finish = |profile: &mut Profile,
                  leaf_first: &mut Vec<FrameId>,
                  root_first: &mut Vec<FrameId>,
                  table: &mut FrameTable,
                  comm: &str,
                  weight: f64,
                  line: u64|
     -> Result<(), Error> {
        root_first.clear();
        if p.comm_root {
            let c = if comm.is_empty() { UNKNOWN_FRAME } else { comm };
            root_first.push(table.intern_raw(source, c)?);
        }
        root_first.extend(leaf_first.iter().rev());
        if root_first.is_empty() {
            root_first.push(unknown);
        }
        profile.add(root_first, weight, Some(unknown), Some(line))?;
        leaf_first.clear();
        Ok(())
    };

    let mut inline_only: HashSet<FrameId> = HashSet::new();
    let mut physical: HashSet<FrameId> = HashSet::new();
    let mut flush_group = |group: &mut Vec<OwnedFrameLine>,
                           leaf_first: &mut Vec<FrameId>,
                           table: &mut FrameTable|
     -> Result<(), Error> {
        if group.is_empty() {
            return Ok(());
        }
        let push = |leaf_first: &mut Vec<FrameId>, table: &mut FrameTable, sym: &str| {
            if leaf_first.len() >= opts.limits.max_stack_depth {
                return Err(Error::limit(
                    source,
                    "stack depth (--max-stack-depth)",
                    opts.limits.max_stack_depth as u64,
                ));
            }
            leaf_first.push(table.intern_raw(source, sym)?);
            Ok(())
        };
        if p.keep_inlined {
            for f in group.iter() {
                push(leaf_first, table, &f.sym)?;
            }
        } else {
            match group.iter().find(|f| !f.inlined) {
                Some(f) => {
                    push(leaf_first, table, &f.sym)?;
                    physical.extend(leaf_first.last());
                }
                None => {
                    // Only inlined lines: the last one is the enclosing function (debuginfo name).
                    let sym = group.last().map_or(UNKNOWN_FRAME, |f| f.sym.as_str());
                    push(leaf_first, table, sym)?;
                    inline_only.extend(leaf_first.last());
                }
            }
        }
        group.clear();
        Ok(())
    };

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
        let raw_line = raw_buf.strip_suffix(b"\r").unwrap_or(&raw_buf);
        let line = std::str::from_utf8(raw_line)
            .map_err(|_| Error::parse(source, Some(line_no), "invalid UTF-8"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if in_block {
                flush_group(&mut group, &mut leaf_first, table)?;
                if keep_block {
                    finish(
                        &mut profile,
                        &mut leaf_first,
                        &mut root_first,
                        table,
                        &block_comm,
                        block_weight,
                        block_line,
                    )?;
                }
                leaf_first.clear();
                in_block = false;
            }
            continue;
        }
        let indented = line.starts_with([' ', '\t']);
        if indented {
            if !in_block {
                return Err(Error::parse(
                    source,
                    Some(line_no),
                    "frame line outside of a sample block",
                ));
            }
            if !keep_block {
                continue;
            }
            let f = parse_frame(line);
            if f.addr.is_none() && !f.inlined && is_srcline(trimmed) && !group.is_empty() {
                continue;
            }
            // Lines describe one stack entry only when they share an address and at least one
            // of them is an inlined expansion; two physical lines with the same address are two
            // entries (recursion returning to the same call site).
            // A group holds at most one physical line plus the inlined lines around it.
            if group.is_empty() {
                group_physical = false;
            }
            let has_physical = group_physical;
            let same_entry = match (group.last(), f.addr) {
                (Some(prev), Some(a)) => {
                    prev.addr.as_deref() == Some(a)
                        && (f.inlined || (prev.inlined && !has_physical))
                }
                _ => false,
            };
            if !same_entry {
                flush_group(&mut group, &mut leaf_first, table)?;
                group_physical = false;
            }
            if group.len() + leaf_first.len() >= opts.limits.max_stack_depth {
                return Err(Error::limit(
                    source,
                    "stack depth (--max-stack-depth)",
                    opts.limits.max_stack_depth as u64,
                ));
            }
            group_physical |= !f.inlined;
            group.push(OwnedFrameLine {
                addr: f.addr.map(str::to_string),
                sym: f.sym.to_string(),
                inlined: f.inlined,
            });
            continue;
        }
        // Non-indented: a new header (implicitly ends a block that had no blank line).
        if in_block {
            flush_group(&mut group, &mut leaf_first, table)?;
            if keep_block {
                finish(
                    &mut profile,
                    &mut leaf_first,
                    &mut root_first,
                    table,
                    &block_comm,
                    block_weight,
                    block_line,
                )?;
            }
            leaf_first.clear();
            in_block = false;
        }
        // Side-band records (`PERF_RECORD_LOST`, `PERF_RECORD_COMM`, ... as printed by
        // `--show-lost-events` / `--show-task-events`) may be preceded by comm, tid and time.
        if trimmed.starts_with('#') || is_side_band(trimmed) {
            profile.meta.skipped_records += 1;
            continue;
        }
        let h = parse_header(line);
        let event = h.event.unwrap_or("samples");
        in_block = true;
        block_line = line_no;
        block_comm.clear();
        block_comm.push_str(h.comm);
        if let Some(want) = &p.event {
            if event != want {
                keep_block = false;
                profile.meta.skipped_records += 1;
                continue;
            }
        } else {
            match &seen_event {
                None => seen_event = Some(event.to_string()),
                Some(e) if e != event => {
                    return Err(Error::parse(
                        source,
                        Some(line_no),
                        format!(
                            "more than one event ({} and {}); select one with --perf-event",
                            crate::report::sanitize(e),
                            crate::report::sanitize(event)
                        ),
                    ));
                }
                Some(_) => {}
            }
        }
        if seen_event.is_none() {
            seen_event = Some(event.to_string());
        }
        keep_block = true;
        block_weight = match p.weight {
            PerfWeight::Samples => 1.0,
            PerfWeight::Period => match h.period {
                Some(v) if v <= 1 << 53 => v as f64,
                Some(_) => {
                    return Err(Error::parse(source, Some(line_no), "period exceeds 2^53"));
                }
                None => {
                    return Err(Error::parse(
                        source,
                        Some(line_no),
                        "sample has no period; record with the period field or use --perf-weight samples",
                    ));
                }
            },
        };
    }
    if in_block {
        flush_group(&mut group, &mut leaf_first, table)?;
        if keep_block {
            finish(
                &mut profile,
                &mut leaf_first,
                &mut root_first,
                table,
                &block_comm,
                block_weight,
                block_line,
            )?;
        }
    }
    profile.meta.content_hash = line_reader.finish_hash();
    resolve_inline_names(&mut profile, table, &inline_only, &physical);
    let event = seen_event.or_else(|| p.event.clone()).unwrap_or_default();
    profile.meta.unit = match p.weight {
        PerfWeight::Samples => format!("perf {event} samples"),
        PerfWeight::Period => format!("perf {event} period"),
    };
    if profile.meta.records == 0 {
        return Err(Error::parse(source, None, "no perf samples found"));
    }
    Ok(profile)
}

/// Stream-parse multiple `perf script` events in a single bounded-memory pass.
///
/// When `events` is empty, every event discovered in the stream is extracted in deterministic
/// sorted order. Note: `sched:sched_switch` samples count context-switch events (off-CPU switch
/// events), not off-CPU wall duration.
pub fn parse_multi_reader<R: BufRead>(
    source: &str,
    reader: R,
    events: &[String],
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Vec<(String, Profile)>, Error> {
    let p = &opts.perf;
    let unknown = table.intern_normalized(source, UNKNOWN_FRAME)?;
    let filter: Option<HashSet<&str>> = if events.is_empty() {
        None
    } else {
        Some(events.iter().map(String::as_str).collect())
    };

    struct EventAcc {
        profile: Profile,
        inline_only: HashSet<FrameId>,
        physical: HashSet<FrameId>,
    }

    let mut accs: BTreeMap<String, EventAcc> = BTreeMap::new();
    let mut skipped_global = 0u64;
    let mut leaf_first: Vec<FrameId> = Vec::new();
    let mut root_first: Vec<FrameId> = Vec::new();
    let mut group: Vec<OwnedFrameLine> = Vec::new();
    let mut in_block = false;
    let mut group_physical = false;
    let mut keep_block = false;
    let mut block_line = 0u64;
    let mut block_weight = 0.0;
    let mut block_comm = String::new();
    let mut block_event = String::new();

    let flush_group = |group: &mut Vec<OwnedFrameLine>,
                       leaf_first: &mut Vec<FrameId>,
                       table: &mut FrameTable,
                       inline_only: &mut HashSet<FrameId>,
                       physical: &mut HashSet<FrameId>|
     -> Result<(), Error> {
        if group.is_empty() {
            return Ok(());
        }
        let push = |leaf_first: &mut Vec<FrameId>, table: &mut FrameTable, sym: &str| {
            if leaf_first.len() >= opts.limits.max_stack_depth {
                return Err(Error::limit(
                    source,
                    "stack depth (--max-stack-depth)",
                    opts.limits.max_stack_depth as u64,
                ));
            }
            leaf_first.push(table.intern_raw(source, sym)?);
            Ok(())
        };
        if p.keep_inlined {
            for f in group.iter() {
                push(leaf_first, table, &f.sym)?;
            }
        } else {
            match group.iter().find(|f| !f.inlined) {
                Some(f) => {
                    push(leaf_first, table, &f.sym)?;
                    physical.extend(leaf_first.last());
                }
                None => {
                    let sym = group.last().map_or(UNKNOWN_FRAME, |f| f.sym.as_str());
                    push(leaf_first, table, sym)?;
                    inline_only.extend(leaf_first.last());
                }
            }
        }
        group.clear();
        Ok(())
    };

    let finish_block = |accs: &mut BTreeMap<String, EventAcc>,
                        group: &mut Vec<OwnedFrameLine>,
                        leaf_first: &mut Vec<FrameId>,
                        root_first: &mut Vec<FrameId>,
                        table: &mut FrameTable,
                        event_name: &str,
                        comm: &str,
                        weight: f64,
                        line: u64|
     -> Result<(), Error> {
        let acc = accs.entry(event_name.to_string()).or_insert_with(|| {
            let unit = match p.weight {
                PerfWeight::Samples => format!("perf {event_name} samples"),
                PerfWeight::Period => format!("perf {event_name} period"),
            };
            EventAcc {
                profile: Profile::new_with_hash(source, Format::PerfScript, unit, 0),
                inline_only: HashSet::new(),
                physical: HashSet::new(),
            }
        });
        flush_group(
            group,
            leaf_first,
            table,
            &mut acc.inline_only,
            &mut acc.physical,
        )?;
        root_first.clear();
        if p.comm_root {
            let c = if comm.is_empty() { UNKNOWN_FRAME } else { comm };
            root_first.push(table.intern_raw(source, c)?);
        }
        root_first.extend(leaf_first.iter().rev());
        if root_first.is_empty() {
            root_first.push(unknown);
        }
        acc.profile
            .add(root_first, weight, Some(unknown), Some(line))?;
        leaf_first.clear();
        Ok(())
    };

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
        let raw_line = raw_buf.strip_suffix(b"\r").unwrap_or(&raw_buf);
        let line = std::str::from_utf8(raw_line)
            .map_err(|_| Error::parse(source, Some(line_no), "invalid UTF-8"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if in_block {
                if keep_block {
                    finish_block(
                        &mut accs,
                        &mut group,
                        &mut leaf_first,
                        &mut root_first,
                        table,
                        &block_event,
                        &block_comm,
                        block_weight,
                        block_line,
                    )?;
                }
                group.clear();
                leaf_first.clear();
                in_block = false;
            }
            continue;
        }
        let indented = line.starts_with([' ', '\t']);
        if indented {
            if !in_block {
                return Err(Error::parse(
                    source,
                    Some(line_no),
                    "frame line outside of a sample block",
                ));
            }
            if !keep_block {
                continue;
            }
            let f = parse_frame(line);
            if f.addr.is_none() && !f.inlined && is_srcline(trimmed) && !group.is_empty() {
                continue;
            }
            if group.is_empty() {
                group_physical = false;
            }
            let has_physical = group_physical;
            let same_entry = match (group.last(), f.addr) {
                (Some(prev), Some(a)) => {
                    prev.addr.as_deref() == Some(a)
                        && (f.inlined || (prev.inlined && !has_physical))
                }
                _ => false,
            };
            if !same_entry {
                let acc = accs.entry(block_event.clone()).or_insert_with(|| {
                    let unit = match p.weight {
                        PerfWeight::Samples => format!("perf {block_event} samples"),
                        PerfWeight::Period => format!("perf {block_event} period"),
                    };
                    EventAcc {
                        profile: Profile::new_with_hash(source, Format::PerfScript, unit, 0),
                        inline_only: HashSet::new(),
                        physical: HashSet::new(),
                    }
                });
                flush_group(
                    &mut group,
                    &mut leaf_first,
                    table,
                    &mut acc.inline_only,
                    &mut acc.physical,
                )?;
                group_physical = false;
            }
            if group.len() + leaf_first.len() >= opts.limits.max_stack_depth {
                return Err(Error::limit(
                    source,
                    "stack depth (--max-stack-depth)",
                    opts.limits.max_stack_depth as u64,
                ));
            }
            group_physical |= !f.inlined;
            group.push(OwnedFrameLine {
                addr: f.addr.map(str::to_string),
                sym: f.sym.to_string(),
                inlined: f.inlined,
            });
            continue;
        }
        if in_block {
            if keep_block {
                finish_block(
                    &mut accs,
                    &mut group,
                    &mut leaf_first,
                    &mut root_first,
                    table,
                    &block_event,
                    &block_comm,
                    block_weight,
                    block_line,
                )?;
            }
            group.clear();
            leaf_first.clear();
            in_block = false;
        }
        if trimmed.starts_with('#') || is_side_band(trimmed) {
            skipped_global += 1;
            continue;
        }
        let h = parse_header(line);
        let event = h.event.unwrap_or("samples");
        in_block = true;
        block_line = line_no;
        block_comm.clear();
        block_comm.push_str(h.comm);
        block_event.clear();
        block_event.push_str(event);
        if let Some(want) = &filter {
            if !want.contains(event) {
                keep_block = false;
                skipped_global += 1;
                continue;
            }
        }
        keep_block = true;
        block_weight = match p.weight {
            PerfWeight::Samples => 1.0,
            PerfWeight::Period => match h.period {
                Some(v) if v <= 1 << 53 => v as f64,
                Some(_) => {
                    return Err(Error::parse(source, Some(line_no), "period exceeds 2^53"));
                }
                None => {
                    return Err(Error::parse(
                        source,
                        Some(line_no),
                        "sample has no period; record with the period field or use --perf-weight samples",
                    ));
                }
            },
        };
    }
    if in_block && keep_block {
        finish_block(
            &mut accs,
            &mut group,
            &mut leaf_first,
            &mut root_first,
            table,
            &block_event,
            &block_comm,
            block_weight,
            block_line,
        )?;
    }
    let content_hash = line_reader.finish_hash();
    if accs.is_empty() {
        return Err(Error::parse(source, None, "no perf samples found"));
    }
    let mut out = Vec::with_capacity(accs.len());
    for (event_name, mut acc) in accs {
        acc.profile.meta.content_hash = content_hash;
        acc.profile.meta.skipped_records = skipped_global;
        resolve_inline_names(&mut acc.profile, table, &acc.inline_only, &acc.physical);
        out.push((event_name, acc.profile));
    }
    Ok(out)
}

/// Slice wrapper around [`parse_multi_reader`].
pub fn parse_multi(
    source: &str,
    bytes: &[u8],
    events: &[String],
    opts: &ParseOptions,
    table: &mut FrameTable,
) -> Result<Vec<(String, Profile)>, Error> {
    parse_multi_reader(source, Cursor::new(bytes), events, opts, table)
}

/// With inline expansion, perf sometimes prints only the inlined chain for an address, whose
/// outermost entry is the enclosing function's short debuginfo name (`hash_tokens`) rather than
/// its symbol (`fds_workload::hash_tokens`). Map such a name to the unique physical frame of this
/// profile that equals it or ends with `::name`; leave it alone when there is no unique match.
fn resolve_inline_names(
    profile: &mut Profile,
    table: &FrameTable,
    inline_only: &HashSet<FrameId>,
    physical: &HashSet<FrameId>,
) {
    // Index every physical name by itself and by each suffix that starts after a `::`, so a
    // short name is resolved with one lookup instead of a scan of all physical names.
    let mut by_suffix: HashMap<&str, Vec<FrameId>> = HashMap::new();
    for &ph in physical {
        let name = table.name(ph);
        by_suffix.entry(name).or_default().push(ph);
        let mut rest = name;
        for _ in 0..64 {
            match rest.find("::") {
                Some(i) => {
                    rest = &rest[i + 2..];
                    let e = by_suffix.entry(rest).or_default();
                    if e.last() != Some(&ph) {
                        e.push(ph);
                    }
                }
                None => break,
            }
        }
    }
    let mut map: HashMap<FrameId, FrameId> = HashMap::new();
    for &id in inline_only {
        if physical.contains(&id) {
            continue;
        }
        if let Some(c) = by_suffix.get(table.name(id)) {
            let mut uniq = c.clone();
            uniq.sort_unstable();
            uniq.dedup();
            if uniq.len() == 1 {
                map.insert(id, uniq[0]);
            }
        }
    }
    if map.is_empty() {
        return;
    }
    let old = std::mem::take(&mut profile.stacks);
    for (frames, w) in old {
        let mapped: Box<[FrameId]> = frames.iter().map(|f| *map.get(f).unwrap_or(f)).collect();
        *profile.stacks.entry(mapped).or_insert(0.0) += w;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers() {
        let h = parse_header("workload-base       9 3219303.618737:    4255305 cycles:u: ");
        assert_eq!(h.comm, "workload-base");
        assert_eq!(h.period, Some(4_255_305));
        assert_eq!(h.event, Some("cycles:u"));
        let h = parse_header("Web Content 1234/1240 [003] 12.5: 250000 cpu-clock:pppH: 7f addr");
        assert_eq!(h.comm, "Web Content");
        assert_eq!(h.period, Some(250_000));
        assert_eq!(h.event, Some("cpu-clock:pppH"));
        let h = parse_header("workload-base       9    4252595 cycles:u: ");
        assert_eq!(h.period, Some(4_252_595));
        assert_eq!(h.event, Some("cycles:u"));
        let h = parse_header("app 77 1.000001: cycles: ");
        assert_eq!(h.period, None);
        assert_eq!(h.event, Some("cycles"));
        let h = parse_header("app 77");
        assert_eq!(h.event, None);
    }

    #[test]
    fn frames() {
        let f = parse_frame("\t    6385da8b209c _RNvCs2_3foo+0x13c (/work/workload-base)");
        assert_eq!(f.addr, Some("6385da8b209c"));
        assert_eq!(f.sym, "_RNvCs2_3foo+0x13c");
        let f = parse_frame("\t ffffffff93600b90 [unknown] ([unknown])");
        assert_eq!(f.sym, "[unknown]");
        let f = parse_frame("\t 7f operator new(unsigned long)+0x1c (/usr/lib/libstdc++.so.6)");
        assert_eq!(f.sym, "operator new(unsigned long)+0x1c");
        let f = parse_frame("\t 7f hash_tokens+0x13c (inlined)");
        assert!(f.inlined);
        assert_eq!(f.sym, "hash_tokens+0x13c");
        let f = parse_frame("\t 6385da8b1c51 main");
        assert_eq!(f.sym, "main");
        let f = parse_frame("\t 6385da8b1c51");
        assert_eq!(f.sym, "[unknown]");
        let f = parse_frame("\t 6385da8b1c51 (/lib/libc.so.6)");
        assert_eq!(f.sym, "[unknown]");
    }
}
