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
    let mut rs_files = Vec::new();
    let mut dirs = vec![PathBuf::from(manifest_dir()).join("src")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                rs_files.push(path);
            }
        }
    }
    rs_files.sort();
    assert!(!rs_files.is_empty());
    for lib in &rs_files {
        let text = std::fs::read_to_string(lib).unwrap();
        for (i, _) in text.match_indices("(--max-") {
            let flag: String = text[i + 1..]
                .chars()
                .take_while(|c| *c == '-' || c.is_ascii_alphanumeric())
                .collect();
            let field = flag.trim_start_matches("--").replace('-', "_");
            assert!(
                src.contains(&format!("    {field}: ")),
                "{}: {flag} has no CLI option",
                lib.display()
            );
        }
    }
}

#[test]
fn readme_does_not_claim_default_binary_is_static() {
    let readme = std::fs::read_to_string(format!("{}/README.md", manifest_dir())).unwrap();
    let collapsed = readme
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        !collapsed.contains("one static binary"),
        "README.md must not claim the default glibc-linked build is \"one static binary\""
    );
    for sentence in collapsed.split('.') {
        if sentence.contains("static binary") || sentence.contains("static linux binary") {
            assert!(
                sentence.contains("musl"),
                "README.md sentence claiming a static binary must scope it to musl: {sentence}"
            );
        }
    }
}

#[test]
fn binary_path_checker_rejects_leaked_builder_paths_and_accepts_remapped() {
    struct TempFileGuard(PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    let script = PathBuf::from(manifest_dir()).join("scripts/check_binary_paths.py");
    let pid = std::process::id();
    let leaked_path = std::env::temp_dir().join(format!("fds-check-leaked-{pid}.bin"));
    let prefix_path = std::env::temp_dir().join(format!("fds-check-prefix-{pid}.bin"));
    let clean_path = std::env::temp_dir().join(format!("fds-check-clean-{pid}.bin"));
    let _guards = (
        TempFileGuard(leaked_path.clone()),
        TempFileGuard(prefix_path.clone()),
        TempFileGuard(clean_path.clone()),
    );

    // Construct synthetic home-directory path dynamically so no tracked source file holds one.
    let leaked_bytes = [
        "\0",
        "/",
        "home",
        "/builder/.cargo/registry/src/clap/lib.rs\0",
    ]
    .concat();
    std::fs::write(&leaked_path, leaked_bytes.as_bytes()).unwrap();
    std::fs::write(&prefix_path, b"\0/custom-build-root/src/main.rs\0").unwrap();
    std::fs::write(
        &clean_path,
        b"\0/cargo/registry/src/clap/lib.rs\0/src/main.rs\0",
    )
    .unwrap();

    let leaked_out = Command::new("python3")
        .arg(&script)
        .arg(&leaked_path)
        .output()
        .unwrap();
    assert_eq!(
        leaked_out.status.code(),
        Some(1),
        "checker must exit 1 on binary containing embedded home-directory path"
    );

    let prefix_out = Command::new("python3")
        .arg(&script)
        .arg(&prefix_path)
        .args(["--forbid-prefix", "/custom-build-root"])
        .output()
        .unwrap();
    assert_eq!(
        prefix_out.status.code(),
        Some(1),
        "checker must exit 1 on binary containing forbidden prefix"
    );

    let clean_out = Command::new("python3")
        .arg(&script)
        .arg(&clean_path)
        .args(["--forbid-prefix", "/custom-build-root"])
        .output()
        .unwrap();
    assert_eq!(
        clean_out.status.code(),
        Some(0),
        "checker must accept remapped binary: {}",
        String::from_utf8_lossy(&clean_out.stderr)
    );
}

#[test]
fn docs_do_not_expose_host_specs_or_live_load_averages() {
    let root = manifest_dir();
    for rel in [
        "README.md",
        "bench/corpus/README.md",
        "bench/holdout/README.md",
        "bench/results/throughput.txt",
    ] {
        let text = std::fs::read_to_string(format!("{root}/{rel}")).unwrap();
        let lower = text.to_ascii_lowercase();
        for forbidden in [
            "ryzen",
            "9700x",
            "linux 7.0",
            "1-minute",
            "gpu: not used",
            "load 22",
        ] {
            assert!(
                !lower.contains(forbidden),
                "{rel} must not contain host hardware spec or live load snapshot ({forbidden:?})"
            );
        }
        for (idx, line) in lower.lines().enumerate() {
            assert!(
                !line.trim_start().starts_with("load: "),
                "{rel}:{}: must not contain live /proc/loadavg snapshot",
                idx + 1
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
