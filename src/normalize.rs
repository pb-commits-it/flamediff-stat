//! Symbol normalization so that the same function aligns across two builds.
//!
//! Steps, in order (each can be switched off):
//! 1. `+0x1f` instruction offsets appended by `perf` are removed.
//! 2. Rust (legacy and v0) and C++ Itanium symbols are demangled. Rust hashes are dropped;
//!    C++ parameter lists are kept so overloads stay distinct.
//! 3. Rust `::h<16 hex>` hashes and v0 crate disambiguators (`krate[0123abcd]::`) in already
//!    demangled text are removed.
//! 4. Compiler clone suffix chains (`.llvm.N`, `.cold`, `.cold.N`, `.part.N`, `.isra.N`,
//!    `.constprop.N`, `.lto_priv.N`, and ` [clone .x]`) are removed, but only from native-looking
//!    symbols: the remaining base contains `::` or no `.` at all. Go (`main.(*T).part.1`) and
//!    Python dotted names are left alone.
//! 5. py-spy line numbers are dropped: `parse (app/io.py:123)` becomes `parse (app/io.py)`.
//!
//! The whole pipeline runs to a fixed point, which makes it idempotent.
//!
//! Known limitation: Rust legacy mangling encodes generic instantiations only in the hash, so
//! dropping the hash merges `Vec<u32>::push` and `Vec<u64>::push`. Use `strip_hashes: false`
//! (`--keep-hashes`) when that matters; v0 mangling keeps generic arguments in the name.

use std::borrow::Cow;

/// Which normalization steps run. `Default` enables all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NormalizeOptions {
    /// Remove `+0x..` offsets.
    pub strip_offsets: bool,
    /// Demangle Rust and C++ symbols.
    pub demangle: bool,
    /// Remove Rust hashes and v0 crate disambiguators.
    pub strip_hashes: bool,
    /// Remove compiler clone suffixes from native symbols.
    pub strip_suffixes: bool,
    /// Remove `:line` from py-spy style `name (file:line)` frames.
    pub strip_lines: bool,
}

impl Default for NormalizeOptions {
    fn default() -> Self {
        NormalizeOptions {
            strip_offsets: true,
            demangle: true,
            strip_hashes: true,
            strip_suffixes: true,
            strip_lines: true,
        }
    }
}

impl NormalizeOptions {
    /// Every step off: frames are used exactly as written.
    pub fn none() -> Self {
        NormalizeOptions {
            strip_offsets: false,
            demangle: false,
            strip_hashes: false,
            strip_suffixes: false,
            strip_lines: false,
        }
    }

    fn is_none(&self) -> bool {
        *self == Self::none()
    }
}

/// Longest mangled symbol handed to a demangler; longer names are kept verbatim.
const MAX_DEMANGLE_INPUT: usize = 4096;
/// Longest demangled output accepted; longer output falls back to the mangled name.
const MAX_DEMANGLE_OUTPUT: usize = 65_536;

/// Names longer than this are used verbatim (no real symbol is this long).
pub const MAX_NORMALIZE_LEN: usize = 64 * 1024;

/// Normalize one frame name.
pub fn normalize_symbol<'a>(raw: &'a str, opts: &NormalizeOptions) -> Cow<'a, str> {
    if opts.is_none() || raw.len() > MAX_NORMALIZE_LEN {
        return Cow::Borrowed(raw);
    }
    let mut cur: Cow<'a, str> = Cow::Borrowed(raw);
    for _ in 0..4 {
        let next = step(&cur, opts);
        if next == cur.as_ref() {
            break;
        }
        cur = Cow::Owned(next);
    }
    cur
}

fn step(s: &str, o: &NormalizeOptions) -> String {
    let mut s: String = s.to_string();
    if o.strip_offsets {
        s = strip_offset(&s).to_string();
    }
    if o.demangle {
        if let Some(d) = demangle(&s, o) {
            s = d;
        }
    }
    if o.strip_suffixes {
        s = strip_clone_brackets(&s).to_string();
        s = strip_suffix_chain(&s).to_string();
    }
    if o.strip_hashes {
        s = strip_rust_hash(&s).to_string();
        s = strip_crate_disambiguators(&s);
        if o.strip_suffixes {
            s = strip_suffix_chain(&s).to_string();
        }
    }
    if o.strip_lines {
        s = strip_line(&s);
    }
    s
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn strip_offset(s: &str) -> &str {
    match s.rfind("+0x") {
        Some(i) if i > 0 && is_hex(&s[i + 3..]) => &s[..i],
        _ => s,
    }
}

fn demangle(s: &str, o: &NormalizeOptions) -> Option<String> {
    if s.len() > MAX_DEMANGLE_INPUT {
        return None;
    }
    if s.starts_with("_R") || s.starts_with("_ZN") || s.starts_with("__ZN") {
        if let Ok(d) = rustc_demangle::try_demangle(s) {
            let out = if o.strip_hashes {
                format!("{d:#}")
            } else {
                format!("{d}")
            };
            // rustc-demangle accepts any `_ZN..E` nested name; when a C++ parameter list follows
            // it reports the remainder as a suffix, which we leave to the C++ demangler.
            if !out.is_empty() && out.len() <= MAX_DEMANGLE_OUTPUT && !has_cpp_params(s) {
                return Some(out);
            }
        }
    }
    if s.starts_with("_Z") {
        let mangled = if o.strip_suffixes {
            strip_suffix_chain(s)
        } else {
            s
        };
        let parse = cpp_demangle::ParseOptions::default().recursion_limit(64);
        let demo = cpp_demangle::DemangleOptions::new().recursion_limit(64);
        if let Ok(sym) = cpp_demangle::Symbol::new_with_options(mangled.as_bytes(), &parse) {
            if let Ok(out) = sym.demangle_with_options(&demo) {
                if !out.is_empty() && out.len() <= MAX_DEMANGLE_OUTPUT {
                    return Some(out);
                }
            }
        }
    }
    None
}

/// `_ZN5space3fooEi`: bytes after the closing `E` of the nested name that are not a `.suffix`
/// mean a C++ function encoding with parameters.
fn has_cpp_params(s: &str) -> bool {
    let body = s.trim_start_matches('_').trim_start_matches('Z');
    if !body.starts_with('N') {
        return false;
    }
    // Walk `N (<len><ident>)* E`.
    let b = body.as_bytes();
    let mut i = 1;
    while i < b.len() && b[i].is_ascii_digit() {
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let Ok(len) = body[start..i].parse::<usize>() else {
            return false;
        };
        i = match i.checked_add(len) {
            Some(v) if v <= b.len() => v,
            _ => return false,
        };
    }
    if i < b.len() && b[i] == b'E' {
        let rest = &body[i + 1..];
        !rest.is_empty() && !rest.starts_with('.')
    } else {
        false
    }
}

fn strip_clone_brackets(s: &str) -> &str {
    let mut cur = s;
    for _ in 0..16 {
        if !cur.ends_with(']') {
            break;
        }
        match cur.rfind(" [clone .") {
            Some(i) if !cur[i + 1..cur.len() - 1].contains(']') => cur = &cur[..i],
            _ => break,
        }
    }
    cur
}

fn strip_one_suffix(s: &str) -> Option<&str> {
    if let Some(head) = s.strip_suffix(".cold") {
        return Some(head);
    }
    let (head, last) = s.rsplit_once('.')?;
    let (head2, kind) = head.rsplit_once('.')?;
    match kind {
        "part" | "isra" | "constprop" | "lto_priv" | "cold" if is_digits(last) => Some(head2),
        "llvm" if is_hex(last) => Some(head2),
        _ => None,
    }
}

fn is_native_base(base: &str) -> bool {
    !base.is_empty() && (base.contains("::") || !base.contains('.'))
}

fn strip_suffix_chain(s: &str) -> &str {
    let mut cur = s;
    // Real chains are short (`.constprop.0.isra.0.cold`); the cap keeps hostile names linear.
    for _ in 0..16 {
        match strip_one_suffix(cur) {
            Some(next) if !next.is_empty() => cur = next,
            _ => break,
        }
    }
    if cur.len() != s.len() && is_native_base(cur) {
        cur
    } else {
        s
    }
}

fn strip_rust_hash(s: &str) -> &str {
    if s.len() >= 19 {
        let cut = s.len() - 19;
        if s.is_char_boundary(cut) {
            let tail = &s[cut..];
            if let Some(h) = tail.strip_prefix("::h") {
                if h.len() == 16 && is_hex(h) && cut > 0 {
                    return &s[..cut];
                }
            }
        }
    }
    s
}

/// `mycrate[5c1c8e1b7a0f4d77]::foo` -> `mycrate::foo`. One pass; each `[` looks ahead at most
/// 17 bytes, so the cost is linear in the length of the name.
fn strip_crate_disambiguators(s: &str) -> String {
    if !s.contains('[') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'[' && i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') {
            let mut j = i + 1;
            while j < b.len() && j - i <= 17 && b[j].is_ascii_hexdigit() {
                j += 1;
            }
            if j > i + 1
                && j - i <= 17
                && j < b.len()
                && b[j] == b']'
                && s[j + 1..].starts_with("::")
            {
                out.push_str(&s[last..i]);
                last = j + 1;
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&s[last..]);
    out
}

/// `parse (app/io.py:123)` -> `parse (app/io.py)`.
fn strip_line(s: &str) -> String {
    if let Some(body) = s.strip_suffix(')') {
        if let Some(open) = body.rfind(" (") {
            let inner = &body[open + 2..];
            if let Some((file, line)) = inner.rsplit_once(':') {
                if is_digits(line) && !file.is_empty() {
                    return format!("{} ({})", &body[..open], file);
                }
            }
        }
    }
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpp_param_detection() {
        assert!(has_cpp_params("_ZN5space3fooEi"));
        assert!(!has_cpp_params("_ZN5space3fooE"));
        assert!(!has_cpp_params("_ZN5space3fooE.llvm.1"));
        assert!(!has_cpp_params("_ZN99999999999999999999E"));
    }

    #[test]
    fn disambiguators() {
        assert_eq!(strip_crate_disambiguators("a[ff]::b"), "a::b");
        assert_eq!(strip_crate_disambiguators("[unknown]"), "[unknown]");
        assert_eq!(strip_crate_disambiguators("<[u8]>::len"), "<[u8]>::len");
    }
}
