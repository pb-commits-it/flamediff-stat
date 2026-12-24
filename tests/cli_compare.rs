//! End-to-end `compare` and `aa` on the recorded corpus.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_flamediff-stat"))
}

fn corpus(source: &str, variant: &str, range: std::ops::RangeInclusive<u32>) -> Vec<PathBuf> {
    let ext = if source == "pprof" { "pb.gz" } else { "folded" };
    range
        .map(|i| {
            PathBuf::from(manifest_dir())
                .join("bench/corpus")
                .join(source)
                .join(format!("{variant}-{i:02}.{ext}"))
        })
        .collect()
}

#[test]
fn compare_flags_the_injected_regression_and_exits_1() {
    let out = bin()
        .arg("compare")
        .arg("-b")
        .args(corpus("perf", "base", 1..=20))
        .arg("-c")
        .args(corpus("perf", "slow10", 1..=20))
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("▲ origin"), "{stdout}");
    assert!(
        stdout.contains("fds_workload::hash_tokens › fds_workload::mix"),
        "{stdout}"
    );
}

#[test]
fn compare_json_to_stdout() {
    let out = bin()
        .arg("compare")
        .arg("-b")
        .args(corpus("pyspy", "base", 1..=10))
        .arg("-c")
        .args(corpus("pyspy", "base", 11..=20))
        .args(["--json", "-"])
        .output()
        .unwrap();
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.starts_with("{\n  \"schema\": 1,"), "{s}");
    assert!(s.contains("\"verdict\": \"unchanged\""));
    assert!(s.trim_end().ends_with('}'));
    let depth = s.chars().fold(0i32, |d, c| match c {
        '{' | '[' => d + 1,
        '}' | ']' => d - 1,
        _ => d,
    });
    assert_eq!(depth, 0);
}

#[test]
fn mixed_formats_with_different_units_exit_2() {
    let mut cmd = bin();
    cmd.arg("compare")
        .arg("-b")
        .args(corpus("pprof", "base", 1..=3))
        .arg("-c")
        .args(corpus("pyspy", "base", 1..=3));
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("different things"));
}

#[test]
fn aa_reports_false_positive_count() {
    let out = bin()
        .arg("aa")
        .arg("-r")
        .args(corpus("pprof", "base", 1..=20))
        .args(["--splits", "20", "--bootstrap", "500"])
        .output()
        .unwrap();
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(
        s.contains("A/A self-check: 20 runs, 20 random 10 vs 10 splits"),
        "{s}"
    );
    assert!(s.contains("false positives:"), "{s}");
    assert!(matches!(out.status.code(), Some(0) | Some(1)));
}

#[test]
fn bad_option_values_exit_2() {
    for args in [
        vec!["--min-delta", "150%"],
        vec!["--min-weight", "abc"],
        vec!["--metric", "nope"],
    ] {
        let out = bin()
            .arg("compare")
            .arg("-b")
            .args(corpus("perf", "base", 1..=2))
            .arg("-c")
            .args(corpus("perf", "base", 3..=4))
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn every_limit_named_in_an_error_is_a_cli_option() {
    let out = bin()
        .arg("compare")
        .arg("-b")
        .args(corpus("pprof", "base", 1..=2))
        .arg("-c")
        .args(corpus("pprof", "base", 3..=4))
        .args(["--max-pprof-elements", "10"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("limit exceeded") && err.contains("--max-pprof-elements"),
        "{err}"
    );
    let src = std::fs::read_to_string(format!("{}/src/cli.rs", manifest_dir())).unwrap();
    for lib in [
        "src/limits.rs",
        "src/parse/pprof.rs",
        "src/parse/perf.rs",
        "src/parse/collapsed.rs",
        "src/compare.rs",
        "src/report.rs",
        "src/svg.rs",
        "src/tree.rs",
        "src/profile.rs",
    ] {
        let text = std::fs::read_to_string(format!("{}/{lib}", manifest_dir())).unwrap();
        for (i, _) in text.match_indices("(--max-") {
            let flag: String = text[i + 1..]
                .chars()
                .take_while(|c| *c == '-' || c.is_ascii_alphanumeric())
                .collect();
            let field = flag.trim_start_matches("--").replace('-', "_");
            assert!(
                src.contains(&format!("    {field}: ")),
                "{lib}: {flag} has no CLI option"
            );
        }
    }
}

/// The package directory at run time (cargo sets it for every test process). Unlike the
/// compile-time `env!`, this stays right when a shared target directory reuses a test binary
/// built from another checkout of the same sources.
fn manifest_dir() -> String {
    std::env::var("CARGO_MANIFEST_DIR").expect("run the tests through cargo")
}
