//! Streaming bounded-memory parser equivalence, limit enforcement, and non-regular input tests.

mod common;

use std::io::{BufReader, Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{Pb, gzip};
use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::{
    Error, Fnv1a64, Format, FrameTable, Limits, ParseOptions, Profile, fold, parse_profile,
    parse_profile_reader,
};

fn manifest_dir() -> PathBuf {
    PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("run through cargo"))
}

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_flamediff-stat"))
}

fn assert_profiles_equal(a: &Profile, b: &Profile, label: &str) {
    assert_eq!(a.meta.format, b.meta.format, "{label}: format");
    assert_eq!(a.meta.unit, b.meta.unit, "{label}: unit");
    assert_eq!(a.meta.records, b.meta.records, "{label}: records");
    assert_eq!(
        a.meta.total_weight.to_bits(),
        b.meta.total_weight.to_bits(),
        "{label}: total_weight"
    );
    assert_eq!(
        a.meta.unknown_weight.to_bits(),
        b.meta.unknown_weight.to_bits(),
        "{label}: unknown_weight"
    );
    assert_eq!(
        a.meta.skipped_records, b.meta.skipped_records,
        "{label}: skipped_records"
    );
    assert_eq!(
        a.meta.content_hash, b.meta.content_hash,
        "{label}: content_hash"
    );
    assert_eq!(a.stacks.len(), b.stacks.len(), "{label}: stack count");
    for (k, w) in &a.stacks {
        let bw = b
            .stacks
            .get(k)
            .unwrap_or_else(|| panic!("{label}: missing stack {k:?}"));
        assert_eq!(w.to_bits(), bw.to_bits(), "{label}: stack weight");
    }
}

fn collect_profile_files(root: &Path, out: &mut Vec<PathBuf>) {
    if !root.is_dir() {
        return;
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_profile_files(&p, out);
        } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            if name.ends_with(".folded") || name.ends_with(".perf") || name.ends_with(".pb.gz") {
                out.push(p);
            }
        }
    }
}

#[test]
fn streaming_fnv1a64_matches_oneshot() {
    let data = b"hello world; streaming fnv1a64 check 0123456789\n\x00\xff";
    let expected = flamediff_stat::profile::fnv1a64(data);
    for chunk_size in [1usize, 3, 7, 16, data.len()] {
        let mut h = Fnv1a64::new();
        for c in data.chunks(chunk_size) {
            h.update(c);
        }
        assert_eq!(h.finish(), expected, "chunk_size={chunk_size}");
    }
}

#[test]
fn streaming_matches_slice_parser_across_entire_corpus_holdout_and_fixtures() {
    let root = manifest_dir();
    let mut files = Vec::new();
    for rel in ["bench/corpus", "bench/holdout", "tests/fixtures"] {
        collect_profile_files(&root.join(rel), &mut files);
    }
    assert!(
        files.len() >= 350,
        "expected full corpus+holdout+fixtures (~360 files), found {}",
        files.len()
    );
    let opts = ParseOptions::default();
    for path in &files {
        let bytes = std::fs::read(path).unwrap();
        let label = path.display().to_string();
        let mut t1 = FrameTable::new(NormalizeOptions::default());
        let mut t2 = FrameTable::new(NormalizeOptions::default());
        let from_slice = parse_profile(&label, &bytes, None, &opts, &mut t1).unwrap();
        let reader = BufReader::with_capacity(4096, Cursor::new(&bytes));
        let from_stream = parse_profile_reader(&label, reader, None, &opts, &mut t2).unwrap();
        assert_profiles_equal(&from_slice, &from_stream, &label);
    }
}

#[test]
fn short_read_peek_autodetects_all_formats_identically() {
    let root = manifest_dir();
    let fixtures: Vec<(&str, Vec<u8>)> = vec![
        (
            "perf-noinline",
            std::fs::read(root.join("tests/fixtures/perf/workload-noinline.perf")).unwrap(),
        ),
        (
            "perf-inline",
            std::fs::read(root.join("tests/fixtures/perf/workload-inline.perf")).unwrap(),
        ),
        (
            "collapsed-corpus",
            std::fs::read(root.join("bench/corpus/perf/base-01.folded")).unwrap(),
        ),
        (
            "collapsed-pyspy",
            std::fs::read(root.join("bench/corpus/pyspy/base-01.folded")).unwrap(),
        ),
        (
            "pprof-gz",
            std::fs::read(root.join("tests/fixtures/pprof/go-workload-cpu.pb.gz")).unwrap(),
        ),
        ("pprof-raw", Pb::sample_profile().encode()),
        ("pprof-concat-gz", {
            let raw = Pb::sample_profile().encode();
            let mut two = gzip(&raw);
            two.extend_from_slice(&gzip(&[]));
            two
        }),
    ];
    let opts = ParseOptions::default();
    for (label, bytes) in fixtures {
        let mut t1 = FrameTable::new(NormalizeOptions::default());
        let mut t2 = FrameTable::new(NormalizeOptions::default());
        let expected = parse_profile(label, &bytes, None, &opts, &mut t1).unwrap();
        let tiny = BufReader::with_capacity(7, Cursor::new(&bytes));
        let got = parse_profile_reader(label, tiny, None, &opts, &mut t2).unwrap();
        assert_profiles_equal(&expected, &got, label);
    }
}

struct TempPathGuard(PathBuf);
impl Drop for TempPathGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn folded_line_over_4_mib_passes_by_default_and_fails_with_opt_in_cap() {
    // 20,000 frames * 247 bytes each + ";"-separators + " 1\n" => 4,960,002 bytes
    let frame = "f".repeat(247);
    let mut line = String::with_capacity(5_000_000);
    for i in 0..20_000 {
        if i > 0 {
            line.push(';');
        }
        line.push_str(&frame);
    }
    line.push_str(" 1\n");
    assert_eq!(line.len(), 4_960_002);

    // Library default accepts > 4 MiB line cleanly.
    let mut table = FrameTable::new(NormalizeOptions::none());
    let p = parse_profile_reader(
        "big.folded",
        BufReader::new(Cursor::new(line.as_bytes())),
        Some(Format::Collapsed),
        &ParseOptions::default(),
        &mut table,
    )
    .unwrap();
    assert_eq!(p.meta.records, 1);
    assert_eq!(p.meta.total_weight, 1.0);

    // Write to a temp file and verify CLI default vs --max-line-bytes 64.
    let tmp = std::env::temp_dir().join(format!("fds-over4m-{}.folded", std::process::id()));
    let _guard = TempPathGuard(tmp.clone());
    std::fs::write(&tmp, line.as_bytes()).unwrap();

    let ok_out = bin().args(["fold"]).arg(&tmp).output().unwrap();
    assert_eq!(
        ok_out.status.code(),
        Some(0),
        "default fold failed: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );

    let cap_out = bin()
        .args(["fold", "--max-line-bytes", "64"])
        .arg(&tmp)
        .output()
        .unwrap();
    assert_eq!(cap_out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&cap_out.stderr);
    assert!(
        err.contains("limit exceeded") && err.contains("(--max-line-bytes)"),
        "{err}"
    );
}

#[test]
fn perf_and_pprof_enforce_max_line_bytes_and_stop_early_without_newline() {
    // CLI perf fixture with --max-line-bytes 64 exits 2 naming line bytes (--max-line-bytes).
    let perf_path = manifest_dir().join("tests/fixtures/perf/workload-noinline.perf");
    let out = bin()
        .args(["fold", "--max-line-bytes", "64"])
        .arg(&perf_path)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("limit exceeded: line bytes (--max-line-bytes)"),
        "{err}"
    );

    // Overlong line without newline returns Limit without reading past the cap.
    struct InfiniteAs {
        reads: usize,
    }
    impl Read for InfiniteAs {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            assert!(
                self.reads <= 4,
                "parser kept reading an infinite overlong line"
            );
            let n = buf.len().min(32);
            buf[..n].fill(b'a');
            Ok(n)
        }
    }
    let opts = ParseOptions {
        limits: Limits {
            max_line_bytes: 64,
            ..Limits::default()
        },
        ..ParseOptions::default()
    };
    let mut table = FrameTable::new(NormalizeOptions::none());
    let err = parse_profile_reader(
        "inf",
        BufReader::with_capacity(32, InfiniteAs { reads: 0 }),
        Some(Format::Collapsed),
        &opts,
        &mut table,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Limit {
                what: "line bytes (--max-line-bytes)",
                limit: 64,
                ..
            }
        ),
        "{err:?}"
    );

    // pprof string_table entry cap reports its own distinct label.
    let mut pb = Pb::sample_profile();
    let huge_name = "x".repeat(200);
    pb.functions[0].1 = pb.s(&huge_name);
    let bytes = pb.encode();
    let mut t = FrameTable::new(NormalizeOptions::default());
    let err = parse_profile_reader(
        "huge.pb",
        BufReader::new(Cursor::new(&bytes)),
        Some(Format::Pprof),
        &opts,
        &mut t,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Limit {
                what: "string_table entry bytes (--max-line-bytes)",
                limit: 64,
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn explicit_text_formats_preserve_nul_compatibility_while_auto_routes_to_pprof() {
    let folded_nul = b"main;a\x00b 3\n";
    assert_eq!(flamediff_stat::detect_format(folded_nul), Format::Pprof);

    let mut t = FrameTable::new(NormalizeOptions::none());
    let p = parse_profile_reader(
        "nul.folded",
        BufReader::new(Cursor::new(folded_nul)),
        Some(Format::Collapsed),
        &ParseOptions::default(),
        &mut t,
    )
    .unwrap();
    let escaped = fold::to_folded(&p, &t).unwrap();
    assert!(!escaped.contains('\0'));
    assert!(escaped.contains('\u{2400}'));

    let perf_nul = b"app 1 1.000001: 10 cycles: \n\t 1000 foo\x00bar (/a)\n";
    assert_eq!(flamediff_stat::detect_format(perf_nul), Format::Pprof);
    let mut t2 = FrameTable::new(NormalizeOptions::none());
    let p2 = parse_profile_reader(
        "nul.perf",
        BufReader::new(Cursor::new(perf_nul)),
        Some(Format::PerfScript),
        &ParseOptions::default(),
        &mut t2,
    )
    .unwrap();
    let escaped2 = fold::to_folded(&p2, &t2).unwrap();
    assert!(!escaped2.contains('\0'));
    assert!(escaped2.contains('\u{2400}'));
}

#[test]
fn cli_handles_pipe_dev_zero_and_directory_inputs() {
    // (a) Named pipe (FIFO) fed in small chunks to `flamediff-stat fold`.
    let perf_path = manifest_dir().join("tests/fixtures/perf/workload-noinline.perf");
    let expected = bin().args(["fold"]).arg(&perf_path).output().unwrap();
    assert_eq!(expected.status.code(), Some(0));

    let fifo = std::env::temp_dir().join(format!("fds-fifo-{}", std::process::id()));
    let _fifo_guard = TempPathGuard(fifo.clone());
    let _ = std::fs::remove_file(&fifo);
    let mkfifo = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(mkfifo.success(), "mkfifo failed");

    let perf_bytes = std::fs::read(&perf_path).unwrap();
    let fifo_writer = fifo.clone();
    let writer = std::thread::spawn(move || {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(&fifo_writer)
            .unwrap();
        for chunk in perf_bytes.chunks(13) {
            f.write_all(chunk).unwrap();
        }
    });
    let fifo_out = bin().args(["fold"]).arg(&fifo).output().unwrap();
    writer.join().unwrap();
    assert_eq!(
        fifo_out.status.code(),
        Some(0),
        "fifo fold failed: {}",
        String::from_utf8_lossy(&fifo_out.stderr)
    );
    assert_eq!(fifo_out.stdout, expected.stdout);

    // (b) /dev/zero under --max-input-bytes 1024 exits 2 immediately.
    let zero_out = bin()
        .args(["fold", "--max-input-bytes", "1024", "/dev/zero"])
        .output()
        .unwrap();
    assert_eq!(zero_out.status.code(), Some(2));
    let zero_err = String::from_utf8_lossy(&zero_out.stderr);
    assert!(zero_err.contains("(--max-input-bytes)"), "{zero_err}");

    let zero_text = bin()
        .args([
            "fold",
            "--format",
            "collapsed",
            "--max-input-bytes",
            "1024",
            "/dev/zero",
        ])
        .output()
        .unwrap();
    assert_eq!(zero_text.status.code(), Some(2));
    let zero_text_err = String::from_utf8_lossy(&zero_text.stderr);
    assert!(
        zero_text_err.contains("(--max-input-bytes)"),
        "{zero_text_err}"
    );

    // (c) Directory path exits 2 with IO error.
    let dir_out = bin().args(["fold"]).arg(manifest_dir()).output().unwrap();
    assert_eq!(dir_out.status.code(), Some(2));
    let dir_err = String::from_utf8_lossy(&dir_out.stderr);
    assert!(!dir_err.trim().is_empty());
}

#[test]
fn streaming_25000_sample_perf_generator_without_materializing() {
    struct PerfGen {
        remaining: usize,
        cur: Vec<u8>,
        pos: usize,
    }
    impl PerfGen {
        fn new(samples: usize) -> Self {
            PerfGen {
                remaining: samples,
                cur: Vec::new(),
                pos: 0,
            }
        }
    }
    impl Read for PerfGen {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.cur.len() {
                if self.remaining == 0 {
                    return Ok(0);
                }
                let id = self.remaining;
                self.remaining -= 1;
                let leaf = id % 16;
                self.cur = format!(
                    "worker 42 {id}.000001: 1000 cycles:u: \n\t 10{leaf:02x} worker::leaf{leaf} (/bin/w)\n\t 1000 worker::main (/bin/w)\n\n"
                )
                .into_bytes();
                self.pos = 0;
            }
            let n = buf.len().min(self.cur.len() - self.pos);
            buf[..n].copy_from_slice(&self.cur[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }
    let mut table = FrameTable::new(NormalizeOptions::default());
    let p = parse_profile_reader(
        "gen.perf",
        BufReader::with_capacity(4096, PerfGen::new(25_000)),
        None,
        &ParseOptions::default(),
        &mut table,
    )
    .unwrap();
    assert_eq!(p.meta.format, Format::PerfScript);
    assert_eq!(p.meta.records, 25_000);
    assert_eq!(p.meta.total_weight, 25_000.0);
    assert_eq!(p.stacks.len(), 16);
}

mod props {
    use super::*;
    use proptest::prelude::*;

    struct ChunkedReader<'a> {
        data: &'a [u8],
        pos: usize,
        chunk: usize,
    }
    impl Read for ChunkedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.chunk).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn arbitrary_chunk_sizes_match_slice_parser(
            stacks in prop::collection::vec((prop::collection::vec("[a-z]{1,6}", 1..5), 1u32..500), 1..20),
            chunk in 1usize..64,
        ) {
            let mut text = String::new();
            for (frames, w) in &stacks {
                text.push_str(&format!("{} {}\n", frames.join(";"), w));
            }
            let bytes = text.as_bytes();
            let opts = ParseOptions::default();
            let mut t1 = FrameTable::new(NormalizeOptions::default());
            let mut t2 = FrameTable::new(NormalizeOptions::default());
            let a = parse_profile("p", bytes, None, &opts, &mut t1).unwrap();
            let r = BufReader::with_capacity(
                chunk,
                ChunkedReader {
                    data: bytes,
                    pos: 0,
                    chunk,
                },
            );
            let b = parse_profile_reader("p", r, None, &opts, &mut t2).unwrap();
            assert_profiles_equal(&a, &b, "prop");
        }

        #[test]
        fn arbitrary_bytes_never_panic_with_streaming_reader(
            bytes in prop::collection::vec(any::<u8>(), 0..512),
            chunk in 1usize..32,
        ) {
            let opts = ParseOptions::default();
            for fmt in [None, Some(Format::Collapsed), Some(Format::PerfScript), Some(Format::Pprof)] {
                let mut t = FrameTable::new(NormalizeOptions::default());
                let r = BufReader::with_capacity(
                    chunk,
                    ChunkedReader {
                        data: &bytes,
                        pos: 0,
                        chunk,
                    },
                );
                let _ = parse_profile_reader("fuzz", r, fmt, &opts, &mut t);
            }
        }
    }
}
