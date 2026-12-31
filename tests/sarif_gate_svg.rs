//! Offline SARIF 2.1.0 structural validation, stable callPathHash, JSON v2 + CI gate exit-code
//! matrix (compare and multi), atomic multi-artifact output writes, and differential flamegraph SVG.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use flamediff_stat::multi::{MetricChannel, MetricKind, MultiCompareOptions, compare_multi};
use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::report::{
    GateMode, GatePolicy, GateStatus, evaluate_gate, evaluate_multi_gate, render_json,
    render_json_v2,
};
use flamediff_stat::sarif::{
    SarifOptions, call_path_hash, encode_relative_artifact_uri, escape_sarif_message,
    render_multi_sarif, render_sarif,
};
use flamediff_stat::stats::CiMethod;
use flamediff_stat::svg::{
    SvgLayout, SvgOptions, Theme, is_embedded_glyph, render_svg, render_svg_with_options,
    text_advance_em,
};
use flamediff_stat::{CompareOptions, Error, Format, FrameTable, Metric, Profile, compare};

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_flamediff-stat"))
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_temp_dir(tag: &str) -> TempDirGuard {
    let dir = std::env::temp_dir().join(format!(
        "fds-c4-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    TempDirGuard(dir)
}

/// Run an offline pure-stdlib Python structural SARIF 2.1.0 validator (zero `assert`).
fn validate_sarif_offline(sarif_text: &str, expect_physical_uri: Option<&str>) {
    let script = r#"
import json, math, sys

raw = sys.stdin.read()
expect_uri = sys.argv[1] if len(sys.argv) > 1 and sys.argv[1] else None

def reject_const(c):
    raise SystemExit(f"FAIL: non-finite JSON constant: {c}")

doc = json.loads(raw, parse_constant=reject_const)
if doc.get("version") != "2.1.0":
    raise SystemExit(f"FAIL: expected version 2.1.0, got {doc.get('version')!r}")
runs = doc.get("runs")
if not isinstance(runs, list) or len(runs) != 1:
    raise SystemExit(f"FAIL: expected 1 run, got {runs!r}")
run = runs[0]
driver = run.get("tool", {}).get("driver", {})
if driver.get("name") != "flamediff-stat" or not driver.get("version"):
    raise SystemExit(f"FAIL: invalid tool.driver: {driver!r}")
rules = driver.get("rules")
if not isinstance(rules, list) or len(rules) < 4:
    raise SystemExit(f"FAIL: invalid rules: {rules!r}")
rule_ids = [r.get("id") for r in rules]

def check_finite(obj):
    if isinstance(obj, float):
        if not math.isfinite(obj):
            raise SystemExit(f"FAIL: non-finite float {obj}")
    elif isinstance(obj, list):
        for x in obj:
            check_finite(x)
    elif isinstance(obj, dict):
        for v in obj.values():
            check_finite(v)

check_finite(doc)

def check_balanced_braces(text):
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if ch in ("{", "}"):
            if i + 1 >= n or text[i + 1] != ch:
                raise SystemExit(f"FAIL: unescaped brace in message.text: {text!r}")
            i += 2
        else:
            i += 1

results = run.get("results")
if not isinstance(results, list) or len(results) == 0:
    raise SystemExit("FAIL: expected at least one SARIF result")

valid_levels = {"note", "warning", "error"}
saw_root = False
saw_non_root = False
for res in results:
    rid = res.get("ruleId")
    ridx = res.get("ruleIndex")
    if rid not in rule_ids:
        raise SystemExit(f"FAIL: unknown ruleId {rid!r}")
    if ridx is None or rule_ids[ridx] != rid:
        raise SystemExit(f"FAIL: ruleIndex {ridx!r} does not match ruleId {rid!r}")
    lvl = res.get("level")
    if lvl not in valid_levels:
        raise SystemExit(f"FAIL: invalid level {lvl!r}")
    msg = res.get("message", {}).get("text", "")
    if not isinstance(msg, str) or not msg:
        raise SystemExit("FAIL: empty message.text")
    check_balanced_braces(msg)
    fp = res.get("partialFingerprints", {}).get("callPathHash", "")
    if not isinstance(fp, str) or len(fp) != 16:
        raise SystemExit(f"FAIL: invalid callPathHash {fp!r}")
    locs = res.get("locations", [])
    if not locs:
        raise SystemExit("FAIL: missing locations")
    loc0 = locs[0]
    if expect_uri is not None:
        al = loc0.get("physicalLocation", {}).get("artifactLocation", {})
        if al.get("uri") != expect_uri or al.get("uriBaseId") != "%SRCROOT%":
            raise SystemExit(f"FAIL: bad physicalLocation {al!r}, want {expect_uri!r}")
    ll = loc0.get("logicalLocations", [])
    if not ll:
        raise SystemExit("FAIL: missing logicalLocations")
    is_root = ll[0].get("name") == "all" and ll[0].get("fullyQualifiedName") == "all"
    if is_root:
        saw_root = True
        if "stacks" in res:
            raise SystemExit("FAIL: root node must omit stacks")
    else:
        saw_non_root = True
        stacks = res.get("stacks")
        if not isinstance(stacks, list) or len(stacks) != 1:
            raise SystemExit(f"FAIL: non-root missing stacks: {res!r}")
        frames = stacks[0].get("frames")
        if not isinstance(frames, list) or len(frames) == 0:
            raise SystemExit("FAIL: empty frames array")
        # Verify leaf-first order: frames[0] matches logicalLocations[0].name
        first_frame = frames[0]["location"]["logicalLocations"][0]["name"]
        if first_frame != ll[0]["name"]:
            raise SystemExit(f"FAIL: frames not leaf-first: {first_frame!r} vs {ll[0]['name']!r}")
    props = res.get("properties", {})
    if props.get("ci_method_effective") not in ("percentile", "bca"):
        raise SystemExit(f"FAIL: bad ci_method_effective {props.get('ci_method_effective')!r}")
    if not isinstance(props.get("bca_acceleration_fallback"), bool):
        raise SystemExit("FAIL: missing bool bca_acceleration_fallback")

if not saw_non_root:
    raise SystemExit("FAIL: expected at least one non-root result")
print(f"OK results={len(results)} saw_root={saw_root}")
"#;
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", script, expect_physical_uri.unwrap_or("")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(sarif_text.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "SARIF validation failed:\nstdout: {}\nstderr: {}\nsarif:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        sarif_text
    );
}

fn build_brace_scenario(
    prepopulate: usize,
    reverse_order: bool,
) -> (FrameTable, flamediff_stat::Comparison) {
    let mut table = FrameTable::new(NormalizeOptions::none());
    for i in 0..prepopulate {
        table
            .intern_normalized("pre", &format!("extra_frame_{i}"))
            .unwrap();
    }
    let main = table.intern_normalized("t", "app::main").unwrap();
    let closure = table
        .intern_normalized("t", "app::work::{{closure}}")
        .unwrap();
    let cpp_lam = table.intern_normalized("t", "ns::{lambda()#1}").unwrap();
    let steady = table.intern_normalized("t", "app::steady").unwrap();

    let mut base: Vec<Profile> = (0..10)
        .map(|i| {
            let d = f64::from(i) * 0.5;
            Profile::from_stacks(
                &format!("b-{i}"),
                Format::Collapsed,
                "samples",
                &[
                    (vec![main, closure, cpp_lam], 300.0 + d),
                    (vec![main, steady], 700.0 + d),
                ],
            )
            .unwrap()
        })
        .collect();
    let mut cand: Vec<Profile> = (0..10)
        .map(|i| {
            let d = f64::from(i) * 0.5;
            Profile::from_stacks(
                &format!("c-{i}"),
                Format::Collapsed,
                "samples",
                &[
                    (vec![main, closure, cpp_lam], 420.0 + d),
                    (vec![main, steady], 700.0 + d),
                ],
            )
            .unwrap()
        })
        .collect();
    if reverse_order {
        base.reverse();
        cand.reverse();
    }
    let cmp = compare(
        &base,
        &cand,
        &CompareOptions {
            ci_method: CiMethod::Bca,
            bootstrap: 300,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    (table, cmp)
}

#[test]
fn sarif_structural_validation_braces_root_leaf_first_uri_budget_and_determinism() {
    assert_eq!(
        escape_sarif_message("a::{{closure}} {x}"),
        "a::{{{{closure}}}} {{x}}"
    );
    assert_eq!(
        encode_relative_artifact_uri("src/my file.rs").unwrap(),
        "src/my%20file.rs"
    );
    for bad in [
        "",
        "/abs/path",
        "https://example.com/a",
        "../escape.rs",
        "C:\\foo",
    ] {
        assert!(encode_relative_artifact_uri(bad).is_err(), "{bad}");
    }

    let (table, cmp) = build_brace_scenario(0, false);
    let opts = SarifOptions {
        artifact_uri: Some("src/bench work.rs".into()),
    };
    let s1 = render_sarif(&cmp, &table, &opts).unwrap();
    let s2 = render_sarif(&cmp, &table, &opts).unwrap();
    assert_eq!(
        s1, s2,
        "SARIF output must be byte-identical across invocations"
    );
    validate_sarif_offline(&s1, Some("src/bench%20work.rs"));

    // Multi-metric SARIF validation
    let (_, cmp_b) = build_brace_scenario(0, false);
    let _ = cmp_b;
    let mut t_multi = FrameTable::new(NormalizeOptions::none());
    let m = t_multi.intern_normalized("t", "main").unwrap();
    let leaf = t_multi.intern_normalized("t", "hot::{{closure}}").unwrap();
    let mk = |tag: &str, w: f64| -> Vec<Profile> {
        (0..10)
            .map(|i| {
                Profile::from_stacks(
                    &format!("{tag}-{i}"),
                    Format::Collapsed,
                    "samples",
                    &[(vec![m, leaf], w + f64::from(i) * 0.2)],
                )
                .unwrap()
            })
            .collect()
    };
    let mc = compare_multi(
        &[
            MetricChannel {
                name: "cpu".into(),
                kind: MetricKind::Cpu,
                baseline: mk("cb", 100.0),
                candidate: mk("cc", 140.0),
            },
            MetricChannel {
                name: "alloc".into(),
                kind: MetricKind::Allocations,
                baseline: mk("ab", 200.0),
                candidate: mk("ac", 140.0),
            },
        ],
        &MultiCompareOptions {
            compare: CompareOptions {
                bootstrap: 200,
                ..CompareOptions::default()
            },
            global_fdr: true,
        },
    )
    .unwrap();
    let ms = render_multi_sarif(&mc, &t_multi, &SarifOptions::default()).unwrap();
    validate_sarif_offline(&ms, None);
    assert!(ms.contains("\"channel\": \"cpu\""));
    assert!(ms.contains("\"channel\": \"alloc\""));

    // Enforce max_output_bytes on SARIF.
    let mut tight_cmp = cmp;
    tight_cmp.options.limits.max_output_bytes = 512;
    assert!(matches!(
        render_sarif(&tight_cmp, &table, &SarifOptions::default()),
        Err(Error::Limit { .. })
    ));
}

#[test]
fn sarif_call_path_hash_is_invariant_to_frame_table_and_input_order() {
    let h_direct = call_path_hash(
        "",
        "samples",
        &["app::main", "app::work::{{closure}}", "ns::{lambda()#1}"],
    );
    assert_eq!(h_direct.len(), 16);

    let (t0, c0) = build_brace_scenario(0, false);
    let (t_pre, c_pre) = build_brace_scenario(500, false);
    let (t_rev, c_rev) = build_brace_scenario(0, true);

    let s0 = render_sarif(&c0, &t0, &SarifOptions::default()).unwrap();
    let s_pre = render_sarif(&c_pre, &t_pre, &SarifOptions::default()).unwrap();
    let s_rev = render_sarif(&c_rev, &t_rev, &SarifOptions::default()).unwrap();

    assert!(s0.contains(&h_direct));
    assert!(
        s_pre.contains(&h_direct),
        "hash must not depend on FrameId interning"
    );
    assert!(
        s_rev.contains(&h_direct),
        "hash must not depend on input order"
    );
}

#[test]
fn json_v1_backward_compat_and_json_v2_schema_fields() {
    let (table, cmp) = build_brace_scenario(0, false);
    let v1 = render_json(&cmp, &table).unwrap();
    assert!(v1.starts_with("{\n  \"schema\": 1,"));
    assert!(!v1.contains("\"kind\""));

    let v2 = render_json_v2(&cmp, &table, &GatePolicy::default()).unwrap();
    assert!(v2.starts_with("{\n  \"schema\": 2,\n  \"kind\": \"compare\","));
    for key in [
        "\"gate\":",
        "\"fdr_diagnostics\":",
        "\"ci_method\": \"bca\"",
        "\"ci_method_effective\":",
        "\"bca_acceleration_fallback\":",
        "\"cliffs_delta\":",
        "\"stability\":",
        "\"attribution\":",
    ] {
        assert!(v2.contains(key), "missing {key} in JSON v2:\n{v2}");
    }
}

fn write_folded_files(dir: &Path, prefix: &str, runs: &[Vec<(&str, f64)>]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for (i, stacks) in runs.iter().enumerate() {
        let p = dir.join(format!("{prefix}-{i:02}.folded"));
        let mut text = String::new();
        for (stack, w) in stacks {
            text.push_str(&format!("{stack} {w}\n"));
        }
        std::fs::write(&p, text).unwrap();
        paths.push(p);
    }
    paths
}

#[test]
fn gate_exit_code_matrix_for_compare_and_multi_and_nested_origin_no_double_count() {
    let tmp = make_temp_dir("gate-matrix");
    let root = &tmp.0;

    // 1. PASS dataset: 10 vs 10 identical distribution, no regression, sufficient power.
    let pass_b: Vec<Vec<(&str, f64)>> = (0..10)
        .map(|i| {
            vec![
                ("main;a", 500.0 + f64::from(i)),
                ("main;b", 500.0 - f64::from(i) * 0.5),
            ]
        })
        .collect();
    let pass_c: Vec<Vec<(&str, f64)>> = (0..10)
        .map(|i| {
            vec![
                ("main;a", 500.1 + f64::from(i)),
                ("main;b", 499.9 - f64::from(i) * 0.5),
            ]
        })
        .collect();
    let pb_files = write_folded_files(root, "pass-b", &pass_b);
    let pc_files = write_folded_files(root, "pass-c", &pass_c);

    // 2. INCONCLUSIVE (low power I1) dataset: 3 vs 3 runs.
    let low_b = &pb_files[..3];
    let low_c = &pc_files[..3];

    // 3. FAIL (regression) dataset: 10 vs 10 with +20% on main;a.
    let fail_c: Vec<Vec<(&str, f64)>> = (0..10)
        .map(|i| {
            vec![
                ("main;a", 620.0 + f64::from(i)),
                ("main;b", 500.0 - f64::from(i) * 0.5),
            ]
        })
        .collect();
    let fc_files = write_folded_files(root, "fail-c", &fail_c);

    // 4. Provable any-regression vs origins-only difference:
    //    min_delta = 5%, max_total_regression = 3%.
    //    Two leaves each move +2.0% of total (+20 on 1000) => sub-threshold (< 5% min_delta),
    //    so 0 regression origins! Yet root moves +4.0% (+40 on 1000, lower CI > +3.5% > 3%).
    //    any-regression -> Fail (exit 1); origins-only -> Pass (exit 0)!
    let drift_b: Vec<Vec<(&str, f64)>> = (0..10)
        .map(|i| {
            let e = f64::from(i) * 0.1;
            vec![("main;l1", 500.0 + e), ("main;l2", 500.0 - e)]
        })
        .collect();
    let drift_c: Vec<Vec<(&str, f64)>> = (0..10)
        .map(|i| {
            let e = f64::from(i) * 0.1;
            vec![("main;l1", 520.0 + e), ("main;l2", 520.0 - e)]
        })
        .collect();
    let db_files = write_folded_files(root, "drift-b", &drift_b);
    let dc_files = write_folded_files(root, "drift-c", &drift_c);

    let run_compare = |b: &[PathBuf], c: &[PathBuf], extra: &[&str]| -> (Option<i32>, String) {
        let out = bin()
            .arg("compare")
            .arg("-b")
            .args(b)
            .arg("-c")
            .args(c)
            .args(["--bootstrap", "200", "--json-schema", "2", "--json", "-"])
            .args(extra)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };

    let run_multi = |b: &[PathBuf], c: &[PathBuf], extra: &[&str]| -> (Option<i32>, String) {
        let mut cmd = bin();
        cmd.arg("multi");
        for p in b {
            cmd.args(["--baseline-channel", &format!("cpu={}", p.display())]);
        }
        for p in c {
            cmd.args(["--candidate-channel", &format!("cpu={}", p.display())]);
        }
        cmd.args(["--bootstrap", "200", "--json", "-"]).args(extra);
        let out = cmd.output().unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };

    // Row 1: pass / default -> 0
    for (code, out) in [
        run_compare(&pb_files, &pc_files, &[]),
        run_multi(&pb_files, &pc_files, &[]),
    ] {
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains("\"status\": \"pass\""), "{out}");
    }
    // Row 2: pass / --fail-on-inconclusive -> 0
    for (code, out) in [
        run_compare(&pb_files, &pc_files, &["--fail-on-inconclusive"]),
        run_multi(&pb_files, &pc_files, &["--fail-on-inconclusive"]),
    ] {
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains("\"status\": \"pass\""), "{out}");
    }
    // Row 3: inconclusive / default -> 0
    for (code, out) in [run_compare(low_b, low_c, &[]), run_multi(low_b, low_c, &[])] {
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains("\"status\": \"inconclusive\""), "{out}");
    }
    // Row 4: inconclusive / --fail-on-inconclusive -> 1
    for (code, out) in [
        run_compare(low_b, low_c, &["--fail-on-inconclusive"]),
        run_multi(low_b, low_c, &["--fail-on-inconclusive"]),
    ] {
        assert_eq!(code, Some(1), "{out}");
        assert!(out.contains("\"status\": \"inconclusive\""), "{out}");
    }
    // Row 5: fail regression -> 1
    for (code, out) in [
        run_compare(&pb_files, &fc_files, &[]),
        run_multi(&pb_files, &fc_files, &[]),
    ] {
        assert_eq!(code, Some(1), "{out}");
        assert!(out.contains("\"status\": \"fail\""), "{out}");
    }
    // Row 6: --max-total-regression 3% with --min-delta 5%:
    //   any-regression -> Fail (1), origins-only -> Pass (0)
    for (code, out) in [
        run_compare(
            &db_files,
            &dc_files,
            &[
                "--min-delta",
                "5%",
                "--max-total-regression",
                "3%",
                "--gate-mode",
                "any-regression",
            ],
        ),
        run_multi(
            &db_files,
            &dc_files,
            &[
                "--min-delta",
                "5%",
                "--max-total-regression",
                "3%",
                "--gate-mode",
                "any-regression",
            ],
        ),
    ] {
        assert_eq!(code, Some(1), "{out}");
        assert!(out.contains("\"status\": \"fail\""), "{out}");
    }
    for (code, out) in [
        run_compare(
            &db_files,
            &dc_files,
            &[
                "--min-delta",
                "5%",
                "--max-total-regression",
                "3%",
                "--gate-mode",
                "origins-only",
            ],
        ),
        run_multi(
            &db_files,
            &dc_files,
            &[
                "--min-delta",
                "5%",
                "--max-total-regression",
                "3%",
                "--gate-mode",
                "origins-only",
            ],
        ),
    ] {
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains("\"status\": \"pass\""), "{out}");
    }
    // Row 7: Metric::Share + --max-total-regression -> exit 2
    for (code, _) in [
        run_compare(
            &pb_files,
            &pc_files,
            &["--metric", "share", "--max-total-regression", "5%"],
        ),
        run_multi(
            &pb_files,
            &pc_files,
            &["--metric", "share", "--max-total-regression", "5%"],
        ),
    ] {
        assert_eq!(code, Some(2));
    }

    // Nested regression origins must NOT be double-counted under origins-only --max-total-regression!
    // parent self moves +60 (+6%), child moves +40 (+4%): parent total delta = +100 (+10%).
    // child explains 40/100 = 40% < 50% of parent, so BOTH parent AND child are regression origins!
    // With max_total_regression = 12%, outermost-only sum is ~10% (<= 12%), whereas naive sum of
    // both nested origins would be ~14% (> 12%). Verify the total-regression reason does NOT fire!
    let mut t = FrameTable::new(NormalizeOptions::none());
    let p_id = t.intern_normalized("t", "parent").unwrap();
    let c_id = t.intern_normalized("t", "child").unwrap();
    let f_id = t.intern_normalized("t", "filler").unwrap();
    let nb: Vec<Profile> = (0..10)
        .map(|i| {
            let e = f64::from(i) * 0.1;
            Profile::from_stacks(
                &format!("nb-{i}"),
                Format::Collapsed,
                "samples",
                &[
                    (vec![p_id], 200.0 + e),
                    (vec![p_id, c_id], 200.0 + e),
                    (vec![f_id], 600.0 - 2.0 * e),
                ],
            )
            .unwrap()
        })
        .collect();
    let nc: Vec<Profile> = (0..10)
        .map(|i| {
            let e = f64::from(i) * 0.1;
            Profile::from_stacks(
                &format!("nc-{i}"),
                Format::Collapsed,
                "samples",
                &[
                    (vec![p_id], 260.0 + e),
                    (vec![p_id, c_id], 240.0 + e),
                    (vec![f_id], 600.0 - 2.0 * e),
                ],
            )
            .unwrap()
        })
        .collect();
    let cmp_nested = compare(
        &nb,
        &nc,
        &CompareOptions {
            bootstrap: 200,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    let p_stat = cmp_nested
        .stats
        .iter()
        .find(|s| cmp_nested.path_names(s.node, &t) == ["parent"])
        .unwrap();
    let c_stat = cmp_nested
        .stats
        .iter()
        .find(|s| cmp_nested.path_names(s.node, &t) == ["parent", "child"])
        .unwrap();
    assert!(
        p_stat.origin && c_stat.origin,
        "both parent and child are nested origins"
    );

    let g_nested = evaluate_gate(
        &cmp_nested,
        &t,
        &GatePolicy {
            mode: GateMode::OriginsOnly,
            fail_on_inconclusive: false,
            max_total_regression: Some(0.12),
        },
    )
    .unwrap();
    assert_eq!(g_nested.status, GateStatus::Fail); // fails due to regression origins themselves
    assert!(
        !g_nested
            .reasons
            .iter()
            .any(|r| r.contains("--max-total-regression")),
        "nested child origin must not be double-counted into max-total-regression: {:?}",
        g_nested.reasons
    );

    // Also verify evaluate_multi_gate rejects Metric::Share + max_total_regression directly.
    let mc_share = compare_multi(
        &[MetricChannel {
            name: "cpu".into(),
            kind: MetricKind::Cpu,
            baseline: nb,
            candidate: nc,
        }],
        &MultiCompareOptions {
            compare: CompareOptions {
                metric: Metric::Share,
                bootstrap: 200,
                ..CompareOptions::default()
            },
            global_fdr: true,
        },
    )
    .unwrap();
    assert!(
        evaluate_multi_gate(
            &mc_share,
            &t,
            &GatePolicy {
                max_total_regression: Some(0.05),
                ..GatePolicy::default()
            }
        )
        .is_err()
    );
}

#[test]
fn atomic_render_before_write_creates_no_partial_files_on_output_limit_error() {
    let tmp = make_temp_dir("atomic");
    let root = &tmp.0;
    let b_runs: Vec<Vec<(&str, f64)>> = (0..6)
        .map(|i| vec![("main;work", 100.0 + f64::from(i))])
        .collect();
    let c_runs: Vec<Vec<(&str, f64)>> = (0..6)
        .map(|i| vec![("main;work", 150.0 + f64::from(i))])
        .collect();
    let b_files = write_folded_files(root, "b", &b_runs);
    let c_files = write_folded_files(root, "c", &c_runs);

    let json_path = root.join("out.json");
    let svg_path = root.join("out.svg");
    let sarif_path = root.join("out.sarif");

    // JSON is ~1.5 KiB (fits under 8 KiB), SARIF is ~2 KiB (fits), SVG embeds ~22 KiB of WOFF2
    // fonts (exceeds 8 KiB!). Render-before-write MUST fail with exit 2 and leave ZERO output files.
    let out = bin()
        .arg("compare")
        .arg("-b")
        .args(&b_files)
        .arg("-c")
        .args(&c_files)
        .args([
            "--bootstrap",
            "150",
            "--max-output-bytes",
            "8192",
            "--json",
            json_path.to_str().unwrap(),
            "--svg",
            svg_path.to_str().unwrap(),
            "--sarif",
            sarif_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        !json_path.exists(),
        "json file must not be created when svg render fails"
    );
    assert!(!svg_path.exists(), "svg file must not be created");
    assert!(!sarif_path.exists(), "sarif file must not be created");
}

#[test]
fn flamegraph_svg_geometry_tooltips_chrome_and_non_ascii_headroom() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let main = table.intern_normalized("t", "main").unwrap();
    let parent = table.intern_normalized("t", "café_straße").unwrap();
    let cjk = table
        .intern_normalized("t", "日本語関数処理ホットパス")
        .unwrap();
    let steady = table.intern_normalized("t", "steady_ascii").unwrap();

    let mk = |tag: &str, hot: f64| -> Vec<Profile> {
        (0..10)
            .map(|i| {
                let d = f64::from(i) * 0.2;
                Profile::from_stacks(
                    &format!("{tag}-{i}"),
                    Format::Collapsed,
                    "samples",
                    &[
                        (vec![main, parent, cjk], hot + d),
                        (vec![main, steady], 500.0 + d),
                    ],
                )
                .unwrap()
            })
            .collect()
    };
    let cmp = compare(
        &mk("b", 300.0),
        &mk("c", 420.0),
        &CompareOptions {
            bootstrap: 200,
            ..CompareOptions::default()
        },
    )
    .unwrap();

    let icicle = render_svg(&cmp, &table, Theme::Light).unwrap();
    let flame = render_svg_with_options(
        &cmp,
        &table,
        &SvgOptions {
            theme: Theme::Light,
            layout: SvgLayout::Flamegraph,
        },
    )
    .unwrap();

    // Self-contained checks on flamegraph
    assert!(flame.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
    assert_eq!(flame.matches("data:font/woff2;base64,").count(), 2);
    assert!(!flame.contains("<script"));
    let without_ns = flame.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
    assert!(!without_ns.contains("http://") && !without_ns.contains("https://"));
    assert!(flame.contains("Cliff&apos;s d"));
    assert!(flame.contains("LOO stable"));

    // Extract rect y of root ("all") vs deepest leaf in both layouts via Python XML parser.
    let check_py = r#"
import sys, xml.etree.ElementTree as ET
NS = {"s": "http://www.w3.org/2000/svg"}

def parse_svg(txt):
    root = ET.fromstring(txt)
    rects = []
    for g in root.iter(f"{{{NS['s']}}}g"):
        if "f" not in (g.get("class") or "").split():
            continue
        title = g.find("s:title", NS)
        rect = g.find("s:rect", NS)
        text = g.find("s:text", NS)
        if title is None or rect is None:
            continue
        rects.append((title.text or "", float(rect.get("x")), float(rect.get("y")), float(rect.get("width")), text.text if text is not None else None, float(text.get("x")) if text is not None else None))
    return rects

ic = parse_svg(sys.argv[1])
fg = parse_svg(sys.argv[2])
ic_all = [y for t, x, y, w, tx, txx in ic if t.startswith("all\n")][0]
ic_leaf = [y for t, x, y, w, tx, txx in ic if "日本語" in t.splitlines()[0]][0]
fg_all = [y for t, x, y, w, tx, txx in fg if t.startswith("all\n")][0]
fg_leaf = [y for t, x, y, w, tx, txx in fg if "日本語" in t.splitlines()[0]][0]

if not (ic_all < ic_leaf):
    raise SystemExit(f"FAIL: icicle root y ({ic_all}) not above leaf y ({ic_leaf})")
if not (fg_all > fg_leaf):
    raise SystemExit(f"FAIL: flamegraph root y ({fg_all}) not below leaf y ({fg_leaf})")

# Check conservative non-subset headroom (>= 8%) on every frame label!
subset = set(range(0x20, 0x7F)) | {0x00B7, 0x00B1, 0x00D7, 0x2026, 0x203A, 0x2212}
for label, rects in [("icicle", ic), ("flamegraph", fg)]:
    for t, rx, ry, rw, tx, txx in rects:
        if tx is None:
            continue
        adv_em = sum(max(0.6, 1233/2048) if ord(c) in subset else 1.05 for c in tx)
        used = adv_em * 11.0
        room = (rx + rw - (txx + used)) / rw
        if room < 0.08:
            raise SystemExit(f"FAIL: {label} label {tx!r} headroom {room:.3f} < 0.08")
print("OK")
"#;
    let out = Command::new("python3")
        .args(["-I", "-B", "-c", check_py, &icicle, &flame])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "flamegraph SVG geometry/headroom failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Sanity check helper functions directly.
    assert!(is_embedded_glyph('·') && is_embedded_glyph('−') && !is_embedded_glyph('日'));
    assert!(text_advance_em("日本語") > 3.0);
}
