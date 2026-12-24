//! Differential icicle SVG: layout invariants, self-containment, escaping, accessibility.

use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::svg::{Theme, layout_frames, render_svg};
use flamediff_stat::{CompareOptions, Format, FrameTable, Profile, compare};

fn runs(table: &mut FrameTable, tag: &str, n: u32, stacks: &[(&str, f64)]) -> Vec<Profile> {
    (0..n)
        .map(|i| {
            let s: Vec<(Vec<u32>, f64)> = stacks
                .iter()
                .map(|(p, w)| {
                    let path = p
                        .split(';')
                        .map(|f| table.intern_raw("t", f).unwrap())
                        .collect();
                    (path, w * (1.0 + 0.01 * f64::from(i % 5)))
                })
                .collect();
            Profile::from_stacks(&format!("{tag}-{i}"), Format::Collapsed, "samples", &s).unwrap()
        })
        .collect()
}

fn scenario() -> (FrameTable, flamediff_stat::Comparison) {
    let mut t = FrameTable::new(NormalizeOptions::default());
    // `old` exists only in the baseline, `new <&>` only in the candidate, `hot` regresses.
    let base = runs(
        &mut t,
        "b",
        10,
        &[
            ("main;a;hot", 400.0),
            ("main;a;warm", 200.0),
            ("main;old", 150.0),
            ("main;tiny", 0.5),
        ],
    );
    let cand = runs(
        &mut t,
        "c",
        10,
        &[
            ("main;a;hot", 520.0),
            ("main;a;warm", 200.0),
            ("main;new <&>\"'", 150.0),
            ("main;tiny", 0.5),
        ],
    );
    let cmp = compare(&base, &cand, &CompareOptions::default()).unwrap();
    (t, cmp)
}

#[test]
fn layout_is_an_icicle() {
    let (_, cmp) = scenario();
    let (frames, hidden, _) = layout_frames(&cmp, 1000.0);
    assert_eq!(hidden, 1, "the 0.5-sample frame is under 0.1% of the root");
    let by_node: std::collections::HashMap<u32, &flamediff_stat::svg::Frame> =
        frames.iter().map(|f| (f.node, f)).collect();
    assert!((by_node[&0].w - 1000.0).abs() < 1e-9);
    for f in &frames {
        if f.node == 0 {
            continue;
        }
        let parent = by_node[&cmp.tree.parent[f.node as usize]];
        assert_eq!(f.depth, parent.depth + 1);
        assert!(
            f.x >= parent.x - 1e-9 && f.x + f.w <= parent.x + parent.w + 1e-9,
            "contained"
        );
    }
    // siblings do not overlap and never exceed the parent
    for f in &frames {
        let mut kids: Vec<_> = frames
            .iter()
            .filter(|k| k.node != 0 && cmp.tree.parent[k.node as usize] == f.node)
            .collect();
        kids.sort_by(|a, b| a.x.total_cmp(&b.x));
        for w in kids.windows(2) {
            assert!(w[0].x + w[0].w <= w[1].x + 1e-9, "overlap");
        }
        let sum: f64 = kids.iter().map(|k| k.w).sum();
        assert!(sum <= f.w + 1e-9);
    }
    // added and removed paths are both drawn with non-zero width
    let names: Vec<String> = frames
        .iter()
        .filter(|f| f.node != 0)
        .map(|f| cmp.tree.frame[f.node as usize].to_string())
        .collect();
    assert!(names.len() >= 6);
    assert!(frames.iter().all(|f| f.w > 0.0));
}

#[test]
fn svg_is_self_contained_escaped_and_accessible() {
    let (t, cmp) = scenario();
    for theme in [Theme::Light, Theme::Dark, Theme::Auto] {
        let svg = render_svg(&cmp, &t, theme).unwrap();
        assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(svg.contains("role=\"img\""));
        assert!(svg.contains("<title id=\"fd-title\">") && svg.contains("<desc id=\"fd-desc\">"));
        assert_eq!(svg.matches("data:font/woff2;base64,").count(), 2);
        assert!(!svg.contains("<script"));
        let without_ns = svg.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
        assert!(!without_ns.contains("http://") && !without_ns.contains("https://"));
        assert!(!without_ns.contains("href"));
        // hostile frame name is escaped
        assert!(svg.contains("new &lt;&amp;&gt;&quot;&apos;"));
        assert!(!svg.contains("new <&>"));
        assert!(
            svg.contains("class=\"f r") && svg.contains(" reg\""),
            "origin coloured"
        );
        assert!(
            svg.contains("+30.0% hot") || svg.contains("% hot"),
            "signed label"
        );
        assert!(svg.trim_end().ends_with("</svg>"));
    }
    let auto = render_svg(&cmp, &t, Theme::Auto).unwrap();
    assert!(auto.contains("@media (prefers-color-scheme: dark)"));
}

#[test]
fn quiet_comparison_renders_no_colour() {
    let mut t = FrameTable::new(NormalizeOptions::default());
    let base = runs(&mut t, "b", 8, &[("main;a", 100.0), ("main;b", 50.0)]);
    let cand = runs(&mut t, "c", 8, &[("main;a", 100.0), ("main;b", 50.0)]);
    let cmp = compare(&base, &cand, &CompareOptions::default()).unwrap();
    let svg = render_svg(&cmp, &t, Theme::Light).unwrap();
    assert!(svg.contains("No call path changed beyond run-to-run noise"));
    // only the two legend swatches carry the regression class, one the improvement class
    assert_eq!(svg.matches(" reg\"").count(), 2);
    assert_eq!(svg.matches(" imp\"").count(), 1);
}

#[test]
fn rows_below_the_depth_cap_are_reported_separately() {
    let mut t = FrameTable::new(NormalizeOptions::none());
    let chain: String = (0..300)
        .map(|i| format!("f{i}"))
        .collect::<Vec<_>>()
        .join(";");
    let base = runs(&mut t, "b", 6, &[(&chain, 100.0)]);
    let cand = runs(&mut t, "c", 6, &[(&chain, 100.0)]);
    let cmp = compare(&base, &cand, &CompareOptions::default()).unwrap();
    let svg = render_svg(&cmp, &t, Theme::Light).unwrap();
    assert!(
        svg.contains("0 frames &lt; 0.1% hidden"),
        "width filter hid nothing"
    );
    assert!(svg.contains("frames below row 256 not drawn"));
}
