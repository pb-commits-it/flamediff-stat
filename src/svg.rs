//! Self-contained differential icicle and flamegraph SVG.
//!
//! Supports top-down icicle (`SvgLayout::Icicle`, root at top, default) and classic bottom-up
//! flame graph (`SvgLayout::Flamegraph`, root on the bottom floor, callees stacked upward).
//! Frame width is the pooled mean inclusive weight over all runs (additive, so children never
//! exceed their parent and added or removed paths stay visible). Only paths that passed every gate
//! are coloured: vermilion for regressions (solid outline), cyanotype for improvements (dashed
//! outline), four steps by relative change; every coloured label also starts with its signed
//! change, so colour is never the only cue. Fonts are embedded as WOFF2; there is no script and no
//! external reference. Label text keeps at least 8% of the frame width free, measured with the
//! embedded monospace advance (`0.6 em`) for subset glyphs and a conservative `1.05 em` advance
//! for non-subset user frame characters.

use std::fmt::Write as _;

use crate::compare::{Comparison, PathStat, Verdict};
use crate::profile::FrameTable;
use crate::report::path_label;
use crate::tree::NodeId;

const FONT_400: &[u8] = include_bytes!("../assets/fonts/ibm-plex-mono-400-subset.woff2");
const FONT_600: &[u8] = include_bytes!("../assets/fonts/ibm-plex-mono-600-subset.woff2");

/// Width of the drawing in SVG user units.
pub const WIDTH: f64 = 1200.0;
const MARGIN: f64 = 24.0;
const ROW: f64 = 18.0;
const LABEL_PX: f64 = 11.0;
/// Advance of every glyph in the embedded monospace font, in em.
pub const ADVANCE_EM: f64 = 0.6;
/// Conservative advance in em used for non-subset Unicode characters in user frame names so
/// `>= 8%` label headroom holds even when fallback glyphs render at ~1 em.
pub const FALLBACK_ADVANCE_EM: f64 = 1.05;
/// Fraction of a frame's width that label text may use: 8.5% headroom with the embedded font,
/// still over 8% if a viewer falls back to DejaVu Sans Mono (advance 0.602 em).
pub const TEXT_FILL: f64 = 0.915;
/// Deepest row drawn.
pub const MAX_ROWS: u32 = 256;
/// Frames of a path shown in a frame's tooltip.
const TIP_FRAMES: usize = 16;
/// Characters of one frame name shown in a tooltip.
const TIP_NAME_CHARS: usize = 400;

/// At most `n` characters of `s`, keeping its end.
fn clip(s: &str, n: usize) -> std::borrow::Cow<'_, str> {
    let len = s.chars().count();
    if len <= n {
        std::borrow::Cow::Borrowed(s)
    } else {
        let tail: String = s.chars().skip(len - n).collect();
        std::borrow::Cow::Owned(format!("…{tail}"))
    }
}
/// Frames narrower than this fraction of the root are not drawn.
pub const MIN_FRAME: f64 = 0.001;

/// Colour theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    /// Bone paper, iron-gall ink.
    Light,
    /// Cyanotype night.
    Dark,
    /// Follows `prefers-color-scheme`.
    Auto,
}

/// Vertical orientation of the differential chart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SvgLayout {
    /// Root at the top, callees stacked downward (default).
    #[default]
    Icicle,
    /// Classic flame graph: root on the bottom floor, callees stacked upward.
    Flamegraph,
}

impl SvgLayout {
    /// Stable lowercase name.
    pub fn name(self) -> &'static str {
        match self {
            SvgLayout::Icicle => "icicle",
            SvgLayout::Flamegraph => "flamegraph",
        }
    }
}

/// Options for [`render_svg_with_options`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvgOptions {
    /// Colour theme.
    pub theme: Theme,
    /// Vertical chart orientation (`Icicle` or `Flamegraph`).
    pub layout: SvgLayout,
}

impl Default for SvgOptions {
    fn default() -> Self {
        SvgOptions {
            theme: Theme::Auto,
            layout: SvgLayout::Icicle,
        }
    }
}

/// One theme's palette (sRGB hex).
#[derive(Clone, Debug)]
pub struct Palette {
    /// Page background.
    pub paper: &'static str,
    /// Primary text.
    pub ink: &'static str,
    /// Secondary text.
    pub ink3: &'static str,
    /// Hairlines.
    pub rule: &'static str,
    /// Neutral frame fills (alternating by depth).
    pub neutral: [&'static str; 2],
    /// Regression ramp, weakest to strongest.
    pub red: [String; 4],
    /// Improvement ramp, weakest to strongest.
    pub blue: [String; 4],
    /// Callers of a regression origin (they changed because a callee did).
    pub red_caller: String,
    /// Callers of an improvement origin.
    pub blue_caller: String,
    /// Outline of regression frames.
    pub red_line: &'static str,
    /// Outline of improvement frames.
    pub blue_line: &'static str,
}

fn hex(c: &str) -> [f64; 3] {
    let h = c.trim_start_matches('#');
    let v = |i: usize| f64::from(u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0)) / 255.0;
    [v(0), v(2), v(4)]
}

fn to_hex(c: [f64; 3]) -> String {
    format!(
        "#{:02X}{:02X}{:02X}",
        (c[0] * 255.0).round() as u8,
        (c[1] * 255.0).round() as u8,
        (c[2] * 255.0).round() as u8
    )
}

fn mix(a: &str, b: &str, t: f64) -> String {
    let (a, b) = (hex(a), hex(b));
    to_hex([
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ])
}

/// WCAG relative luminance.
pub fn luminance(c: &str) -> f64 {
    let f = |v: f64| {
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let c = hex(c);
    0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
}

/// WCAG contrast ratio.
pub fn contrast(a: &str, b: &str) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

impl Palette {
    /// Palette of a concrete theme (`Auto` gives the light one).
    pub fn of(theme: Theme) -> Palette {
        match theme {
            Theme::Dark => {
                let (paper, red, blue) = ("#0A1834", "#EE5C40", "#88AEFF");
                Palette {
                    paper,
                    ink: "#E9E6DD",
                    ink3: "#9FA8BC",
                    rule: "#3A4766",
                    neutral: ["#14284F", "#1B315C"],
                    red: [0.25, 0.42, 0.58, 1.0].map(|t| mix(paper, red, t)),
                    blue: [0.2, 0.33, 0.45, 0.85].map(|t| mix(paper, blue, t)),
                    red_caller: mix(paper, red, 0.12),
                    blue_caller: mix(paper, blue, 0.1),
                    red_line: "#FF9680",
                    blue_line: "#88AEFF",
                }
            }
            _ => {
                let (paper, red, blue) = ("#EDEBE6", "#D8432A", "#1F3FA8");
                Palette {
                    paper,
                    ink: "#1B1B22",
                    ink3: "#52525C",
                    rule: "#BDBBB6",
                    neutral: ["#DCD9D2", "#E4E2DC"],
                    red: [0.25, 0.45, 0.65, 0.85].map(|t| mix(paper, red, t)),
                    blue: [0.22, 0.38, 0.52, 0.85].map(|t| mix(paper, blue, t)),
                    red_caller: mix(paper, red, 0.1),
                    blue_caller: mix(paper, blue, 0.08),
                    red_line: "#A82B16",
                    blue_line: "#1F3FA8",
                }
            }
        }
    }

    /// Text colour for a fill: ink or paper, whichever contrasts more.
    pub fn text_on(&self, fill: &str) -> &'static str {
        if contrast(fill, self.ink) >= contrast(fill, self.paper) {
            self.ink
        } else {
            self.paper
        }
    }

    /// Every fill the renderer can use, with its class name.
    pub fn fills(&self) -> Vec<(String, String)> {
        let mut v = vec![
            ("n0".to_string(), self.neutral[0].to_string()),
            ("n1".to_string(), self.neutral[1].to_string()),
        ];
        v.push(("ra".to_string(), self.red_caller.clone()));
        v.push(("ba".to_string(), self.blue_caller.clone()));
        for (i, c) in self.red.iter().enumerate() {
            v.push((format!("r{i}"), c.clone()));
        }
        for (i, c) in self.blue.iter().enumerate() {
            v.push((format!("b{i}"), c.clone()));
        }
        v
    }
}

/// Escape text for XML and drop characters XML 1.0 cannot carry.
pub fn xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' || c == '\u{7F}' => {
                out.push('\u{FFFD}')
            }
            c => out.push(c),
        }
    }
    out
}

/// True if `c` is covered by the embedded FD Mono WOFF2 subset.
pub fn is_embedded_glyph(c: char) -> bool {
    let u = c as u32;
    (0x20..=0x7E).contains(&u) || matches!(u, 0x00B7 | 0x00B1 | 0x00D7 | 0x2026 | 0x203A | 0x2212)
}

/// Conservative advance of `s` in `em`: `ADVANCE_EM` for embedded subset glyphs and
/// `FALLBACK_ADVANCE_EM` (`1.05 em`) for non-subset user frame characters.
pub fn text_advance_em(s: &str) -> f64 {
    s.chars()
        .map(|c| {
            if is_embedded_glyph(c) {
                ADVANCE_EM
            } else {
                FALLBACK_ADVANCE_EM
            }
        })
        .sum()
}

/// Characters of embedded monospace label text that fit in `width` user units with 8% headroom.
pub fn fit_chars(width: f64, font_px: f64) -> usize {
    let usable = (width - 6.0) * TEXT_FILL;
    if usable <= 0.0 {
        return 0;
    }
    (usable / (font_px * ADVANCE_EM)).floor() as usize
}

/// Shorten `s` to `n` characters, keeping its end (the most specific part of a symbol).
fn fit(s: &str, n: usize) -> Option<String> {
    let len = s.chars().count();
    if n < 3 {
        return None;
    }
    if len <= n {
        return Some(s.to_string());
    }
    let tail: String = s.chars().skip(len - (n - 1)).collect();
    Some(format!("…{tail}"))
}

/// Fit `s` inside `width` user units at `font_px`, using conservative advance for any non-subset
/// Unicode characters while matching [`fit`] identically for pure subset strings.
fn fit_measured(s: &str, width: f64, font_px: f64) -> Option<String> {
    let usable = (width - 6.0) * TEXT_FILL;
    if usable <= 0.0 {
        return None;
    }
    if s.chars().all(is_embedded_glyph) {
        return fit(s, fit_chars(width, font_px));
    }
    let max_em = usable / font_px;
    if max_em < 3.0 * ADVANCE_EM {
        return None;
    }
    if text_advance_em(s) <= max_em + 1e-9 {
        return Some(s.to_string());
    }
    let chars: Vec<char> = s.chars().collect();
    let mut used = ADVANCE_EM; // leading ellipsis `…`
    let mut keep = 0usize;
    for &ch in chars.iter().rev() {
        let adv = if is_embedded_glyph(ch) {
            ADVANCE_EM
        } else {
            FALLBACK_ADVANCE_EM
        };
        if used + adv > max_em + 1e-9 {
            break;
        }
        used += adv;
        keep += 1;
    }
    if keep < 2 {
        return None;
    }
    let tail: String = chars[chars.len() - keep..].iter().collect();
    Some(format!("…{tail}"))
}

fn step(rel: f64) -> usize {
    let r = rel.abs();
    if r < 0.05 {
        0
    } else if r < 0.10 {
        1
    } else if r < 0.20 {
        2
    } else {
        3
    }
}

fn pct(v: f64) -> String {
    if v.is_finite() {
        let s = format!("{:.1}%", v.abs() * 100.0);
        if v < 0.0 {
            format!("−{s}")
        } else {
            format!("+{s}")
        }
    } else {
        "new".into()
    }
}

fn class_of(s: &PathStat, depth: u32) -> String {
    let rel = if s.base_mean > 0.0 {
        s.hl / s.base_mean
    } else {
        f64::INFINITY
    };
    match (s.verdict, s.origin) {
        (Verdict::Regression, true) => format!("r{}", step(rel)),
        (Verdict::Improvement, true) => format!("b{}", step(rel)),
        (Verdict::Regression, false) => "ra".into(),
        (Verdict::Improvement, false) => "ba".into(),
        _ => format!("n{}", depth % 2),
    }
}

fn theme_css(p: &Palette) -> String {
    let mut css = format!(
        "--paper:{};--ink:{};--ink3:{};--rule:{};--rl:{};--bl:{};",
        p.paper, p.ink, p.ink3, p.rule, p.red_line, p.blue_line
    );
    for (name, fill) in p.fills() {
        let _ = write!(css, "--{name}:{fill};--{name}t:{};", p.text_on(&fill));
    }
    css
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// A drawn frame.
#[derive(Clone, Debug)]
pub struct Frame {
    /// Tree node.
    pub node: NodeId,
    /// Left edge.
    pub x: f64,
    /// Width.
    pub w: f64,
    /// Depth (row).
    pub depth: u32,
}

/// Lay out the drawn frames in pre-order for a drawing `inner` units wide. Returns the frames,
/// the number of hidden frames (narrower than [`MIN_FRAME`] of the root, with their subtrees)
/// and how many of those were flagged.
pub fn layout_frames(cmp: &Comparison, inner: f64) -> (Vec<Frame>, usize, usize) {
    let root = cmp.stats[0].pooled_mean.max(f64::MIN_POSITIVE);
    layout(cmp, inner / root)
}

fn layout(cmp: &Comparison, scale: f64) -> (Vec<Frame>, usize, usize) {
    let root = cmp.stats[0].pooled_mean.max(f64::MIN_POSITIVE);
    let mut frames = Vec::new();
    let (mut hidden, mut hidden_flagged) = (0usize, 0usize);
    let mut stack: Vec<(NodeId, f64)> = vec![(0, MARGIN)];
    while let Some((node, x)) = stack.pop() {
        let s = &cmp.stats[node as usize];
        let w = s.pooled_mean * scale;
        frames.push(Frame {
            node,
            x,
            w,
            depth: cmp.tree.depth[node as usize],
        });
        let mut cx = x;
        let mut kids = Vec::new();
        for &c in &cmp.tree.children[node as usize] {
            let cs = &cmp.stats[c as usize];
            if cs.pooled_mean / root < MIN_FRAME {
                // whole hidden subtree
                let mut st = vec![c];
                while let Some(h) = st.pop() {
                    hidden += 1;
                    if matches!(
                        cmp.stats[h as usize].verdict,
                        Verdict::Regression | Verdict::Improvement
                    ) {
                        hidden_flagged += 1;
                    }
                    st.extend(cmp.tree.children[h as usize].iter().copied());
                }
                continue;
            }
            kids.push((c, cx));
            cx += cs.pooled_mean * scale;
        }
        for k in kids.into_iter().rev() {
            stack.push(k);
        }
    }
    (frames, hidden, hidden_flagged)
}

/// Render the comparison as a self-contained icicle SVG document.
/// Fails with [`crate::Error::Limit`] instead of growing past `max_output_bytes`.
pub fn render_svg(
    cmp: &Comparison,
    table: &FrameTable,
    theme: Theme,
) -> Result<String, crate::Error> {
    render_svg_with_options(
        cmp,
        table,
        &SvgOptions {
            theme,
            layout: SvgLayout::Icicle,
        },
    )
}

/// Render the comparison as a self-contained SVG document with configurable [`SvgOptions`]
/// (theme and `Icicle` vs `Flamegraph` layout).
/// Fails with [`crate::Error::Limit`] instead of growing past `max_output_bytes`.
pub fn render_svg_with_options(
    cmp: &Comparison,
    table: &FrameTable,
    opts: &SvgOptions,
) -> Result<String, crate::Error> {
    let theme = opts.theme;
    let layout_mode = opts.layout;
    let inner = WIDTH - 2.0 * MARGIN;
    let root = cmp.stats[0].pooled_mean.max(f64::MIN_POSITIVE);
    let scale = inner / root;
    let (mut frames, hidden, hidden_flagged) = layout(cmp, scale);
    // Rows deeper than MAX_ROWS are not drawn either; they are reported separately.
    let (mut deep, mut deep_flagged) = (0usize, 0usize);
    frames.retain(|f| {
        if f.depth < MAX_ROWS {
            return true;
        }
        deep += 1;
        if matches!(
            cmp.stats[f.node as usize].verdict,
            Verdict::Regression | Verdict::Improvement
        ) {
            deep_flagged += 1;
        }
        false
    });
    let max_depth = frames.iter().map(|f| f.depth).max().unwrap_or(0);

    let top = 96.0;
    let icicle_h = f64::from(max_depth + 1) * ROW;
    let mut findings: Vec<&PathStat> = cmp
        .flagged(Verdict::Regression)
        .into_iter()
        .chain(cmp.flagged(Verdict::Improvement))
        .collect();
    findings.sort_by(|a, b| {
        b.origin
            .cmp(&a.origin)
            .then((a.verdict as u8).cmp(&(b.verdict as u8)))
            .then(b.delta_mean.abs().total_cmp(&a.delta_mean.abs()))
            .then(a.node.cmp(&b.node))
    });
    let callers = findings.iter().filter(|s| !s.origin).count();
    findings.retain(|s| s.origin);
    let shown = findings.len().min(8);
    let caller_row = usize::from(callers > 0);
    let table_top = top + icicle_h + 64.0;
    let height = table_top + 24.0 + ((shown + caller_row).max(1) as f64) * 17.0 + 48.0;

    let count = |v: Verdict| {
        cmp.stats
            .iter()
            .filter(|s| s.verdict == v && s.origin)
            .count()
    };
    let (regs, imps) = (count(Verdict::Regression), count(Verdict::Improvement));
    let headline = if cmp.regressions() + cmp.improvements() == 0 {
        format!(
            "No call path changed beyond run-to-run noise ({} paths tested)",
            cmp.tested
        )
    } else {
        format!(
            "{regs} regression origin{}, {imps} improvement origin{} in {} tested paths",
            if regs == 1 { "" } else { "s" },
            if imps == 1 { "" } else { "s" },
            cmp.tested
        )
    };
    let o = &cmp.options;
    let total = (cmp.cand_total_mean - cmp.base_total_mean) / cmp.base_total_mean;
    let meta = format!(
        "baseline {} runs · candidate {} runs · {} · total {} · Mann-Whitney U, {} q<={}, HL {}% CI, min change {:.2}%",
        cmp.n_base,
        cmp.n_cand,
        crate::report::sanitize(&cmp.unit),
        pct(total),
        match o.fdr {
            crate::stats::Fdr::Bh => "BH",
            crate::stats::Fdr::By => "BY",
        },
        o.alpha,
        crate::report::level(o.ci_level),
        o.min_delta * 100.0
    );
    let meta = fit(&meta, fit_chars(inner + 6.0, 11.0)).unwrap_or_default();

    let mut desc = format!("{headline}. ");
    for s in findings.iter().take(5) {
        let _ = write!(
            desc,
            "{} {} {}{}. ",
            s.verdict.name(),
            pct(s.delta_mean / cmp.scale),
            path_label(cmp, s.node, table, 120),
            if s.origin { " (origin)" } else { "" }
        );
    }

    let mut out = String::with_capacity(64 * 1024 + frames.len() * 300);
    let _ = write!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {WIDTH} {height}\" width=\"100%\" role=\"img\" aria-labelledby=\"fd-title fd-desc\" font-family=\"'FD Mono', 'DejaVu Sans Mono', ui-monospace, monospace\">\n<title id=\"fd-title\">{}</title>\n<desc id=\"fd-desc\">{}</desc>\n<style>\n",
        xml(&headline),
        xml(&desc)
    );
    let _ = write!(
        out,
        "@font-face{{font-family:'FD Mono';font-weight:400;src:url(data:font/woff2;base64,{}) format('woff2')}}\n@font-face{{font-family:'FD Mono';font-weight:600;src:url(data:font/woff2;base64,{}) format('woff2')}}\n",
        base64(FONT_400),
        base64(FONT_600)
    );
    match theme {
        Theme::Light => {
            let _ = writeln!(out, "svg{{{}}}", theme_css(&Palette::of(Theme::Light)));
        }
        Theme::Dark => {
            let _ = writeln!(out, "svg{{{}}}", theme_css(&Palette::of(Theme::Dark)));
        }
        Theme::Auto => {
            let _ = writeln!(
                out,
                "svg{{{}}}\n@media (prefers-color-scheme: dark){{svg{{{}}}}}",
                theme_css(&Palette::of(Theme::Light)),
                theme_css(&Palette::of(Theme::Dark))
            );
        }
    }
    out.push_str(".bg{fill:var(--paper)}.h{fill:var(--ink);font-size:15px;font-weight:600}.m{fill:var(--ink3);font-size:11px}.k{fill:var(--ink3);font-size:10px;letter-spacing:.06em}.rule{stroke:var(--rule);stroke-width:1}.f text{font-size:11px;pointer-events:none}.f rect{stroke:var(--paper);stroke-width:.5}.reg rect{stroke:var(--rl);stroke-width:1.5}.imp rect{stroke:var(--bl);stroke-width:1.5;stroke-dasharray:3 2}.t{font-size:11px;fill:var(--ink)}.t2{font-size:11px;fill:var(--ink3)}.num{font-variant-numeric:tabular-nums}");
    for (name, _) in Palette::of(Theme::Light).fills() {
        let _ = write!(
            out,
            ".{name} rect{{fill:var(--{name})}}.{name} text{{fill:var(--{name}t)}}"
        );
    }
    out.push_str("\n</style>\n");
    let _ = writeln!(
        out,
        "<rect class=\"bg\" x=\"0\" y=\"0\" width=\"{WIDTH}\" height=\"{height}\"/>"
    );
    let _ = writeln!(
        out,
        "<text class=\"h\" x=\"{MARGIN}\" y=\"40\">{}</text>\n<text class=\"m num\" x=\"{MARGIN}\" y=\"62\">{}</text>\n<line class=\"rule\" x1=\"{MARGIN}\" y1=\"76.5\" x2=\"{}\" y2=\"76.5\"/>",
        xml(&fit(&headline, fit_chars(inner + 6.0, 15.0)).unwrap_or_default()),
        xml(&meta),
        WIDTH - MARGIN
    );

    // Chart frames (top-down icicle or bottom-up flamegraph)
    out.push_str("<g aria-hidden=\"true\">\n");
    for f in &frames {
        let s = &cmp.stats[f.node as usize];
        let y = match layout_mode {
            SvgLayout::Icicle => top + f64::from(f.depth) * ROW,
            SvgLayout::Flamegraph => top + f64::from(max_depth - f.depth) * ROW,
        };
        let class = class_of(s, f.depth);
        let kind = match s.verdict {
            Verdict::Regression => " reg",
            Verdict::Improvement => " imp",
            _ => "",
        };
        let name = if f.node == 0 {
            "all".to_string()
        } else {
            crate::report::sanitize(&clip(table.name(cmp.tree.frame[f.node as usize]), 512))
        };
        let shift = s.hl / cmp.scale;
        let label = match s.verdict {
            Verdict::Regression | Verdict::Improvement => format!("{} {name}", pct(shift)),
            _ => name.clone(),
        };
        let full = if f.node == 0 {
            "all".to_string()
        } else {
            // the last TIP_FRAMES frames of the path keep tooltips linear in depth
            let names = cmp.path_names(f.node, table);
            let skip = names.len().saturating_sub(TIP_FRAMES);
            let mut parts: Vec<String> = Vec::with_capacity(TIP_FRAMES + 1);
            if skip > 0 {
                parts.push(format!("… {skip} more"));
            }
            parts.extend(
                names[skip..]
                    .iter()
                    .map(|n| crate::report::sanitize(&clip(n, TIP_NAME_CHARS))),
            );
            parts.join(" › ")
        };
        let tip = format!(
            "{full}\nmean per run: baseline {} · candidate {} ({})\n{}",
            crate::report::human(s.base_mean),
            crate::report::human(s.cand_mean),
            if s.base_mean > 0.0 {
                pct((s.cand_mean - s.base_mean) / s.base_mean)
            } else {
                "new".into()
            },
            match s.verdict {
                Verdict::Untested => "not tested (below --min-weight)".to_string(),
                _ => {
                    let cd = if s.cliffs_delta.is_finite() {
                        if s.cliffs_delta < 0.0 {
                            format!("−{:.2}", s.cliffs_delta.abs())
                        } else {
                            format!("+{:.2}", s.cliffs_delta)
                        }
                    } else {
                        "-".into()
                    };
                    let stab = if s.demoted_unstable {
                        "LOO outlier-driven (demoted)"
                    } else if s.stability.outlier_driven {
                        "LOO outlier-driven"
                    } else {
                        "LOO stable"
                    };
                    format!(
                        "{}{} · HL shift {} of total, {}% CI [{}, {}] · p {:.2e} · q {:.2e} · Cliff's d {} · {}",
                        s.verdict.name(),
                        if s.origin { " (origin)" } else { "" },
                        pct(s.hl / cmp.scale),
                        crate::report::level(cmp.options.ci_level),
                        pct(s.ci.0 / cmp.scale),
                        pct(s.ci.1 / cmp.scale),
                        s.p,
                        s.q,
                        cd,
                        stab
                    )
                }
            }
        );
        let _ = write!(
            out,
            "<g class=\"f {class}{kind}\"><title>{}</title><rect x=\"{:.2}\" y=\"{y:.1}\" width=\"{:.2}\" height=\"{}\"/>",
            xml(&tip),
            f.x,
            f.w.max(0.5),
            ROW - 1.0
        );
        if let Some(text) = fit_measured(&label, f.w, LABEL_PX) {
            let _ = write!(
                out,
                "<text x=\"{:.2}\" y=\"{:.1}\">{}</text>",
                f.x + 3.0,
                y + 12.5,
                xml(&text)
            );
        }
        out.push_str("</g>\n");
        if out.len() as u64 > cmp.options.limits.max_output_bytes {
            return Err(crate::Error::limit(
                "report",
                "report bytes (--max-output-bytes)",
                cmp.options.limits.max_output_bytes,
            ));
        }
    }
    out.push_str("</g>\n");

    // Legend
    let ly = top + icicle_h + 22.0;
    let mut lx = MARGIN;
    let _ = write!(out, "<g class=\"legend\">");
    for (cls, kind, label) in [
        ("r2", " reg", "regression origin (solid outline)"),
        ("ra", " reg", "its callers"),
        ("b2", " imp", "improvement origin (dashed)"),
        ("n0", "", "no significant change"),
    ] {
        let _ = write!(
            out,
            "<g class=\"f {cls}{kind}\"><rect x=\"{lx}\" y=\"{}\" width=\"22\" height=\"12\"/></g><text class=\"t2\" x=\"{}\" y=\"{}\">{label}</text>",
            ly - 10.0,
            lx + 30.0,
            ly
        );
        lx += 30.0 + label.chars().count() as f64 * 6.6 + 24.0;
    }
    let _ = writeln!(
        out,
        "<text class=\"t2\" x=\"{lx}\" y=\"{ly}\">shade: origin changed &lt;5%, &lt;10%, &lt;20%, 20%+</text></g>"
    );

    // Findings table
    let _ = writeln!(
        out,
        "<line class=\"rule\" x1=\"{MARGIN}\" y1=\"{:.1}\" x2=\"{}\" y2=\"{:.1}\"/>",
        table_top - 22.5,
        WIDTH - MARGIN,
        table_top - 22.5
    );
    let cols = [
        MARGIN,
        MARGIN + 110.0,
        MARGIN + 196.0,
        MARGIN + 340.0,
        MARGIN + 420.0,
    ];
    let _ = writeln!(
        out,
        "<text class=\"k\" x=\"{}\" y=\"{table_top}\">ROLE</text><text class=\"k\" x=\"{}\" y=\"{table_top}\">CHANGE</text><text class=\"k\" x=\"{}\" y=\"{table_top}\">{}% CI (HL)</text><text class=\"k\" x=\"{}\" y=\"{table_top}\">Q</text><text class=\"k\" x=\"{}\" y=\"{table_top}\">PATH (CALLER › FRAME)</text>",
        cols[0],
        cols[1],
        cols[2],
        crate::report::level(cmp.options.ci_level),
        cols[3],
        cols[4]
    );
    if findings.is_empty() {
        let _ = writeln!(
            out,
            "<text class=\"t2\" x=\"{MARGIN}\" y=\"{}\">none: every tested path is within run-to-run noise</text>",
            table_top + 20.0
        );
    }
    let path_width = WIDTH - MARGIN - cols[4] + 6.0;
    for (i, s) in findings.iter().take(shown).enumerate() {
        let y = table_top + 20.0 + i as f64 * 17.0;
        let what = match (s.verdict, s.origin) {
            (Verdict::Regression, true) => "origin",
            (Verdict::Regression, false) => "caller",
            (_, true) => "origin",
            (_, false) => "caller",
        };
        let raw_path = path_label(cmp, s.node, table, 512);
        let fitted_path = fit_measured(&raw_path, path_width, 11.0).unwrap_or_default();
        let _ = writeln!(
            out,
            "<text class=\"t num\" x=\"{}\" y=\"{y}\">{}</text><text class=\"t num\" x=\"{}\" y=\"{y}\">{}</text><text class=\"t num\" x=\"{}\" y=\"{y}\">[{}, {}]</text><text class=\"t num\" x=\"{}\" y=\"{y}\">{:.1e}</text><text class=\"t\" x=\"{}\" y=\"{y}\">{}</text>",
            cols[0],
            what,
            cols[1],
            pct(s.hl / cmp.scale),
            cols[2],
            pct(s.ci.0 / cmp.scale),
            pct(s.ci.1 / cmp.scale),
            cols[3],
            s.q,
            cols[4],
            xml(&fitted_path)
        );
    }
    if callers > 0 {
        let y = table_top + 20.0 + shown as f64 * 17.0;
        let _ = writeln!(
            out,
            "<text class=\"t2\" x=\"{}\" y=\"{y}\">callers</text><text class=\"t2\" x=\"{}\" y=\"{y}\">{callers} enclosing path{} changed with {} (light tint above; all in --json)</text>",
            cols[0],
            cols[1],
            if callers == 1 { "" } else { "s" },
            if shown == 1 {
                "this origin"
            } else {
                "these origins"
            }
        );
    }
    let foot_y = height - 18.0;
    let more = if findings.len() > shown {
        format!(" · {} more origins in --json", findings.len() - shown)
    } else {
        String::new()
    };
    let deep_note = if deep > 0 {
        format!(" · {deep} frames below row {MAX_ROWS} not drawn ({deep_flagged} flagged)")
    } else {
        String::new()
    };
    let foot = format!(
        "origin: flagged callees explain < half its change · width: mean inclusive weight ({} runs) · {hidden} frames < 0.1% hidden ({hidden_flagged} flagged){deep_note}{more}",
        cmp.n_base + cmp.n_cand
    );
    let _ = writeln!(
        out,
        "<text class=\"t2\" x=\"{MARGIN}\" y=\"{foot_y}\">{}</text>\n</svg>",
        xml(&fit(&foot, fit_chars(inner + 6.0, 11.0)).unwrap_or_default())
    );
    if out.len() as u64 > cmp.options.limits.max_output_bytes {
        return Err(crate::Error::limit(
            "report",
            "report bytes (--max-output-bytes)",
            cmp.options.limits.max_output_bytes,
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fill_meets_wcag_aa_with_its_label_colour() {
        for theme in [Theme::Light, Theme::Dark] {
            let p = Palette::of(theme);
            for (name, fill) in p.fills() {
                let c = contrast(&fill, p.text_on(&fill));
                assert!(c >= 4.5, "{theme:?} {name} {fill}: {c:.2}");
            }
            assert!(contrast(p.paper, p.ink) >= 7.0);
            assert!(contrast(p.paper, p.ink3) >= 4.5, "{theme:?} secondary text");
        }
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn xml_escaping_and_invalid_characters() {
        assert_eq!(xml("a<b>&\"'"), "a&lt;b&gt;&amp;&quot;&apos;");
        assert_eq!(xml("x\u{1}y\u{FFFF}"), "x\u{FFFD}y\u{FFFD}");
    }

    #[test]
    fn label_fitting_keeps_headroom() {
        for w in [10.0, 40.0, 100.0, 333.3, 1152.0] {
            let n = fit_chars(w, LABEL_PX);
            let used = n as f64 * LABEL_PX * ADVANCE_EM;
            assert!(used <= (w - 6.0).max(0.0) * TEXT_FILL + 1e-9);
        }
        assert_eq!(fit("abcdef", 4).unwrap(), "…def");
        assert_eq!(fit("abc", 2), None);
    }
}
