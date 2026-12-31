//! OASIS SARIF 2.1.0 output for single-metric and multi-metric differential comparisons.
//!
//! Emits zero-dependency, `max_output_bytes`-bounded SARIF 2.1.0 JSON with:
//! - FrameId-independent stable `partialFingerprints.callPathHash` (`b"fds-path-v1\0"`),
//! - Leaf-first stack frames (`stacks[0].frames[]`, SARIF 2.1.0 §3.44.3),
//! - Doubled `{`/`}` brace escaping in every `message.text` (SARIF 2.1.0 §3.11.5),
//! - Omitted `stacks` and logical location `"all"` for the synthetic root node,
//! - Optional `physicalLocation` via [`SarifOptions::artifact_uri`] (note: GitHub Code Scanning
//!   displays results only when `physicalLocation` is present).

use std::fmt::Write as _;

use crate::compare::{Comparison, PathStat, Verdict};
use crate::error::Error;
use crate::multi::MultiComparison;
use crate::profile::{Fnv1a64, FrameTable};
use crate::report::{json_len, json_num, json_str};

/// Options controlling SARIF 2.1.0 emission.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SarifOptions {
    /// Optional relative repository artifact URI (e.g. `"Cargo.toml"` or `"src/main.rs"`) attached
    /// as `physicalLocation.artifactLocation` with `uriBaseId: "%SRCROOT%"`.
    ///
    /// GitHub Code Scanning displays SARIF results only when `physicalLocation` is present.
    pub artifact_uri: Option<String>,
}

/// Validate a relative artifact URI and percent-encode non-unreserved bytes per RFC 3986.
pub fn encode_relative_artifact_uri(raw: &str) -> Result<String, Error> {
    if raw.is_empty() {
        return Err(Error::Input("SARIF artifact URI must not be empty".into()));
    }
    if raw.starts_with('/') || raw.starts_with('\\') || raw.contains("://") {
        return Err(Error::Input(format!(
            "SARIF artifact URI {:?} must be a relative path without a scheme",
            crate::report::sanitize(raw)
        )));
    }
    // Reject Windows drive-letter prefixes like C:\ or C:/
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(Error::Input(format!(
            "SARIF artifact URI {:?} must be a relative path",
            crate::report::sanitize(raw)
        )));
    }
    for seg in raw.split('/') {
        if seg == ".." {
            return Err(Error::Input(format!(
                "SARIF artifact URI {:?} must not contain '..' segments",
                crate::report::sanitize(raw)
            )));
        }
    }
    if raw.chars().any(|c| c.is_control() || c == '\\') {
        return Err(Error::Input(format!(
            "SARIF artifact URI {:?} contains invalid characters",
            crate::report::sanitize(raw)
        )));
    }
    let mut out = String::with_capacity(raw.len());
    for &b in bytes {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/');
        if keep {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    Ok(out)
}

/// Compute the stable, FrameId-independent lowercase 16-hex-char `callPathHash` fingerprint.
///
/// Encoding (`b"fds-path-v1\0"`): length-prefixed (`u64` little-endian) channel name, unit,
/// frame count, and each normalized UTF-8 frame name from root's child to leaf.
pub fn call_path_hash(channel: &str, unit: &str, names: &[&str]) -> String {
    let mut h = Fnv1a64::new();
    h.update(b"fds-path-v1\0");
    h.update(&(channel.len() as u64).to_le_bytes());
    h.update(channel.as_bytes());
    h.update(&(unit.len() as u64).to_le_bytes());
    h.update(unit.as_bytes());
    h.update(&(names.len() as u64).to_le_bytes());
    for name in names {
        h.update(&(name.len() as u64).to_le_bytes());
        h.update(name.as_bytes());
    }
    format!("{:016x}", h.finish())
}

/// Escape literal `{` and `}` as `{{` and `}}` per SARIF 2.1.0 §3.11.5.
pub fn escape_sarif_message(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '{' => out.push_str("{{"),
            '}' => out.push_str("}}"),
            _ => out.push(c),
        }
    }
    out
}

fn check_budget(len: usize, max: u64) -> Result<(), Error> {
    if len as u64 > max {
        return Err(Error::limit(
            "report",
            "report bytes (--max-output-bytes)",
            max,
        ));
    }
    Ok(())
}

fn write_sarif_header(out: &mut String) {
    out.push_str("{\n");
    out.push_str("  \"version\": \"2.1.0\",\n");
    out.push_str("  \"$schema\": \"https://json.schemastore.org/sarif-2.1.0.json\",\n");
    out.push_str("  \"runs\": [\n    {\n");
    out.push_str("      \"tool\": {\n        \"driver\": {\n");
    out.push_str("          \"name\": \"flamediff-stat\",\n");
    let _ = writeln!(
        out,
        "          \"version\": {},",
        json_str(env!("CARGO_PKG_VERSION"))
    );
    out.push_str(
        "          \"informationUri\": \"https://github.com/pb-commits-it/flamediff-stat\",\n",
    );
    out.push_str("          \"rules\": [\n");
    out.push_str(
        "            {\"id\": \"FDS001\", \"name\": \"RegressionOrigin\", \"shortDescription\": {\"text\": \"Statistically significant performance regression origin\"}, \"defaultConfiguration\": {\"level\": \"error\"}},\n",
    );
    out.push_str(
        "            {\"id\": \"FDS002\", \"name\": \"RegressionCaller\", \"shortDescription\": {\"text\": \"Enclosing caller path regressed with a callee origin\"}, \"defaultConfiguration\": {\"level\": \"warning\"}},\n",
    );
    out.push_str(
        "            {\"id\": \"FDS003\", \"name\": \"InstabilityDiagnostic\", \"shortDescription\": {\"text\": \"Outlier-driven demotion or bimodal regime heuristic detected\"}, \"defaultConfiguration\": {\"level\": \"warning\"}},\n",
    );
    out.push_str(
        "            {\"id\": \"FDS004\", \"name\": \"ImprovementOrigin\", \"shortDescription\": {\"text\": \"Statistically significant performance improvement origin\"}, \"defaultConfiguration\": {\"level\": \"note\"}}\n",
    );
    out.push_str("          ]\n        }\n      },\n      \"results\": [");
}

struct ResultSpec<'a> {
    rule_id: &'static str,
    rule_index: usize,
    level: &'static str,
    summary: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn append_result(
    out: &mut String,
    first: &mut bool,
    cmp: &Comparison,
    s: &PathStat,
    table: &FrameTable,
    channel: Option<&str>,
    encoded_uri: Option<&str>,
    spec: ResultSpec<'_>,
    max_bytes: u64,
) -> Result<(), Error> {
    let names = cmp.path_names(s.node, table);
    let ch_str = channel.unwrap_or("");
    let hash = call_path_hash(ch_str, &cmp.unit, &names);

    let path_display = if names.is_empty() {
        "all".to_string()
    } else {
        names.join(" ; ")
    };
    let shift_pct = (s.hl / cmp.scale) * 100.0;
    let msg_raw = if let Some(ch) = channel {
        format!(
            "[{}] {} on {}: HL shift {:+.2}% of baseline total (q={:.2e}, Cliff's d={:+.2})",
            ch, spec.summary, path_display, shift_pct, s.q, s.cliffs_delta
        )
    } else {
        format!(
            "{} on {}: HL shift {:+.2}% of baseline total (q={:.2e}, Cliff's d={:+.2})",
            spec.summary, path_display, shift_pct, s.q, s.cliffs_delta
        )
    };
    let msg_escaped = escape_sarif_message(&msg_raw);

    // Preflight size estimate for stack frames + message before writing.
    let need_est: usize =
        json_len(&msg_escaped) + names.iter().map(|n| json_len(n) + 64).sum::<usize>() + 512;
    check_budget(out.len() + need_est, max_bytes)?;

    if !*first {
        out.push(',');
    }
    *first = false;

    let (logical_name, logical_fqn, logical_kind) = if s.node == 0 || names.is_empty() {
        ("all", "all".to_string(), "module")
    } else {
        (*names.last().unwrap(), path_display, "function")
    };

    let phys_json = match encoded_uri {
        Some(uri) => format!(
            "\"physicalLocation\": {{\"artifactLocation\": {{\"uri\": {}, \"uriBaseId\": \"%SRCROOT%\"}}}}, ",
            json_str(uri)
        ),
        None => String::new(),
    };

    let _ = write!(
        out,
        "\n        {{\n          \"ruleId\": {},\n          \"ruleIndex\": {},\n          \"level\": {},\n          \"message\": {{\"text\": {}}},\n          \"partialFingerprints\": {{\"callPathHash\": {}}},\n          \"locations\": [{{{}\"logicalLocations\": [{{\"name\": {}, \"fullyQualifiedName\": {}, \"kind\": {}}}]}}],",
        json_str(spec.rule_id),
        spec.rule_index,
        json_str(spec.level),
        json_str(&msg_escaped),
        json_str(&hash),
        phys_json,
        json_str(logical_name),
        json_str(&logical_fqn),
        json_str(logical_kind)
    );

    // Root node omits `stacks` (never emit an empty `frames` array).
    // Non-root nodes emit `stacks[0].frames[]` in leaf-first order (SARIF 2.1.0 §3.44.3).
    if s.node != 0 && !names.is_empty() {
        out.push_str("\n          \"stacks\": [{\"frames\": [");
        for (idx, frame_name) in names.iter().rev().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            let _ = write!(
                out,
                "{{\"location\": {{\"logicalLocations\": [{{\"name\": {}, \"kind\": \"function\"}}]}}}}",
                json_str(frame_name)
            );
        }
        out.push_str("]}],");
    }

    let channel_prop = match channel {
        Some(ch) => format!("\"channel\": {}, ", json_str(ch)),
        None => String::new(),
    };
    let _ = write!(
        out,
        "\n          \"properties\": {{{}\"metric\": {}, \"unit\": {}, \"hl_shift\": {}, \"hl_of_total\": {}, \"ci\": [{}, {}], \"ci_method_effective\": {}, \"bca_acceleration_fallback\": {}, \"p\": {}, \"q\": {}, \"cliffs_delta\": {}, \"loo_max_influence\": {}, \"outlier_driven\": {}, \"origin\": {}}}\n        }}",
        channel_prop,
        json_str(cmp.options.metric.name()),
        json_str(&cmp.unit),
        json_num(s.hl),
        json_num(s.hl / cmp.scale),
        json_num(s.ci.0),
        json_num(s.ci.1),
        json_str(s.ci_method_effective.name()),
        s.bca_acceleration_fallback,
        json_num(s.p),
        json_num(s.q),
        json_num(s.cliffs_delta),
        json_num(s.stability.loo_max_influence),
        s.stability.outlier_driven,
        s.origin
    );
    check_budget(out.len(), max_bytes)?;
    Ok(())
}

fn emit_comparison_results(
    out: &mut String,
    first: &mut bool,
    cmp: &Comparison,
    table: &FrameTable,
    channel: Option<&str>,
    encoded_uri: Option<&str>,
    max_bytes: u64,
) -> Result<(), Error> {
    for node in cmp.tree.preorder() {
        let s = &cmp.stats[node as usize];
        if s.verdict == Verdict::Untested {
            continue;
        }
        match (s.verdict, s.origin) {
            (Verdict::Regression, true) => {
                append_result(
                    out,
                    first,
                    cmp,
                    s,
                    table,
                    channel,
                    encoded_uri,
                    ResultSpec {
                        rule_id: "FDS001",
                        rule_index: 0,
                        level: "error",
                        summary: "Regression origin",
                    },
                    max_bytes,
                )?;
                if s.stability.is_bimodal_heuristic() {
                    append_result(
                        out,
                        first,
                        cmp,
                        s,
                        table,
                        channel,
                        encoded_uri,
                        ResultSpec {
                            rule_id: "FDS003",
                            rule_index: 2,
                            level: "warning",
                            summary: "Bimodal regime heuristic on flagged origin",
                        },
                        max_bytes,
                    )?;
                }
            }
            (Verdict::Regression, false) => {
                append_result(
                    out,
                    first,
                    cmp,
                    s,
                    table,
                    channel,
                    encoded_uri,
                    ResultSpec {
                        rule_id: "FDS002",
                        rule_index: 1,
                        level: "warning",
                        summary: "Regression caller",
                    },
                    max_bytes,
                )?;
            }
            (Verdict::Improvement, true) => {
                append_result(
                    out,
                    first,
                    cmp,
                    s,
                    table,
                    channel,
                    encoded_uri,
                    ResultSpec {
                        rule_id: "FDS004",
                        rule_index: 3,
                        level: "note",
                        summary: "Improvement origin",
                    },
                    max_bytes,
                )?;
                if s.stability.is_bimodal_heuristic() {
                    append_result(
                        out,
                        first,
                        cmp,
                        s,
                        table,
                        channel,
                        encoded_uri,
                        ResultSpec {
                            rule_id: "FDS003",
                            rule_index: 2,
                            level: "warning",
                            summary: "Bimodal regime heuristic on flagged origin",
                        },
                        max_bytes,
                    )?;
                }
            }
            (Verdict::Unchanged, _) if s.demoted_unstable => {
                append_result(
                    out,
                    first,
                    cmp,
                    s,
                    table,
                    channel,
                    encoded_uri,
                    ResultSpec {
                        rule_id: "FDS003",
                        rule_index: 2,
                        level: "warning",
                        summary: "Outlier-driven finding demoted by --require-stable",
                    },
                    max_bytes,
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Render a single-metric [`Comparison`] as OASIS SARIF 2.1.0 JSON.
pub fn render_sarif(
    cmp: &Comparison,
    table: &FrameTable,
    opts: &SarifOptions,
) -> Result<String, Error> {
    let encoded_uri = match &opts.artifact_uri {
        Some(raw) => Some(encode_relative_artifact_uri(raw)?),
        None => None,
    };
    let max_bytes = cmp.options.limits.max_output_bytes;
    let mut out = String::with_capacity(4096);
    write_sarif_header(&mut out);
    check_budget(out.len(), max_bytes)?;
    let mut first = true;
    emit_comparison_results(
        &mut out,
        &mut first,
        cmp,
        table,
        None,
        encoded_uri.as_deref(),
        max_bytes,
    )?;
    out.push_str("\n      ]\n    }\n  ]\n}\n");
    check_budget(out.len(), max_bytes)?;
    Ok(out)
}

/// Render a [`MultiComparison`] as OASIS SARIF 2.1.0 JSON with per-channel `callPathHash`
/// fingerprints and `channel` property tags.
pub fn render_multi_sarif(
    mc: &MultiComparison,
    table: &FrameTable,
    opts: &SarifOptions,
) -> Result<String, Error> {
    let encoded_uri = match &opts.artifact_uri {
        Some(raw) => Some(encode_relative_artifact_uri(raw)?),
        None => None,
    };
    let max_bytes = mc
        .channels
        .first()
        .map_or(crate::Limits::default().max_output_bytes, |c| {
            c.comparison.options.limits.max_output_bytes
        });
    let mut out = String::with_capacity(8192);
    write_sarif_header(&mut out);
    check_budget(out.len(), max_bytes)?;
    let mut first = true;
    for ch in &mc.channels {
        emit_comparison_results(
            &mut out,
            &mut first,
            &ch.comparison,
            table,
            Some(&ch.name),
            encoded_uri.as_deref(),
            max_bytes,
        )?;
    }
    out.push_str("\n      ]\n    }\n  ]\n}\n");
    check_budget(out.len(), max_bytes)?;
    Ok(out)
}
