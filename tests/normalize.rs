//! Symbol normalization: aligning frames across builds without merging distinct functions.

use flamediff_stat::normalize::{NormalizeOptions, normalize_symbol};

fn n(raw: &str) -> String {
    normalize_symbol(raw, &NormalizeOptions::default()).into_owned()
}

#[test]
fn rust_legacy_hash_is_removed_mangled_and_demangled() {
    assert_eq!(
        n("_ZN9flamediff4tree5build17h0123456789abcdefE"),
        "flamediff::tree::build"
    );
    assert_eq!(
        n("flamediff::tree::build::h0123456789abcdef"),
        "flamediff::tree::build"
    );
    // Two builds of the same function with different hashes align.
    assert_eq!(
        n("_ZN3app4work17h1111111111111111E"),
        n("_ZN3app4work17h2222222222222222E")
    );
}

#[test]
fn rust_legacy_llvm_suffix_is_removed() {
    assert_eq!(
        n("_ZN9backtrace3foo17hbb467fcdaea5d79bE.llvm.A5310EB9"),
        "backtrace::foo"
    );
}

#[test]
fn rust_v0_crate_disambiguator_is_removed_generics_kept() {
    let a = n("_RINvNtCs1234_7mycrate3foo3barmEB4_");
    let b = n("_RINvNtCs1234_7mycrate3foo3baryEB4_");
    assert_eq!(a, "mycrate::foo::bar::<u32>");
    assert_eq!(b, "mycrate::foo::bar::<u64>");
    assert_ne!(a, b, "distinct v0 instantiations must not merge");
    // Real rustc v0 symbols (`-C symbol-mangling-version=v0`, `fn bar<T>` at u32 and u64).
    assert_eq!(n("_RINvCsVq7X8N0gnP_1m3barmEB2_"), "m::bar::<u32>");
    assert_eq!(n("_RINvCsVq7X8N0gnP_1m3baryEB2_"), "m::bar::<u64>");
    // perf-style demangled v0 with a crate disambiguator in brackets
    assert_eq!(
        n("mycrate[5c1c8e1b7a0f4d77]::foo::bar"),
        "mycrate::foo::bar"
    );
}

#[test]
fn cpp_demangled_with_params_so_overloads_stay_distinct() {
    assert_eq!(n("_ZN5space3fooEi"), "space::foo(int)");
    assert_eq!(n("_ZN5space3fooEd"), "space::foo(double)");
}

#[test]
fn compiler_clone_suffix_chains_are_removed_from_native_symbols() {
    assert_eq!(n("memcpy.cold"), "memcpy");
    assert_eq!(n("parse_header.constprop.0.isra.0"), "parse_header");
    assert_eq!(n("hash_block.part.3"), "hash_block");
    assert_eq!(n("inflate_fast.lto_priv.0"), "inflate_fast");
    assert_eq!(n("compress.cold.1"), "compress");
    assert_eq!(n("do_work.llvm.1234567890"), "do_work");
    assert_eq!(n("_ZN5space3fooEi.cold"), "space::foo(int)");
    assert_eq!(
        n("space::foo(int) [clone .constprop.0] [clone .cold]"),
        "space::foo(int)"
    );
    assert_eq!(n("app::run::h0123456789abcdef.llvm.42"), "app::run");
}

#[test]
fn dotted_names_from_go_and_python_are_untouched() {
    assert_eq!(n("net/http.(*conn).serve"), "net/http.(*conn).serve");
    assert_eq!(n("runtime.mallocgc"), "runtime.mallocgc");
    assert_eq!(n("main.(*Server).part.1"), "main.(*Server).part.1");
    assert_eq!(n("json.decoder.raw_decode"), "json.decoder.raw_decode");
}

#[test]
fn perf_offsets_are_removed() {
    assert_eq!(n("do_syscall_64+0x5d"), "do_syscall_64");
    assert_eq!(n("app::run::h0123456789abcdef+0x1f"), "app::run");
    assert_eq!(n("[unknown]"), "[unknown]");
}

#[test]
fn py_spy_line_numbers_are_removed_by_default() {
    assert_eq!(n("parse (app/io.py:123)"), "parse (app/io.py)");
    assert_eq!(n("<module> (main.py:1)"), "<module> (main.py)");
    let keep = NormalizeOptions {
        strip_lines: false,
        ..NormalizeOptions::default()
    };
    assert_eq!(
        normalize_symbol("parse (app/io.py:123)", &keep),
        "parse (app/io.py:123)"
    );
}

#[test]
fn same_name_in_different_modules_stays_distinct() {
    assert_ne!(
        n("_ZN1a4work17h1111111111111111E"),
        n("_ZN1b4work17h1111111111111111E")
    );
    assert_ne!(n("a::work"), n("b::work"));
}

#[test]
fn every_step_can_be_switched_off() {
    let none = NormalizeOptions::none();
    for raw in [
        "_ZN3app4work17h1111111111111111E",
        "memcpy.cold",
        "do_syscall_64+0x5d",
        "parse (app/io.py:123)",
    ] {
        assert_eq!(normalize_symbol(raw, &none), raw);
    }
    let keep_hashes = NormalizeOptions {
        strip_hashes: false,
        ..NormalizeOptions::default()
    };
    assert_eq!(
        normalize_symbol("_ZN3app4work17h1111111111111111E", &keep_hashes),
        "app::work::h1111111111111111"
    );
}

#[test]
fn pathological_mangled_input_does_not_panic() {
    let deep = format!("_Z{}", "N1a".repeat(5000));
    let _ = n(&deep);
    let long = format!("_ZN{}E", "3abc".repeat(10_000));
    let _ = n(&long);
    let _ = n("_R");
    let _ = n("_ZN");
    let _ = n("+0x");
    let _ = n(".cold");
}

mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]
        #[test]
        fn normalization_is_idempotent(raw in "\\PC{0,64}") {
            let once = n(&raw);
            let twice = n(&once);
            prop_assert_eq!(once, twice);
        }

        #[test]
        fn normalization_is_idempotent_on_symbol_like_input(
            base in "[a-z_]{1,8}(::[a-z_]{1,8}){0,3}",
            hash in "[0-9a-f]{16}",
            sfx in prop::sample::select(vec!["", ".cold", ".part.1", ".isra.0", ".constprop.2", ".llvm.77"]),
            off in prop::sample::select(vec!["", "+0x1f", "+0xabc"]),
        ) {
            let raw = format!("{base}::h{hash}{sfx}{off}");
            let once = n(&raw);
            prop_assert_eq!(&once, &base);
            prop_assert_eq!(n(&once), once.clone());
        }
    }
}
