//! End-to-end `fold` subcommand.

use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_flamediff-stat"))
}

#[test]
fn fold_prints_canonical_normalized_stacks() {
    let dir = std::env::temp_dir().join(format!("fds-fold-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("a.folded");
    std::fs::write(
        &f,
        "main;_ZN3app4work17h1111111111111111E 2\nmain;memcpy.cold 1\n",
    )
    .unwrap();
    let out = bin().arg("fold").arg(&f).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "main;app::work 2\nmain;memcpy 1\n"
    );
    let raw = bin()
        .args(["fold", "--no-normalize"])
        .arg(&f)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(raw.stdout).unwrap(),
        "main;_ZN3app4work17h1111111111111111E 2\nmain;memcpy.cold 1\n"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bad_input_exits_2_with_file_and_line() {
    let dir = std::env::temp_dir().join(format!("fds-fold-bad-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("bad.folded");
    std::fs::write(&f, "a 1\nb -4\n").unwrap();
    let out = bin().arg("fold").arg(&f).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        err.contains("bad.folded") && err.contains("line 2"),
        "{err}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn missing_file_exits_2() {
    let out = bin()
        .args(["fold", "/nonexistent/x.folded"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
