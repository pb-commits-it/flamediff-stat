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
use crate::multi::{AttributionTree, MultiComparison};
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

fn over_budget_limit(len: usize, max: u64) -> Result<(), crate::Error> {
    if len as u64 > max {
        return Err(crate::Error::limit(
            "report",
            "report bytes (--max-output-bytes)",
            max,
        ));
    }
    Ok(())
}

fn over_budget(len: usize, cmp: &Comparison) -> Result<(), crate::Error> {
    over_budget_limit(len, cmp.options.limits.max_output_bytes)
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

/// Terminal attribution table decomposing each flagged origin's inclusive mean change into self
/// vs callee contributions.
pub fn render_attribution_table(
    cmp: &Comparison,
    attr: &AttributionTree,
    table: &FrameTable,
    top: usize,
) -> String {
    let mut out = String::new();
    let origins = attr.origins_ranked();
    if origins.is_empty() {
        let _ = writeln!(out, "\nAttribution: no flagged origins.");
        return out;
    }
    let _ = writeln!(
        out,
        "\nAttribution (self vs callee mean change in % of baseline total):"
    );
    let _ = writeln!(
        out,
        "  {:>9} {:>9} {:>9} {:>9}  origin path",
        "inclusive", "self", "callees", "self%"
    );
    for a in origins.iter().take(top) {
        let self_pct = match a.self_share_of_change {
            Some(r) => format!("{:.1}%", r * 100.0),
            None => "-".into(),
        };
        let _ = writeln!(
            out,
            "  {:>9} {:>9} {:>9} {:>9}  {}",
            pct(a.inclusive_delta_mean / cmp.scale),
            pct(a.self_delta_mean / cmp.scale),
            pct(a.callee_delta_mean / cmp.scale),
            self_pct,
            path_label(cmp, a.node, table, 72)
        );
    }
    if origins.len() > top {
        let _ = writeln!(out, "  … {} more origins", origins.len() - top);
    }
    out
}

/// Terminal report for [`MultiComparison`]: per-channel tables plus cross-metric tradeoffs.
pub fn render_multi_table(
    mc: &MultiComparison,
    table: &FrameTable,
    top: usize,
    all: bool,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "flamediff-stat multi: {} channel(s) · global FDR {} · {} total paths tested ({} FDR-significant)",
        mc.channels.len(),
        if mc.global_fdr { "on" } else { "off" },
        mc.global_fdr_diag.tested,
        mc.global_fdr_diag.fdr_significant
    );
    for w in &mc.warnings {
        let _ = writeln!(out, "warning: {w}");
    }
    for ch in &mc.channels {
        let _ = writeln!(
            out,
            "\n=== Channel: {} ({}) ===",
            sanitize(&ch.name),
            ch.kind.label()
        );
        out.push_str(&render_table(&ch.comparison, table, top, all));
    }
    if !mc.cross_metric.is_empty() {
        let _ = writeln!(out, "\n=== Cross-metric paths ===");
        for cm in mc.cross_metric.iter().take(top) {
            let path_s: String = cm
                .path
                .iter()
                .map(|&f| sanitize(table.name(f)))
                .collect::<Vec<_>>()
                .join(" › ");
            let parts: Vec<String> = cm
                .entries
                .iter()
                .map(|e| {
                    format!(
                        "{}={} ({}, q={})",
                        sanitize(&e.channel),
                        e.verdict.name(),
                        pct(e.hl_of_total),
                        pval(e.q)
                    )
                })
                .collect();
            let _ = writeln!(
                out,
                "  {:<26} {}  [{}]",
                cm.tradeoff.name(),
                shorten(&path_s, 64),
                parts.join("; ")
            );
        }
        if mc.cross_metric.len() > top {
            let _ = writeln!(
                out,
                "  … {} more cross-metric paths",
                mc.cross_metric.len() - top
            );
        }
    }
    out
}

/// Format a [`crate::stats::stability::StabilityDiag`] JSON object.
pub(crate) fn format_stability_json(st: &crate::stats::stability::StabilityDiag) -> String {
    let inf_run = match st.most_influential_run {
        Some((g, i)) => format!("{{\"group\": {}, \"index\": {i}}}", json_str(g.name())),
        None => "null".into(),
    };
    format!(
        "{{\"loo_hl_min\": {}, \"loo_hl_max\": {}, \"loo_sign_stable\": {}, \"loo_max_influence\": {}, \"most_influential_run\": {}, \"outlier_driven\": {}, \"base_bimodality\": {}, \"cand_bimodality\": {}, \"spread_ratio\": {}, \"loo_bounded\": {}}}",
        json_num(st.loo_hl_min),
        json_num(st.loo_hl_max),
        st.loo_sign_stable,
        json_num(st.loo_max_influence),
        inf_run,
        st.outlier_driven,
        json_num(st.base_bimodality),
        json_num(st.cand_bimodality),
        json_num(st.spread_ratio),
        st.loo_bounded
    )
}

/// Format an [`crate::multi::PathAttribution`] JSON object.
pub(crate) fn format_attribution_json(a: &crate::multi::PathAttribution) -> String {
    format!(
        "{{\"self_delta_mean\": {}, \"callee_delta_mean\": {}, \"inclusive_delta_mean\": {}, \"self_share_of_change\": {}}}",
        json_num(a.self_delta_mean),
        json_num(a.callee_delta_mean),
        json_num(a.inclusive_delta_mean),
        a.self_share_of_change.map_or("null".into(), json_num)
    )
}

/// Format [`crate::stats::FdrDiagnostics`] as a JSON object.
pub(crate) fn format_fdr_diag_json(d: &crate::stats::FdrDiagnostics) -> String {
    format!(
        "{{\"tested\": {}, \"fdr_significant\": {}, \"alpha_eff\": {}, \"pi0_estimate\": {}}}",
        d.tested,
        d.fdr_significant,
        json_num(d.alpha_eff),
        json_num(d.pi0_estimate)
    )
}

/// Machine-readable multi-metric report, schema 2 (`"kind": "multi"`). Strictly enforces
/// `max_output_bytes`.
pub fn render_multi_json(mc: &MultiComparison, table: &FrameTable) -> Result<String, crate::Error> {
    let max = mc
        .channels
        .first()
        .map_or(crate::Limits::default().max_output_bytes, |c| {
            c.comparison.options.limits.max_output_bytes
        });
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema\": 2,");
    let _ = writeln!(out, "  \"kind\": \"multi\",");
    let _ = writeln!(
        out,
        "  \"tool\": {{\"name\": \"flamediff-stat\", \"version\": {}}},",
        json_str(env!("CARGO_PKG_VERSION"))
    );
    let _ = writeln!(out, "  \"global_fdr\": {},", mc.global_fdr);
    let _ = writeln!(
        out,
        "  \"global_fdr_diagnostics\": {},",
        format_fdr_diag_json(&mc.global_fdr_diag)
    );
    let warn_need: usize = mc.warnings.iter().map(|w| json_len(w) + 2).sum();
    over_budget_limit(out.len() + warn_need, max)?;
    let warnings: Vec<String> = mc.warnings.iter().map(|w| json_str(w)).collect();
    let _ = writeln!(out, "  \"warnings\": [{}],", warnings.join(", "));
    out.push_str("  \"channels\": [");
    for (ci, ch) in mc.channels.iter().enumerate() {
        if ci > 0 {
            out.push(',');
        }
        let cmp = &ch.comparison;
        let ch_warn: Vec<String> = cmp.warnings.iter().map(|w| json_str(w)).collect();
        let origins = cmp
            .stats
            .iter()
            .filter(|s| s.origin && matches!(s.verdict, Verdict::Regression | Verdict::Improvement))
            .count();
        let _ = write!(
            out,
            "\n    {{\n      \"name\": {},\n      \"kind\": {},\n      \"unit\": {},\n      \"ci_method\": {},\n      \"totals\": {{\"baseline_mean\": {}, \"candidate_mean\": {}, \"pooled_mean\": {}}},\n      \"summary\": {{\"nodes\": {}, \"tested\": {}, \"regressions\": {}, \"improvements\": {}, \"origins\": {}, \"demoted_unstable\": {}}},\n      \"fdr_diagnostics\": {},\n      \"warnings\": [{}],\n      \"paths\": [",
            json_str(&ch.name),
            json_str(ch.kind.name()),
            json_str(&cmp.unit),
            json_str(cmp.options.ci_method.name()),
            json_num(cmp.base_total_mean),
            json_num(cmp.cand_total_mean),
            json_num(cmp.pooled_total_mean),
            cmp.tree.len(),
            cmp.tested,
            cmp.regressions(),
            cmp.improvements(),
            origins,
            cmp.demoted_unstable,
            format_fdr_diag_json(&cmp.fdr_diag),
            ch_warn.join(", ")
        );
        over_budget_limit(out.len(), max)?;
        let mut first_p = true;
        for node in cmp.tree.preorder() {
            let s = &cmp.stats[node as usize];
            if s.verdict == Verdict::Untested {
                continue;
            }
            if !first_p {
                out.push(',');
            }
            first_p = false;
            let raw = cmp.path_names(node, table);
            let need: usize = raw.iter().map(|n| json_len(n) + 2).sum();
            over_budget_limit(out.len() + need, max)?;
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
            let attr = &ch.attribution.nodes[node as usize];
            let _ = write!(
                out,
                "\n        {{\"path\": [{}], \"verdict\": {}, \"origin\": {}, \"base_mean\": {}, \"cand_mean\": {}, \"delta_mean\": {}, \"delta_of_total\": {}, \"relative\": {}, \"ci\": [{}, {}], \"ci_method_effective\": {}, \"bca_acceleration_fallback\": {}, \"hl_shift\": {}, \"p\": {}, \"q\": {}, \"exact\": {}, \"cliffs_delta\": {}, \"demoted_unstable\": {}, \"base_self_mean\": {}, \"cand_self_mean\": {}, \"stability\": {}, \"attribution\": {}}}",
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
                json_str(s.ci_method_effective.name()),
                s.bca_acceleration_fallback,
                json_num(s.hl),
                json_num(s.p),
                json_num(s.q),
                s.exact,
                json_num(s.cliffs_delta),
                s.demoted_unstable,
                json_num(s.base_self_mean),
                json_num(s.cand_self_mean),
                format_stability_json(&s.stability),
                format_attribution_json(attr)
            );
            over_budget_limit(out.len(), max)?;
        }
        out.push_str("\n      ]\n    }");
    }
    out.push_str("\n  ],\n  \"cross_metric\": [");
    for (i, cm) in mc.cross_metric.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let need: usize = cm.path.iter().map(|&f| json_len(table.name(f)) + 2).sum();
        over_budget_limit(out.len() + need, max)?;
        let mut names = String::with_capacity(need);
        for (j, &f) in cm.path.iter().enumerate() {
            if j > 0 {
                names.push_str(", ");
            }
            json_str_into(&mut names, table.name(f));
        }
        let entries: Vec<String> = cm
            .entries
            .iter()
            .map(|e| {
                format!(
                    "{{\"channel\": {}, \"kind\": {}, \"verdict\": {}, \"origin\": {}, \"hl_of_total\": {}, \"delta_of_total\": {}, \"q\": {}}}",
                    json_str(&e.channel),
                    json_str(e.kind.name()),
                    json_str(e.verdict.name()),
                    e.origin,
                    json_num(e.hl_of_total),
                    json_num(e.delta_of_total),
                    json_num(e.q)
                )
            })
            .collect();
        let _ = write!(
            out,
            "\n    {{\"path\": [{}], \"tradeoff\": {}, \"entries\": [{}]}}",
            names,
            json_str(cm.tradeoff.name()),
            entries.join(", ")
        );
        over_budget_limit(out.len(), max)?;
    }
    out.push_str("\n  ]\n}\n");
    over_budget_limit(out.len(), max)?;
    Ok(out)
}
