//! `perf script` text conformance.

mod common;

use common::*;
use flamediff_stat::parse::perf::{PerfOptions, PerfWeight};
use flamediff_stat::{Error, Format, Limits, ParseOptions};

fn opts() -> ParseOptions {
    ParseOptions::default()
}

fn with_perf(p: PerfOptions) -> ParseOptions {
    ParseOptions { perf: p, ..opts() }
}

fn folded(text: &str) -> String {
    folded_with(text.as_bytes(), Some(Format::PerfScript), &opts())
}

const DEFAULT_LAYOUT: &str = "\
app 4242 1000.000100:     250000 cycles:u: \n\
\t    55d0c8a1b2c3 _ZN3app4leaf17h0123456789abcdefE+0x13 (/work/app)\n\
\t    55d0c8a1b100 _ZN3app4main17h0123456789abcdefE+0x2f (/work/app)\n\
\t    7f0000001000 __libc_start_main+0x8a (/usr/lib/x86_64-linux-gnu/libc.so.6)\n\
\n\
app 4242 1000.000200:     500000 cycles:u: \n\
\t    55d0c8a1b100 _ZN3app4main17h0123456789abcdefE+0x2f (/work/app)\n\
\t    7f0000001000 __libc_start_main+0x8a (/usr/lib/x86_64-linux-gnu/libc.so.6)\n";

#[test]
fn default_fields_leaf_first_reversed_comm_root_eof_without_blank() {
    assert_eq!(
        folded(DEFAULT_LAYOUT),
        "app;__libc_start_main;app::main 1\napp;__libc_start_main;app::main;app::leaf 1\n"
    );
    let (p, _) = parse_with(DEFAULT_LAYOUT.as_bytes(), Some(Format::PerfScript), &opts()).unwrap();
    assert_eq!(p.meta.unit, "perf cycles:u samples");
    assert_eq!(p.meta.records, 2);
}

#[test]
fn period_weighting_and_missing_period() {
    let o = with_perf(PerfOptions {
        weight: PerfWeight::Period,
        ..PerfOptions::default()
    });
    assert_eq!(
        folded_with(DEFAULT_LAYOUT.as_bytes(), Some(Format::PerfScript), &o),
        "app;__libc_start_main;app::main 500000\napp;__libc_start_main;app::main;app::leaf 250000\n"
    );
    let no_period = "app 1 5.000001: cycles: \n\t 1000 main (/a)\n";
    assert!(matches!(
        parse_with(no_period.as_bytes(), Some(Format::PerfScript), &o),
        Err(Error::Parse { line: Some(1), .. })
    ));
    assert_eq!(folded(no_period), "app;main 1\n");
}

#[test]
fn custom_field_layout_without_time_or_dso() {
    // perf script -F comm,tid,period,event,ip,sym
    let text = "workload 9    4252595 cycles:u: \n\
\t    6385da8b1c51 hot\n\
\t    6385da8b276a main\n\n";
    assert_eq!(folded(text), "workload;main;hot 1\n");
    let o = with_perf(PerfOptions {
        weight: PerfWeight::Period,
        ..PerfOptions::default()
    });
    assert_eq!(
        folded_with(text.as_bytes(), Some(Format::PerfScript), &o),
        "workload;main;hot 4252595\n"
    );
}

#[test]
fn comm_with_spaces_tid_and_cpu_fields() {
    let text = "Web Content 1234/1240 [003] 12.500000: 250000 cpu-clock:pppH: \n\
\t 7f operator new(unsigned long)+0x1c (/usr/lib/libstdc++.so.6)\n\
\t 7e main (/work/a)\n";
    assert_eq!(
        folded(text),
        "Web Content;main;operator new(unsigned long) 1\n"
    );
    let no_comm = with_perf(PerfOptions {
        comm_root: false,
        ..PerfOptions::default()
    });
    assert_eq!(
        folded_with(text.as_bytes(), Some(Format::PerfScript), &no_comm),
        "main;operator new(unsigned long) 1\n"
    );
}

#[test]
fn mixed_events_are_rejected_unless_one_is_selected() {
    let text = "a 1 1.000001: 10 cycles: \n\t 10 f (/a)\n\na 1 1.000002: 20 instructions: \n\t 10 g (/a)\n";
    assert!(matches!(
        parse_with(text.as_bytes(), Some(Format::PerfScript), &opts()),
        Err(Error::Parse { line: Some(4), .. })
    ));
    let o = with_perf(PerfOptions {
        event: Some("instructions".into()),
        ..PerfOptions::default()
    });
    let (p, t) = parse_with(text.as_bytes(), Some(Format::PerfScript), &o).unwrap();
    assert_eq!(flamediff_stat::fold::to_folded(&p, &t).unwrap(), "a;g 1\n");
    assert_eq!(p.meta.skipped_records, 1);
}

#[test]
fn non_sample_records_are_counted_and_skipped() {
    let text = "a 1 [000] 0.999998: PERF_RECORD_COMM: a:1/1\n\na 1 [000] 0.999999: PERF_RECORD_LOST lost 12\n\na 1 1.000001: 10 cycles: \n\t 10 f (/a)\n";
    let (p, _) = parse_with(text.as_bytes(), Some(Format::PerfScript), &opts()).unwrap();
    assert_eq!(p.meta.skipped_records, 2);
    assert_eq!(p.meta.records, 1);
}

#[test]
fn srcline_lines_are_not_frames() {
    let text = "a 1 1.000001: 10 cycles: \n\t 10 f+0x1 (/a)\n  src/f.rs:12\n\t 20 main+0x2 (/a)\n  src/main.rs:3\n";
    assert_eq!(folded(text), "a;main;f 1\n");
}

#[test]
fn unknown_frames_and_samples_without_stacks() {
    let text = "a 1 1.000001: 10 cycles: \n\t ffffffff93600b90 [unknown] ([unknown])\n\t 794626c60533 [unknown] (/lib/ld.so)\n\na 1 1.000002: 10 cycles: \n";
    let (p, t) = parse_with(text.as_bytes(), Some(Format::PerfScript), &opts()).unwrap();
    assert_eq!(p.meta.unknown_weight, 1.0);
    assert_eq!(
        flamediff_stat::fold::to_folded(&p, &t).unwrap(),
        "a 1\na;[unknown];[unknown] 1\n"
    );
}

#[test]
fn frame_outside_block_and_empty_input_are_errors() {
    assert!(parse_with(b"\t 10 f (/a)\n", Some(Format::PerfScript), &opts()).is_err());
    assert!(parse_with(b"", Some(Format::PerfScript), &opts()).is_err());
    assert!(
        parse_with(
            b"a 1 1.0: 1 c: \n\t 1 \xff\n",
            Some(Format::PerfScript),
            &opts()
        )
        .is_err()
    );
}

#[test]
fn stack_depth_limit() {
    let mut text = String::from("a 1 1.000001: 10 cycles: \n");
    for i in 0..100 {
        text.push_str(&format!("\t {:x} f{i} (/a)\n", 0x1000 + i));
    }
    let o = ParseOptions {
        limits: Limits {
            max_stack_depth: 50,
            ..Limits::default()
        },
        ..opts()
    };
    assert!(matches!(
        parse_with(text.as_bytes(), Some(Format::PerfScript), &o),
        Err(Error::Limit { .. })
    ));
}

const REAL_INLINE: &str = include_str!("fixtures/perf/workload-inline.perf");
const REAL_NOINLINE: &str = include_str!("fixtures/perf/workload-noinline.perf");

#[test]
fn real_capture_with_inline_expansion_matches_no_inline_capture() {
    // Both fixtures are `perf script` of the same perf.data (40 samples of the Rust workload,
    // `--call-graph dwarf`, v0-mangled symbols), with and without `--no-inline`.
    let a = folded(REAL_INLINE);
    let b = folded(REAL_NOINLINE);
    assert_eq!(a, b);
    assert!(b.contains("fds_workload::round;fds_workload::hash_tokens;fds_workload::mix "));
    let total: u64 = b
        .lines()
        .map(|l| l.rsplit(' ').next().unwrap().parse::<u64>().unwrap())
        .sum();
    assert_eq!(total, 40);
}

#[test]
fn real_capture_keeping_inlined_frames() {
    let o = with_perf(PerfOptions {
        keep_inlined: true,
        ..PerfOptions::default()
    });
    let out = folded_with(REAL_INLINE.as_bytes(), Some(Format::PerfScript), &o);
    assert!(out.lines().count() >= folded(REAL_NOINLINE).lines().count());
    assert!(out.contains("(inlined)") || out.contains("closure"));
}

#[test]
fn autodetects_perf_script() {
    assert_eq!(
        flamediff_stat::detect_format(REAL_NOINLINE.as_bytes()),
        Format::PerfScript
    );
    assert_eq!(
        flamediff_stat::detect_format(DEFAULT_LAYOUT.as_bytes()),
        Format::PerfScript
    );
    assert_eq!(
        flamediff_stat::detect_format(b"# c\n\nmain;a 1\nmain;b 2\n"),
        Format::Collapsed
    );
    assert_eq!(
        folded_with(DEFAULT_LAYOUT.as_bytes(), None, &opts()),
        folded(DEFAULT_LAYOUT)
    );
}

mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]
        #[test]
        fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
            let _ = parse_with(&bytes, Some(Format::PerfScript), &opts());
        }

        #[test]
        fn mutations_of_a_real_capture_never_panic(
            start in 0usize..20_000,
            len in 0usize..4_000,
            flips in prop::collection::vec((0usize..4_000, any::<u8>()), 0..8),
        ) {
            let src = REAL_NOINLINE.as_bytes();
            let s = start.min(src.len());
            let mut b = src[s..(s + len).min(src.len())].to_vec();
            for (i, x) in flips {
                if !b.is_empty() { let n = b.len(); b[i % n] ^= x; }
            }
            let _ = parse_with(&b, Some(Format::PerfScript), &opts());
            let _ = parse_with(&b, None, &opts());
        }
    }
}

#[test]
fn recursion_returning_to_one_call_site_keeps_every_frame() {
    // three physical frames share a return address: they are three stack entries
    let text = "app 1 1.000001: 10 cycles: \n\t 30 rec+0x5 (/a)\n\t 20 rec+0x9 (/a)\n\t 20 rec+0x9 (/a)\n\t 10 main (/a)\n";
    assert_eq!(folded(text), "app;main;rec;rec;rec 1\n");
}

#[test]
fn side_band_records_with_a_comm_time_prefix_are_skipped() {
    let text = "app 1 1.000001: 10 cycles: \n\t 10 f (/a)\n\n\
app     1 [000] 1.000002: PERF_RECORD_LOST lost 5\n\n\
app     1 [000] 1.000003: PERF_RECORD_COMM: app:1/1\n\n\
app 1 1.000004: 10 cycles: \n\t 10 g (/a)\n";
    let (p, t) = parse_with(text.as_bytes(), Some(Format::PerfScript), &opts()).unwrap();
    assert_eq!(p.meta.skipped_records, 2);
    assert_eq!(
        flamediff_stat::fold::to_folded(&p, &t).unwrap(),
        "app;f 1\napp;g 1\n"
    );
}

#[test]
fn inline_groups_are_bounded_by_the_stack_limit() {
    let mut text = String::from("a 1 1.000001: 10 cycles: \n");
    for i in 0..200 {
        text.push_str(&format!("\t 1000 f{i} (inlined)\n"));
    }
    let o = ParseOptions {
        limits: Limits {
            max_stack_depth: 50,
            ..Limits::default()
        },
        ..opts()
    };
    assert!(matches!(
        parse_with(text.as_bytes(), Some(Format::PerfScript), &o),
        Err(Error::Limit { .. })
    ));
}

#[test]
fn recursion_with_inline_lines_between_entries_keeps_every_physical_frame() {
    let text = "app 1 1.000001: 10 cycles: \n\t 20 rec+0x9 (/a)\n\t 20 helper+0x9 (inlined)\n\t 20 rec+0x9 (/a)\n\t 20 rec+0x9 (/a)\n\t 10 main (/a)\n";
    assert_eq!(folded(text), "app;main;rec;rec;rec 1\n");
}

#[test]
fn a_command_named_like_a_record_type_is_still_a_sample() {
    for comm in ["PERF_RECORD_app", "PERF_RECORD_APP", "PERF_RECORD_LOST"] {
        let text = format!("{comm} 7 1.000001: 10 cycles: \n\t 10 f (/a)\n");
        assert_eq!(folded(&text), format!("{comm};f 1\n"));
    }
}

#[test]
fn periods_beyond_exact_range_are_rejected() {
    let o = with_perf(PerfOptions {
        weight: PerfWeight::Period,
        ..PerfOptions::default()
    });
    let text = "a 1 1.000001: 9007199254740993 cycles: \n\t 10 f (/a)\n";
    assert!(parse_with(text.as_bytes(), Some(Format::PerfScript), &o).is_err());
}

#[test]
fn record_like_commands_without_time_or_event_fields_stay_samples() {
    // perf script -F comm,tid,ip,sym
    let text = "PERF_RECORD_APP 1\n\t 10 f\n\nworkload 1\n\t 10 g\n";
    assert_eq!(folded(text), "PERF_RECORD_APP;f 1\nworkload;g 1\n");
    // without call chains
    let text = "PERF_RECORD_APP 1\n\nworkload 1\n";
    assert_eq!(folded(text), "PERF_RECORD_APP 1\nworkload 1\n");
}

#[test]
fn headers_with_cpu_or_spaces_are_samples_even_when_named_like_records() {
    let text = "workload 2 [000]\n\nPERF_RECORD_APP 1 [000]\n\nmy PERF_RECORD_LOST tool 3 [001]\n";
    let o = with_perf(PerfOptions {
        comm_root: true,
        ..PerfOptions::default()
    });
    let (p, _) = parse_with(text.as_bytes(), Some(Format::PerfScript), &o).unwrap();
    assert_eq!(p.meta.records, 3);
    assert_eq!(p.meta.skipped_records, 0);
}
