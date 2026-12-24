//! pprof protobuf conformance.

mod common;

use common::*;
use flamediff_stat::parse::pprof::{PprofOptions, SampleTypeSelect};
use flamediff_stat::{Error, Format, Limits, ParseOptions};

const EXPECTED_CPU: &str = "main.main;main.work 10000000\n\
main.main;main.work;main.cold 20000000\n\
main.main;main.work;main.hot 50000000\n";

fn opts() -> ParseOptions {
    ParseOptions::default()
}

fn folded(bytes: &[u8]) -> String {
    folded_with(bytes, Some(Format::Pprof), &opts())
}

fn err(bytes: &[u8]) -> Error {
    match parse_with(bytes, Some(Format::Pprof), &opts()) {
        Ok(_) => panic!("expected an error"),
        Err(e) => e,
    }
}

#[test]
fn default_type_is_last_and_inline_lines_are_caller_first() {
    let pb = Pb::sample_profile();
    assert_eq!(folded(&pb.encode()), EXPECTED_CPU);
    let (p, _) = parse_with(&pb.encode(), Some(Format::Pprof), &opts()).unwrap();
    assert_eq!(p.meta.unit, "pprof cpu/nanoseconds");
    assert_eq!(p.meta.records, 3);
}

#[test]
fn sample_type_by_name_index_and_default_field() {
    let pb = Pb::sample_profile();
    let by_name = ParseOptions {
        pprof: PprofOptions {
            sample_type: SampleTypeSelect::Name("samples".into()),
        },
        ..opts()
    };
    let out = folded_with(&pb.encode(), Some(Format::Pprof), &by_name);
    assert_eq!(
        out,
        "main.main;main.work 1\nmain.main;main.work;main.cold 2\nmain.main;main.work;main.hot 5\n"
    );
    let by_index = ParseOptions {
        pprof: PprofOptions {
            sample_type: SampleTypeSelect::Index(0),
        },
        ..opts()
    };
    assert_eq!(
        folded_with(&pb.encode(), Some(Format::Pprof), &by_index),
        out
    );
    let mut with_default = pb.clone();
    let st = with_default.s("samples");
    with_default.default_sample_type = Some(st);
    assert_eq!(folded(&with_default.encode()), out);

    let bad = ParseOptions {
        pprof: PprofOptions {
            sample_type: SampleTypeSelect::Index(5),
        },
        ..opts()
    };
    assert!(parse_with(&pb.encode(), Some(Format::Pprof), &bad).is_err());
}

#[test]
fn packed_unpacked_and_field_order_are_equivalent() {
    let base = Pb::sample_profile();
    for packed in [false, true] {
        for strings_first in [false, true] {
            let mut pb = base.clone();
            pb.packed = packed;
            pb.strings_first = strings_first;
            assert_eq!(
                folded(&pb.encode()),
                EXPECTED_CPU,
                "packed={packed} first={strings_first}"
            );
        }
    }
}

#[test]
fn unknown_fields_of_every_scalar_wire_type_are_skipped() {
    let mut pb = Pb::sample_profile();
    let mut extra = Vec::new();
    int_field(&mut extra, 9, 123); // time_nanos
    key(&mut extra, 99, 1);
    extra.extend_from_slice(&[0; 8]);
    key(&mut extra, 98, 5);
    extra.extend_from_slice(&[0; 4]);
    bytes_field(&mut extra, 3, b"\x08\x01"); // mapping
    bytes_field(&mut extra, 97, b"opaque");
    pb.extra = extra;
    assert_eq!(folded(&pb.encode()), EXPECTED_CPU);
}

#[test]
fn groups_and_malformed_wire_data_are_rejected() {
    let good = Pb::sample_profile().encode();
    let mut group = good.clone();
    key(&mut group, 50, 3);
    assert!(matches!(err(&group), Error::Parse { .. }));

    let mut overflow = good.clone();
    key(&mut overflow, 9, 0);
    overflow.extend_from_slice(&[0xff; 10]);
    overflow.push(0x01);
    assert!(matches!(err(&overflow), Error::Parse { .. }));

    let mut long = good.clone();
    key(&mut long, 97, 2);
    varint(&mut long, 1 << 40);
    assert!(matches!(err(&long), Error::Parse { .. }));

    let mut trunc = good.clone();
    trunc.truncate(good.len() - 3);
    assert!(parse_with(&trunc, Some(Format::Pprof), &opts()).is_err());

    let mut field0 = good;
    field0.push(0x00);
    assert!(matches!(err(&field0), Error::Parse { .. }));
}

#[test]
fn reference_and_value_errors_are_rejected() {
    let base = Pb::sample_profile();
    let mut cases: Vec<(&str, Pb)> = Vec::new();

    let mut p = base.clone();
    p.functions[0].1 = 999;
    cases.push(("string index out of range", p));

    let mut p = base.clone();
    p.functions.push((1, 1));
    cases.push(("duplicate function id", p));

    let mut p = base.clone();
    p.locations.push((2, vec![1]));
    cases.push(("duplicate location id", p));

    let mut p = base.clone();
    p.locations[0].1 = vec![77];
    cases.push(("missing function", p));

    let mut p = base.clone();
    p.samples[0].0 = vec![55];
    cases.push(("missing location", p));

    let mut p = base.clone();
    p.samples[0].1 = vec![1];
    cases.push(("value arity", p));

    let mut p = base.clone();
    p.samples[0].1 = vec![1, -5];
    cases.push(("negative value", p));

    let mut p = base.clone();
    p.functions[0].0 = 0;
    cases.push(("function id 0", p));

    let mut p = base.clone();
    p.locations[0].0 = 0;
    cases.push(("location id 0", p));

    let mut p = base.clone();
    p.strings[0] = "x".into();
    cases.push(("string_table[0]", p));

    let mut p = base;
    p.sample_types.clear();
    for s in &mut p.samples {
        s.1.clear();
    }
    cases.push(("no sample types", p));

    for (what, pb) in cases {
        assert!(
            parse_with(&pb.encode(), Some(Format::Pprof), &opts()).is_err(),
            "{what} must be rejected"
        );
    }
}

#[test]
fn locations_without_lines_are_unknown_and_reported() {
    let mut pb = Pb::sample_profile();
    pb.locations[3].1.clear(); // location 4 (cold) loses its lines
    let (p, t) = parse_with(&pb.encode(), Some(Format::Pprof), &opts()).unwrap();
    assert_eq!(p.meta.unknown_weight, 20_000_000.0);
    assert!(
        flamediff_stat::fold::to_folded(&p, &t)
            .unwrap()
            .contains("main.main;main.work;[unknown] 20000000")
    );
}

#[test]
fn gzip_single_and_concatenated_members() {
    let raw = Pb::sample_profile().encode();
    assert_eq!(folded(&gzip(&raw)), EXPECTED_CPU);
    // Concatenated protobuf messages merge; concatenated gzip members decode to their concatenation.
    let (a, b) = raw.split_at(raw.len() / 2);
    let mut two = gzip(a);
    two.extend_from_slice(&gzip(b));
    // The split may land inside a field, so compare against parsing the joined raw bytes.
    let joined = parse_with(&raw, Some(Format::Pprof), &opts()).is_ok();
    assert_eq!(
        parse_with(&two, Some(Format::Pprof), &opts()).is_ok(),
        joined
    );
    let mut msgs = gzip(&raw);
    msgs.extend_from_slice(&gzip(&[]));
    assert_eq!(folded(&msgs), EXPECTED_CPU);
}

#[test]
fn gzip_truncation_corruption_and_trailing_garbage_are_errors() {
    let gz = gzip(&Pb::sample_profile().encode());
    let mut truncated = gz.clone();
    truncated.truncate(gz.len() - 6);
    assert!(parse_with(&truncated, Some(Format::Pprof), &opts()).is_err());

    let mut bad_crc = gz.clone();
    let n = bad_crc.len();
    bad_crc[n - 8] ^= 0xff;
    assert!(parse_with(&bad_crc, Some(Format::Pprof), &opts()).is_err());

    let mut trailing = gz;
    trailing.extend_from_slice(b"garbage!");
    assert!(parse_with(&trailing, Some(Format::Pprof), &opts()).is_err());
}

#[test]
fn decompression_is_capped() {
    let mut pb = Pb::sample_profile();
    pb.extra = {
        let mut e = Vec::new();
        bytes_field(&mut e, 97, &vec![0u8; 1 << 20]);
        e
    };
    let gz = gzip(&pb.encode());
    assert!(gz.len() < 8 << 10, "a compressible megabyte");
    let capped = ParseOptions {
        limits: Limits {
            max_decompressed_bytes: 64 << 10,
            ..Limits::default()
        },
        ..opts()
    };
    assert!(matches!(
        parse_with(&gz, Some(Format::Pprof), &capped),
        Err(Error::Limit { .. })
    ));
    assert!(parse_with(&gz, Some(Format::Pprof), &opts()).is_ok());
}

#[test]
fn autodetects_gzip_and_raw_protobuf() {
    let raw = Pb::sample_profile().encode();
    assert_eq!(flamediff_stat::detect_format(&raw), Format::Pprof);
    assert_eq!(flamediff_stat::detect_format(&gzip(&raw)), Format::Pprof);
    assert_eq!(folded_with(&gzip(&raw), None, &opts()), EXPECTED_CPU);
}

mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]
        #[test]
        fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
            let _ = parse_with(&bytes, Some(Format::Pprof), &opts());
        }

        #[test]
        fn mutations_of_a_valid_profile_never_panic(
            cut in 0usize..400,
            flips in prop::collection::vec((0usize..400, any::<u8>()), 0..6),
            gz in any::<bool>(),
        ) {
            let mut b = Pb::sample_profile().encode();
            if gz { b = gzip(&b); }
            for (i, x) in flips {
                if !b.is_empty() { let n = b.len(); b[i % n] ^= x; }
            }
            b.truncate(cut.min(b.len()));
            let _ = parse_with(&b, Some(Format::Pprof), &opts());
        }
    }
}

#[test]
fn go_profiles_keep_suffix_like_names_native_profiles_do_not() {
    let go = Pb::sample_profile();
    assert!(folded(&go.encode()).contains("main.main;main.work;main.cold 20000000"));
    let mut native = Pb::sample_profile();
    let cc = native.s("/src/lib.cc");
    native.filename = Some(cc);
    let renamed = ["main.isra.0", "work.constprop.0", "hot.cold", "cold.part.2"];
    for (i, n) in renamed.iter().enumerate() {
        native.functions[i].1 = native.s(n);
    }
    assert_eq!(
        folded(&native.encode()),
        "main;work 10000000\nmain;work;cold 20000000\nmain;work;hot 50000000\n"
    );
}

/// Parse `go tool pprof -traces` output into root-first folded stacks with nanosecond values.
fn traces_to_folded(text: &str) -> std::collections::BTreeMap<String, (f64, u32)> {
    let mut out = std::collections::BTreeMap::new();
    for block in text.split("-----------+-------------------------------------------------------") {
        let mut frames = Vec::new();
        let mut value = None;
        for line in block.lines() {
            let t = line.trim();
            if t.is_empty() || !line.starts_with(' ') {
                continue;
            }
            let name = if value.is_none() {
                let (v, rest) = t.split_once(char::is_whitespace).unwrap();
                let (num, mul) = if let Some(n) = v.strip_suffix("ms") {
                    (n, 1e6)
                } else if let Some(n) = v.strip_suffix("us") {
                    (n, 1e3)
                } else if let Some(n) = v.strip_suffix("ns") {
                    (n, 1.0)
                } else {
                    (v.strip_suffix('s').unwrap(), 1e9)
                };
                value = Some(num.parse::<f64>().unwrap() * mul);
                rest.trim()
            } else {
                t
            };
            frames.push(name.trim_end_matches(" (inline)").to_string());
        }
        if let Some(v) = value {
            frames.reverse();
            let e = out.entry(frames.join("\u{1f}")).or_insert((0.0, 0));
            e.0 += v;
            e.1 += 1;
        }
    }
    out
}

#[test]
fn real_go_profile_matches_go_tool_pprof_traces() {
    // Recorded with Go 1.24 runtime/pprof (bench/record.sh); the reference is
    // `go tool pprof -traces` on the same file (bench/record.sh), with the timestamp line removed.
    let pb = include_bytes!("fixtures/pprof/go-workload-cpu.pb.gz");
    let want = traces_to_folded(include_str!("fixtures/pprof/go-workload-cpu.traces.txt"));
    let opts = ParseOptions {
        ..ParseOptions::default()
    };
    let mut table =
        flamediff_stat::FrameTable::new(flamediff_stat::normalize::NormalizeOptions::none());
    let p = flamediff_stat::parse_profile("go", pb, None, &opts, &mut table).unwrap();
    assert_eq!(p.meta.unit, "pprof cpu/nanoseconds");
    let got: std::collections::BTreeMap<String, f64> = flamediff_stat::fold::to_folded(&p, &table)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| {
            let (s, w) = l.rsplit_once(' ').unwrap();
            // fold writes `;` inside names (Go generic shapes contain it) as U+204F
            let frames: Vec<String> = s.split(';').map(|f| f.replace('\u{204F}', ";")).collect();
            (frames.join("\u{1f}"), w.parse::<f64>().unwrap())
        })
        .collect();
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        want.keys().collect::<Vec<_>>(),
        "same set of stacks"
    );
    for (k, (v, blocks)) in &want {
        // -traces prints each sample rounded to 0.01 ms (e.g. 14.08ms); allow that per block.
        let g = got[k];
        assert!(
            (g - v).abs() <= f64::from(*blocks) * 5_000.0 + 1.0,
            "{k}: {g} vs {v}"
        );
    }
    let total: f64 = got.values().sum();
    assert!(total > 3.0e9, "about 3.3 s of CPU recorded, got {total}");
}

#[test]
fn packed_fields_are_bounded_while_decoding() {
    let mut pb = Pb::sample_profile();
    pb.packed = true;
    pb.samples[0].0 = vec![1; 500];
    let o = ParseOptions {
        limits: Limits {
            max_stack_depth: 100,
            ..Limits::default()
        },
        ..ParseOptions::default()
    };
    assert!(matches!(
        parse_with(&pb.encode(), Some(Format::Pprof), &o),
        Err(Error::Limit { .. })
    ));
}

#[test]
fn every_sample_column_is_validated() {
    let mut pb = Pb::sample_profile();
    pb.samples[0].1 = vec![-1, 50_000_000]; // negative in the unselected column
    assert!(parse_with(&pb.encode(), Some(Format::Pprof), &opts()).is_err());
}

#[test]
fn frame_ids_and_output_are_deterministic_across_processes() {
    // Separate processes get differently seeded hash maps; reports must still be identical.
    let corpus = std::path::PathBuf::from(manifest_dir()).join("bench/corpus/pprof");
    let run = || {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_flamediff-stat"));
        cmd.arg("compare").arg("-b");
        for i in 1..=6 {
            cmd.arg(corpus.join(format!("base-{i:02}.pb.gz")));
        }
        cmd.arg("-c");
        for i in 1..=6 {
            cmd.arg(corpus.join(format!("slow10-{i:02}.pb.gz")));
        }
        cmd.args(["--json", "-", "--bootstrap", "300"]);
        cmd.output().unwrap().stdout
    };
    let first = run();
    for _ in 0..3 {
        assert_eq!(run(), first);
    }
}

#[test]
fn values_beyond_exact_range_and_bad_filenames_are_rejected() {
    let mut pb = Pb::sample_profile();
    pb.samples[0].1 = vec![1, 9_007_199_254_740_993];
    assert!(parse_with(&pb.encode(), Some(Format::Pprof), &opts()).is_err());
    // one function with a valid .go file, another with a filename index out of range
    let mut pb = Pb::sample_profile();
    pb.functions.push((9, 1));
    let mut bytes = pb.encode();
    let mut f = Vec::new();
    int_field(&mut f, 1, 10);
    int_field(&mut f, 2, 1);
    int_field(&mut f, 4, 9999);
    bytes_field(&mut bytes, 5, &f);
    for _ in 0..20 {
        assert!(parse_with(&bytes, Some(Format::Pprof), &opts()).is_err());
    }
}

#[test]
fn decoded_elements_are_budgeted() {
    let pb = Pb::sample_profile();
    let o = ParseOptions {
        limits: Limits {
            max_pprof_elements: 10,
            ..Limits::default()
        },
        ..ParseOptions::default()
    };
    assert!(matches!(
        parse_with(&pb.encode(), Some(Format::Pprof), &o),
        Err(Error::Limit { .. })
    ));
}

/// The package directory at run time (cargo sets it for every test process). Unlike the
/// compile-time `env!`, this stays right when a shared target directory reuses a test binary
/// built from another checkout of the same sources.
fn manifest_dir() -> String {
    std::env::var("CARGO_MANIFEST_DIR").expect("run the tests through cargo")
}
