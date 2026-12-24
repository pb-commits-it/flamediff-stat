//! Test helpers: a tiny protobuf writer for crafting pprof inputs, and parse shortcuts.

#![allow(dead_code)]

use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::{Error, Format, FrameTable, ParseOptions, Profile, fold, parse_profile};

pub fn parse_with(
    bytes: &[u8],
    format: Option<Format>,
    opts: &ParseOptions,
) -> Result<(Profile, FrameTable), Error> {
    let mut table = FrameTable::new(NormalizeOptions::default());
    let p = parse_profile("t", bytes, format, opts, &mut table)?;
    Ok((p, table))
}

pub fn folded_with(bytes: &[u8], format: Option<Format>, opts: &ParseOptions) -> String {
    let (p, t) = parse_with(bytes, format, opts).expect("parse");
    fold::to_folded(&p, &t).unwrap()
}

pub fn varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

pub fn key(out: &mut Vec<u8>, field: u64, wt: u8) {
    varint(out, (field << 3) | u64::from(wt));
}

pub fn int_field(out: &mut Vec<u8>, field: u64, v: u64) {
    key(out, field, 0);
    varint(out, v);
}

pub fn bytes_field(out: &mut Vec<u8>, field: u64, b: &[u8]) {
    key(out, field, 2);
    varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

pub fn packed_field(out: &mut Vec<u8>, field: u64, vals: &[u64]) {
    let mut body = Vec::new();
    for &v in vals {
        varint(&mut body, v);
    }
    bytes_field(out, field, &body);
}

/// Builder for a pprof `Profile` message.
#[derive(Default, Clone)]
pub struct Pb {
    pub strings: Vec<String>,
    pub sample_types: Vec<(u64, u64)>,
    /// (location ids leaf first, values)
    pub samples: Vec<(Vec<u64>, Vec<i64>)>,
    /// (id, function ids innermost first)
    pub locations: Vec<(u64, Vec<u64>)>,
    /// (id, name string index)
    pub functions: Vec<(u64, u64)>,
    pub default_sample_type: Option<u64>,
    /// Source file index written on every function (Go profiles carry `.go` files).
    pub filename: Option<u64>,
    pub packed: bool,
    pub strings_first: bool,
    pub extra: Vec<u8>,
}

impl Pb {
    pub fn s(&mut self, v: &str) -> u64 {
        if self.strings.is_empty() {
            self.strings.push(String::new());
        }
        if let Some(i) = self.strings.iter().position(|x| x == v) {
            return i as u64;
        }
        self.strings.push(v.to_string());
        (self.strings.len() - 1) as u64
    }

    /// A small Go-like CPU profile: main -> work -> {hot, cold}, `hot` inlined into `work` at one
    /// location.
    pub fn sample_profile() -> Pb {
        let mut p = Pb::default();
        let (st, ct) = (p.s("samples"), p.s("count"));
        let (cpu, ns) = (p.s("cpu"), p.s("nanoseconds"));
        p.sample_types = vec![(st, ct), (cpu, ns)];
        let (m, w, h, c) = (
            p.s("main.main"),
            p.s("main.work"),
            p.s("main.hot"),
            p.s("main.cold"),
        );
        p.functions = vec![(1, m), (2, w), (3, h), (4, c)];
        p.filename = Some(p.s("/src/main.go"));
        // location 3 has `hot` inlined into `work`
        p.locations = vec![(1, vec![1]), (2, vec![2]), (3, vec![3, 2]), (4, vec![4])];
        p.samples = vec![
            (vec![3, 1], vec![5, 50_000_000]),
            (vec![4, 2, 1], vec![2, 20_000_000]),
            (vec![2, 1], vec![1, 10_000_000]),
        ];
        p
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let strings = |out: &mut Vec<u8>| {
            for s in &self.strings {
                bytes_field(out, 6, s.as_bytes());
            }
        };
        if self.strings_first {
            strings(&mut out);
        }
        for (t, u) in &self.sample_types {
            let mut m = Vec::new();
            int_field(&mut m, 1, *t);
            int_field(&mut m, 2, *u);
            bytes_field(&mut out, 1, &m);
        }
        for (locs, vals) in &self.samples {
            let mut m = Vec::new();
            let vals_u: Vec<u64> = vals.iter().map(|v| *v as u64).collect();
            if self.packed {
                packed_field(&mut m, 1, locs);
                packed_field(&mut m, 2, &vals_u);
            } else {
                for l in locs {
                    int_field(&mut m, 1, *l);
                }
                for v in &vals_u {
                    int_field(&mut m, 2, *v);
                }
            }
            bytes_field(&mut out, 2, &m);
        }
        for (id, funcs) in &self.locations {
            let mut m = Vec::new();
            int_field(&mut m, 1, *id);
            int_field(&mut m, 3, 0x1000 + *id);
            for f in funcs {
                let mut l = Vec::new();
                int_field(&mut l, 1, *f);
                int_field(&mut l, 2, 42);
                bytes_field(&mut m, 4, &l);
            }
            bytes_field(&mut out, 4, &m);
        }
        for (id, name) in &self.functions {
            let mut m = Vec::new();
            int_field(&mut m, 1, *id);
            int_field(&mut m, 2, *name);
            int_field(&mut m, 3, *name);
            if let Some(f) = self.filename {
                int_field(&mut m, 4, f);
            }
            bytes_field(&mut out, 5, &m);
        }
        if let Some(d) = self.default_sample_type {
            int_field(&mut out, 14, d);
        }
        if !self.strings_first {
            strings(&mut out);
        }
        out.extend_from_slice(&self.extra);
        out
    }
}

pub fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(bytes).unwrap();
    e.finish().unwrap()
}
