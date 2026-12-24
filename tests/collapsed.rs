//! Folded/collapsed stack parsing contract.

use flamediff_stat::{
    Error, Format, FrameTable, ParseOptions, Profile, normalize::NormalizeOptions, parse_profile,
};

fn parse(text: &str) -> Result<(Profile, FrameTable), Error> {
    let mut table = FrameTable::new(NormalizeOptions::default());
    let p = parse_profile(
        "t.folded",
        text.as_bytes(),
        Some(Format::Collapsed),
        &ParseOptions::default(),
        &mut table,
    )?;
    Ok((p, table))
}

fn folded(text: &str) -> String {
    let (p, t) = parse(text).expect("parse");
    flamediff_stat::fold::to_folded(&p, &t).unwrap()
}

#[test]
fn basic_stacks_and_duplicates_are_summed() {
    let (p, t) = parse("main;a;b 3\nmain;a 2\nmain;a;b 4\n").unwrap();
    assert_eq!(p.meta.total_weight, 9.0);
    assert_eq!(p.meta.records, 3);
    assert_eq!(p.meta.unit, "samples");
    assert_eq!(p.stacks.len(), 2);
    assert_eq!(
        flamediff_stat::fold::to_folded(&p, &t).unwrap(),
        "main;a 2\nmain;a;b 7\n"
    );
}

#[test]
fn comments_blank_lines_crlf_tabs_and_spaces_in_frames() {
    let out = folded("# comment\n\r\nmain;operator new(unsigned long) 5\r\nmain;x\t2\n\n");
    assert_eq!(out, "main;operator new(unsigned long) 5\nmain;x 2\n");
}

#[test]
fn missing_trailing_newline_is_fine() {
    assert_eq!(folded("a;b 1"), "a;b 1\n");
}

#[test]
fn decimal_weights_are_accepted_and_printed_exactly() {
    assert_eq!(folded("a 1.5\na 0.25\n"), "a 1.75\n");
}

#[test]
fn bad_weights_are_rejected_with_line_numbers() {
    for (text, line) in [
        ("a 1\nb -1\n", 2),
        ("a nan\n", 1),
        ("a inf\n", 1),
        ("a 1e3\n", 1),
        ("a +3\n", 1),
        ("a 9007199254740993\n", 1),
        ("a 9007199254740993.0\n", 1),
        ("a 9007199254740992.5\n", 1),
        ("a\n", 1),
        ("a;;b 1\n", 1),
        ("a; 1\n", 1),
    ] {
        match parse(text) {
            Err(Error::Parse { line: Some(l), .. }) => assert_eq!(l, line, "{text:?}"),
            other => panic!("expected parse error at line {line} for {text:?}, got {other:?}"),
        }
    }
}

#[test]
fn total_beyond_exact_float_range_is_rejected() {
    let text = "a 9007199254740000\nb 9007199254740000\n";
    assert!(matches!(parse(text), Err(Error::Parse { .. })));
}

#[test]
fn zero_weight_lines_are_kept_out_of_totals() {
    let (p, _) = parse("a 0\nb 2\n").unwrap();
    assert_eq!(p.meta.total_weight, 2.0);
}

#[test]
fn normalization_merges_hash_variants_into_one_stack() {
    let out = folded(
        "main;_ZN3app4work17h1111111111111111E 2\nmain;_ZN3app4work17h2222222222222222E 3\n",
    );
    assert_eq!(out, "main;app::work 5\n");
}

#[test]
fn fold_is_idempotent() {
    let once = folded("z;y 1\nmain;a;b 2\nmain;memcpy.cold 1\nmain;memcpy 1\n");
    let twice = folded(&once);
    assert_eq!(once, twice);
    assert_eq!(once, "main;a;b 2\nmain;memcpy 2\nz;y 1\n");
}

#[test]
fn stack_depth_limit_is_enforced() {
    let deep = format!("{} 1\n", vec!["f"; 70_000].join(";"));
    assert!(matches!(parse(&deep), Err(Error::Limit { .. })));
}

#[test]
fn invalid_utf8_is_an_error_not_a_panic() {
    let mut table = FrameTable::new(NormalizeOptions::default());
    let r = parse_profile(
        "bad",
        b"a;\xff\xfe 1\n",
        Some(Format::Collapsed),
        &ParseOptions::default(),
        &mut table,
    );
    assert!(matches!(r, Err(Error::Parse { .. })));
}

#[test]
fn empty_stack_lines_count_as_unknown() {
    let (p, t) = parse("main;f 2\n 3\n").unwrap();
    assert_eq!(p.meta.unknown_weight, 3.0);
    assert_eq!(
        flamediff_stat::fold::to_folded(&p, &t).unwrap(),
        "[unknown] 3\nmain;f 2\n"
    );
}

#[test]
fn unknown_leaf_weight_is_reported() {
    let (p, _) = parse("main;[unknown] 3\nmain;f 1\n").unwrap();
    assert_eq!(p.meta.unknown_weight, 3.0);
}

mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]
        #[test]
        fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
            let mut table = FrameTable::new(NormalizeOptions::default());
            let _ = parse_profile("x", &bytes, Some(Format::Collapsed), &ParseOptions::default(), &mut table);
        }

        #[test]
        fn generated_profiles_round_trip(
            stacks in prop::collection::vec((prop::collection::vec("[a-z]{1,6}", 1..6), 1u32..1000), 1..30)
        ) {
            let mut text = String::new();
            for (f, w) in &stacks {
                text.push_str(&format!("{} {}\n", f.join(";"), w));
            }
            let total: u64 = stacks.iter().map(|(_, w)| u64::from(*w)).sum();
            let (p, _) = parse(&text).unwrap();
            prop_assert_eq!(p.meta.total_weight, total as f64);
            let once = folded(&text);
            prop_assert_eq!(folded(&once), once);
        }
    }
}

#[test]
fn py_spy_output_starting_with_an_empty_stack_is_detected_as_folded() {
    let text = b" 1\n<module> (w.py:93);main (w.py:88) 4\n";
    assert_eq!(flamediff_stat::detect_format(text), Format::Collapsed);
}

#[test]
fn fold_escapes_separators_and_control_characters_from_other_formats() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let f = table.intern_raw("t", "a;b\u{1b}[31m").unwrap();
    let p = Profile::from_stacks("x", Format::Pprof, "samples", &[(vec![f], 2.0)]).unwrap();
    let out = flamediff_stat::fold::to_folded(&p, &table).unwrap();
    assert_eq!(
        out,
        format!(
            "{}\na\u{204F}b\u{241B}[31m 2\n",
            flamediff_stat::fold::ESCAPE_HEADER
        )
    );
    assert!(!out.contains('\u{1b}'));
    // folding the output again is stable
    let mut t2 = FrameTable::new(NormalizeOptions::none());
    let again = flamediff_stat::parse_profile(
        "y",
        out.as_bytes(),
        Some(Format::Collapsed),
        &ParseOptions::default(),
        &mut t2,
    )
    .unwrap();
    assert_eq!(flamediff_stat::fold::to_folded(&again, &t2).unwrap(), out);
}

#[test]
fn fold_refuses_names_that_collide_after_escaping() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let a = table.intern_raw("t", "a;b").unwrap();
    let b = table.intern_raw("t", "a\u{204F}b").unwrap();
    let x = table.intern_raw("t", "x").unwrap();
    let y = table.intern_raw("t", "y").unwrap();
    // different stacks, different positions: still rejected, the encoding must stay one-to-one
    let p = Profile::from_stacks(
        "x",
        Format::Pprof,
        "samples",
        &[(vec![a, x], 1.0), (vec![b, y], 1.0)],
    )
    .unwrap();
    assert!(matches!(
        flamediff_stat::fold::to_folded(&p, &table),
        Err(Error::Input(_))
    ));
}

#[test]
fn merging_beyond_exact_range_is_an_error() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let f = table.intern_raw("t", "a").unwrap();
    let big = 5_000_000_000_000_000.0;
    let a = Profile::from_stacks("a", Format::Collapsed, "samples", &[(vec![f], big)]).unwrap();
    let b = Profile::from_stacks("b", Format::Collapsed, "samples", &[(vec![f], big)]).unwrap();
    assert!(flamediff_stat::fold::merge(&[a, b]).unwrap().is_err());
}

#[test]
fn hostile_bracket_runs_normalize_in_linear_time() {
    let name = format!("{}x", "a[".repeat(200_000));
    let t = std::time::Instant::now();
    let _ =
        flamediff_stat::normalize::normalize_symbol(&name[..60_000], &NormalizeOptions::default());
    let chain = format!("f{}", ".cold".repeat(10_000));
    let _ = flamediff_stat::normalize::normalize_symbol(&chain, &NormalizeOptions::default());
    assert!(t.elapsed().as_secs_f64() < 2.0, "{:?}", t.elapsed());
}

#[test]
fn ordinary_folded_files_keep_escape_characters_literally() {
    let (p, t) = parse("main;a\u{204F}b 3\n").unwrap();
    let id = t.lookup("a\u{204F}b").expect("literal name kept");
    assert!(p.stacks.keys().any(|k| k.contains(&id)));
}
