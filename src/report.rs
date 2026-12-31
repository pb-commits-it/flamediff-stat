//! Output helpers shared by the terminal, JSON and SVG writers.

/// Replace control characters so that input-derived text cannot drive a terminal.
pub fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control() {
            out.push_str(&c.escape_unicode().to_string());
        } else {
            out.push(c);
        }
    }
    out
}

use std::fmt::Write as _;

use crate::compare::{Comparison, PathStat, Verdict};
use crate::profile::FrameTable;

/// Confidence level as a percentage label: `95`, `90`, `99.9`.
pub fn level(l: f64) -> String {
    let v = l * 100.0;
    if (v - v.round()).abs() < 1e-9 {
        format!("{v:.0}")
    } else {
        format!("{v}")
    }
}

fn pct(v: f64) -> String {
    if v.is_nan() {
        "-".into()
    } else {
        format!("{:+.2}%", v * 100.0)
    }
}

fn pval(p: f64) -> String {
    if p >= 0.001 {
        format!("{p:.3}")
    } else {
        format!("{p:.1e}")
    }
}

/// Number with thousands separators (integers) or 3 significant decimals.
pub fn human(v: f64) -> String {
    if v.is_nan() {
        return "-".into();
    }
    if v.abs() >= 1000.0 || v.fract() == 0.0 {
        let s = format!("{:.0}", v.abs());
        let mut out = String::new();
        for (i, c) in s.chars().enumerate() {
            if i > 0 && (s.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(c);
        }
        if v < 0.0 { format!("-{out}") } else { out }
    } else {
        format!("{v:.3}")
    }
}

fn shorten(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(1);
    let tail: String = s.chars().skip(n - keep).collect();
    format!("…{tail}")
}

/// Path label for tables: `parent › leaf`, shortened from the left to `max` characters.
pub fn path_label(cmp: &Comparison, node: u32, table: &FrameTable, max: usize) -> String {
    if node == 0 {
        return "all (root)".into();
    }
    let names = cmp.path_names(node, table);
    // keep only the ends of very long names before formatting
    let tail = |s: &str| -> String {
        let n = s.chars().count();
        if n <= 512 {
            s.to_string()
        } else {
            s.chars().skip(n - 512).collect()
        }
    };
    let label = match names.len() {
        0 => "all".to_string(),
        1 => tail(names[0]),
        n => format!("{} › {}", tail(names[n - 2]), tail(names[n - 1])),
    };
    shorten(&sanitize(&label), max)
}

fn row(out: &mut String, cmp: &Comparison, s: &PathStat, table: &FrameTable) {
    let mark = match (s.verdict, s.origin) {
        (Verdict::Regression, true) => "▲ origin",
        (Verdict::Regression, false) => "▲",
        (Verdict::Improvement, true) => "▼ origin",
        (Verdict::Improvement, false) => "▼",
        _ => "",
    };
    let rel = if s.base_mean > 0.0 {
        pct(s.hl / s.base_mean)
    } else {
        "new".into()
    };
    let ci = format!("[{}, {}]", pct(s.ci.0 / cmp.scale), pct(s.ci.1 / cmp.scale));
    let mut tags = String::new();
    if s.stability.outlier_driven {
        tags.push_str(" [unstable]");
    }
    if s.stability.is_bimodal_heuristic() {
        tags.push_str(" [bimodal?]");
    }
    let _ = writeln!(
        out,
        "  {:<8} {:>8} {:>9} {:>19} {:>8} {:>8}  {}{}",
        mark,
        pct(s.hl / cmp.scale),
        rel,
        ci,
        pval(s.p),
        pval(s.q),
        path_label(cmp, s.node, table, 72),
        tags
    );
}

/// Terminal report. Lists origins; with `all`, also the callers that changed with them.
pub fn render_table(cmp: &Comparison, table: &FrameTable, top: usize, all: bool) -> String {
    let o = &cmp.options;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "flamediff-stat: {} baseline vs {} candidate runs · {} · metric {} · {} paths tested",
        cmp.n_base,
        cmp.n_cand,
        sanitize(&cmp.unit),
        o.metric.name(),
        cmp.tested
    );
    let ci_prefix = match o.ci_method {
        crate::stats::CiMethod::Percentile => "",
        crate::stats::CiMethod::Bca => "BCa ",
    };
    let _ = writeln!(
        out,
        "gates: Mann-Whitney U, {} q <= {}, Hodges-Lehmann shift >= {:.2}% of baseline total, its {}bootstrap {}% CI excludes 0{}{}",
        match o.fdr {
            crate::stats::Fdr::Bh => "BH",
            crate::stats::Fdr::By => "BY",
        },
        o.alpha,
        o.min_delta * 100.0,
        ci_prefix,
        level(o.ci_level),
        o.max_ci_width
            .map(|w| format!(", CI width <= {:.2}%", w * 100.0))
            .unwrap_or_default(),
        if o.require_stable { ", LOO stable" } else { "" }
    );
    let _ = writeln!(
        out,
        "total per run: baseline mean {} -> candidate mean {} ({})",
        human(cmp.base_total_mean),
        human(cmp.cand_total_mean),
        pct((cmp.cand_total_mean - cmp.base_total_mean) / cmp.base_total_mean)
    );
    let header = format!(
        "  {:<8} {:>8} {:>9} {:>19} {:>8} {:>8}  {}",
        "",
        "change",
        "relative",
        format!("{ci_prefix}{}% CI", level(o.ci_level)),
        "p",
        "q",
        "path (caller › frame)"
    );
    for (title, v) in [
        ("Regressions", Verdict::Regression),
        ("Improvements", Verdict::Improvement),
    ] {
        let mut list = cmp.flagged(v);
        if list.is_empty() {
            continue;
        }
        let origins = list.iter().filter(|s| s.origin).count();
        list.sort_by(|a, b| {
            b.origin
                .cmp(&a.origin)
                .then(b.delta_mean.abs().total_cmp(&a.delta_mean.abs()))
                .then(a.node.cmp(&b.node))
        });
        let callers = list.len() - origins;
        let _ = writeln!(
            out,
            "\n{title}: {origins} origin(s), {callers} caller path(s); change = Hodges-Lehmann shift in % of baseline total"
        );
        out.push_str(&header);
        out.push('\n');
        let rows: Vec<&&PathStat> = list.iter().filter(|s| all || s.origin).collect();
        for s in rows.iter().take(top) {
            row(&mut out, cmp, s, table);
        }
        if rows.len() > top {
            let _ = writeln!(out, "  … {} more (use --top or --json)", rows.len() - top);
        }
        if !all && callers > 0 {
            let _ = writeln!(
                out,
                "  + {callers} caller path(s) changed with these origins (--all lists them)"
            );
        }
    }
    if cmp.regressions() == 0 && cmp.improvements() == 0 {
        let _ = writeln!(
            out,
            "\nNo call path changed beyond run-to-run noise ({} tested).",
            cmp.tested
        );
    }
    for w in &cmp.warnings {
        let _ = writeln!(out, "warning: {w}");
    }
    out
}

/// Length of `json_str(s)` without building it.
pub fn json_len(s: &str) -> usize {
    2 + s
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\n' | '\r' | '\t' => 2,
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => 6,
            c => c.len_utf8(),
        })
        .sum::<usize>()
}

/// JSON string literal.
pub fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    json_str_into(&mut out, s);
    out
}

/// Append the JSON string literal of `s` to `out`.
pub fn json_str_into(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// JSON number (`null` for NaN / infinity).
pub fn json_num(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "null".into()
    }
}

fn over_budget(len: usize, cmp: &Comparison) -> Result<(), crate::Error> {
    let max = cmp.options.limits.max_output_bytes;
    if len as u64 > max {
        return Err(crate::Error::limit(
            "report",
            "report bytes (--max-output-bytes)",
            max,
        ));
    }
    Ok(())
}

/// Machine-readable report, schema 1. Lists every tested path in tree pre-order. Fails with
/// [`crate::Error::Limit`] instead of growing past `max_output_bytes`.
pub fn render_json(cmp: &Comparison, table: &FrameTable) -> Result<String, crate::Error> {
    let o = &cmp.options;
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema\": 1,");
    let _ = writeln!(
        out,
        "  \"tool\": {{\"name\": \"flamediff-stat\", \"version\": {}}},",
        json_str(env!("CARGO_PKG_VERSION"))
    );
    let _ = writeln!(
        out,
        "  \"settings\": {{\"test\": \"mann-whitney-u-two-sided\", \"fdr\": {}, \"alpha\": {}, \"metric\": {}, \"min_weight\": {}, \"min_delta\": {}, \"max_ci_width\": {}, \"bootstrap\": {}, \"ci_level\": {}, \"seed\": {}, \"prng\": \"xoshiro256**/splitmix64\", \"path_hash\": \"fnv1a64\"}},",
        json_str(match o.fdr {
            crate::stats::Fdr::Bh => "bh",
            crate::stats::Fdr::By => "by",
        }),
        json_num(o.alpha),
        json_str(o.metric.name()),
        json_num(o.min_weight),
        json_num(o.min_delta),
        o.max_ci_width.map_or("null".into(), json_num),
        o.bootstrap,
        json_num(o.ci_level),
        o.seed
    );
    // Preflight a lower bound of the metadata size (the escaped input-derived strings alone), so
    // oversized run names or warnings fail before they are escaped, collected and joined, while a
    // report that fits is never refused.
    let meta_need: usize = json_len(&cmp.unit)
        + cmp
            .inputs
            .iter()
            .map(|m| json_len(&m.source))
            .sum::<usize>()
        + cmp.warnings.iter().map(|w| json_len(w)).sum::<usize>();
    over_budget(out.len() + meta_need, cmp)?;
    let _ = writeln!(out, "  \"unit\": {},", json_str(&cmp.unit));
    let run = |m: &crate::ProfileMeta| {
        format!(
            "{{\"source\": {}, \"format\": {}, \"records\": {}, \"total_weight\": {}, \"unknown_weight\": {}, \"skipped_records\": {}}}",
            json_str(&m.source),
            json_str(m.format.name()),
            m.records,
            json_num(m.total_weight),
            json_num(m.unknown_weight),
            m.skipped_records
        )
    };
    let list = |ms: &[crate::ProfileMeta]| ms.iter().map(run).collect::<Vec<_>>().join(",\n      ");
    let _ = writeln!(
        out,
        "  \"runs\": {{\n    \"baseline\": [\n      {}\n    ],\n    \"candidate\": [\n      {}\n    ]\n  }},",
        list(&cmp.inputs[..cmp.n_base]),
        list(&cmp.inputs[cmp.n_base..])
    );
    let _ = writeln!(
        out,
        "  \"totals\": {{\"baseline_mean\": {}, \"candidate_mean\": {}, \"pooled_mean\": {}}},",
        json_num(cmp.base_total_mean),
        json_num(cmp.cand_total_mean),
        json_num(cmp.pooled_total_mean)
    );
    let origins = cmp
        .stats
        .iter()
        .filter(|s| s.origin && matches!(s.verdict, Verdict::Regression | Verdict::Improvement))
        .count();
    let _ = writeln!(
        out,
        "  \"summary\": {{\"nodes\": {}, \"tested\": {}, \"regressions\": {}, \"improvements\": {}, \"origins\": {}}},",
        cmp.tree.len(),
        cmp.tested,
        cmp.regressions(),
        cmp.improvements(),
        origins
    );
    let warnings: Vec<String> = cmp.warnings.iter().map(|w| json_str(w)).collect();
    let _ = writeln!(out, "  \"warnings\": [{}],", warnings.join(", "));
    // Metadata is bounded by the inputs (run names, a unit of at most 256 bytes); check it too.
    over_budget(out.len(), cmp)?;
    out.push_str("  \"paths\": [");
    let mut first = true;
    for node in cmp.tree.preorder() {
        let s = &cmp.stats[node as usize];
        if s.verdict == Verdict::Untested {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        // Exact escaped size of the path first, so a deep chain fails before anything is built.
        let raw = cmp.path_names(node, table);
        let need: usize = raw.iter().map(|n| json_len(n) + 2).sum();
        over_budget(out.len() + need, cmp)?;
        let mut names = String::with_capacity(need);
        for (i, n) in raw.iter().enumerate() {
            if i > 0 {
                names.push_str(", ");
            }
            json_str_into(&mut names, n);
        }
        let rel = if s.base_mean > 0.0 {
            json_num(s.delta_mean / s.base_mean)
        } else {
            "null".into()
        };
        let _ = write!(
            out,
            "\n    {{\"path\": [{}], \"verdict\": {}, \"origin\": {}, \"base_mean\": {}, \"cand_mean\": {}, \"delta_mean\": {}, \"delta_of_total\": {}, \"relative\": {}, \"ci\": [{}, {}], \"hl_shift\": {}, \"p\": {}, \"q\": {}, \"exact\": {}, \"base_self_mean\": {}, \"cand_self_mean\": {}}}",
            names,
            json_str(s.verdict.name()),
            s.origin,
            json_num(s.base_mean),
            json_num(s.cand_mean),
            json_num(s.delta_mean),
            json_num(s.delta_mean / cmp.scale),
            rel,
            json_num(s.ci.0),
            json_num(s.ci.1),
            json_num(s.hl),
            json_num(s.p),
            json_num(s.q),
            s.exact,
            json_num(s.base_self_mean),
            json_num(s.cand_self_mean)
        );
        over_budget(out.len(), cmp)?;
    }
    out.push_str("\n  ]\n}\n");
    over_budget(out.len(), cmp)?;
    Ok(out)
}
