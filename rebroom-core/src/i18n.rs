// SPDX-License-Identifier: GPL-3.0-or-later
//! i18n: English by default, Vietnamese when chosen or when the OS UI language is Vietnamese.
//!
//! Strings live in keyed locale files, one per language (`rebroom-core/locales/<lang>.toml`),
//! embedded into the binary at build time:
//! - `t!("scan.rebuild_cargo_build")` gives a `&'static str`;
//! - `tf!("ui.item_count", count = n)` gives a `String` with every `{count}` filled in.
//!
//! A key missing from the chosen language falls back to English, then to the key itself.
//! `cargo test` checks that every locale has the same keys and placeholders, and that every
//! key and placeholder used in the code exists. Log lines are not translated.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En = 0,
    Vi = 1,
}

const EN_SRC: &str = include_str!("../locales/en.toml");
const VI_SRC: &str = include_str!("../locales/vi.toml");

static EN: LazyLock<HashMap<String, String>> = LazyLock::new(|| parse_locale(EN_SRC).expect("locales/en.toml"));
static VI: LazyLock<HashMap<String, String>> = LazyLock::new(|| parse_locale(VI_SRC).expect("locales/vi.toml"));

static LANG: AtomicU8 = AtomicU8::new(Lang::En as u8);

pub fn set(lang: Lang) {
    LANG.store(lang as u8, Ordering::Relaxed);
}

pub fn current() -> Lang {
    if LANG.load(Ordering::Relaxed) == Lang::Vi as u8 {
        Lang::Vi
    } else {
        Lang::En
    }
}

/// Parses `en`, `vi`, `vi-VN`, `vi_VN.UTF-8`… (case-insensitive).
pub fn parse(s: &str) -> Option<Lang> {
    let s = s.trim().to_ascii_lowercase();
    let code = s.split(['-', '_', '.']).next().unwrap_or("");
    match code {
        "en" => Some(Lang::En),
        "vi" => Some(Lang::Vi),
        _ => None,
    }
}

/// Picks the language: `--lang <code>` argument, then `REBROOM_LANG`, then the OS UI language,
/// then English.
pub fn init(cli: Option<&str>) -> Lang {
    let lang = cli
        .and_then(parse)
        .or_else(|| std::env::var("REBROOM_LANG").ok().as_deref().and_then(parse))
        .or_else(os_lang)
        .unwrap_or(Lang::En);
    set(lang);
    lang
}

#[cfg(windows)]
fn os_lang() -> Option<Lang> {
    // Primary language id lives in the low 10 bits of the LANGID; 0x2A is Vietnamese.
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    Some(if id & 0x3ff == 0x2a { Lang::Vi } else { Lang::En })
}

#[cfg(not(windows))]
fn os_lang() -> Option<Lang> {
    ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|k| std::env::var(k).ok().as_deref().and_then(parse))
}

/// Text of `key` in the current language (English, then the key itself, when missing).
pub fn text(key: &str) -> &'static str {
    let primary: &'static HashMap<String, String> = if current() == Lang::Vi { &VI } else { &EN };
    match primary.get(key).or_else(|| EN.get(key)) {
        Some(s) => s.as_str(),
        None => {
            debug_assert!(false, "missing i18n key {key}");
            // unknown keys are a bug caught by the tests; never crash a release build over it
            Box::leak(key.to_string().into_boxed_str())
        }
    }
}

/// Text of `key` with every `{name}` replaced; `{{` and `}}` give literal braces.
pub fn format(key: &str, args: &[(&str, &dyn Display)]) -> String {
    let tpl = text(key);
    let mut out = String::with_capacity(tpl.len() + 16);
    let mut rest = tpl;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        match (tail.starts_with('{'), tail.find('}')) {
            (true, Some(end)) => {
                let name = &tail[1..end];
                match args.iter().find(|(n, _)| *n == name) {
                    Some((_, v)) => out.push_str(&v.to_string()),
                    None => {
                        debug_assert!(false, "i18n key {key}: no value for {{{name}}}");
                        out.push_str(&tail[..=end]);
                    }
                }
                rest = &tail[end + 1..];
            }
            _ => {
                out.push_str(&tail[..1]);
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Reads `key = "text"` lines; `#` starts a comment line. Escapes: `\"`, `\\`, `\n`, `\t`.
/// (A subset of TOML, so the files stay valid TOML for translators' tools.)
pub fn parse_locale(src: &str) -> Result<HashMap<String, String>, String> {
    let mut m = HashMap::new();
    for (n, line) in src.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let err = |what: &str| format!("line {}: {what}", n + 1);
        let (key, val) = line.split_once('=').ok_or_else(|| err("expected key = \"text\""))?;
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
            return Err(err("bad key"));
        }
        let val = val.trim();
        let inner = val.strip_prefix('"').and_then(|v| v.strip_suffix('"')).ok_or_else(|| err("text must be in double quotes"))?;
        let mut s = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                s.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => s.push('\n'),
                Some('t') => s.push('\t'),
                Some('"') => s.push('"'),
                Some('\\') => s.push('\\'),
                _ => return Err(err("unknown escape")),
            }
        }
        if m.insert(key.to_string(), s).is_some() {
            return Err(err("duplicate key"));
        }
    }
    Ok(m)
}

/// `&'static str` for a key in the current language.
#[macro_export]
macro_rules! t {
    ($key:literal) => {
        $crate::i18n::text($key)
    };
}

/// `String` for a key with named values: `tf!("ui.item_count", count = n)`.
#[macro_export]
macro_rules! tf {
    ($key:literal $(, $name:ident = $val:expr)* $(,)?) => {
        $crate::i18n::format($key, &[$((stringify!($name), &$val as &dyn ::std::fmt::Display)),*])
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    fn placeholders(s: &str) -> BTreeSet<String> {
        let s = s.replace("{{", "").replace("}}", "");
        s.split('{').skip(1).filter_map(|p| p.split_once('}').map(|(n, _)| n.to_string())).collect()
    }

    #[test]
    fn parses_common_locale_spellings() {
        assert_eq!(parse("vi"), Some(Lang::Vi));
        assert_eq!(parse("vi-VN"), Some(Lang::Vi));
        assert_eq!(parse("vi_VN.UTF-8"), Some(Lang::Vi));
        assert_eq!(parse("EN-us"), Some(Lang::En));
        assert_eq!(parse("fr"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn locale_parser_handles_escapes_and_rejects_junk() {
        let m = parse_locale("# c\n\na.b = \"x \\\"y\\\" \\\\ {n}\"\n").unwrap();
        assert_eq!(m["a.b"], "x \"y\" \\ {n}");
        assert!(parse_locale("a = x").is_err());
        assert!(parse_locale("a = \"1\"\na = \"2\"").is_err());
        assert!(parse_locale("a b = \"1\"").is_err());
    }

    #[test]
    fn format_fills_names_and_keeps_braces() {
        set(Lang::En);
        // uses a real key so the lookup path is exercised end to end
        assert_eq!(format("ui.item_count", &[("count", &3)]), "3 items");
        set(Lang::Vi);
        assert_eq!(format("ui.item_count", &[("count", &3)]), "3 mục");
        assert_eq!(text("model.delete"), "xoá hẳn");
        set(Lang::En);
        assert_eq!(text("model.delete"), "delete");
    }

    #[test]
    fn every_locale_has_the_same_keys_and_placeholders() {
        let en = parse_locale(EN_SRC).unwrap();
        let vi = parse_locale(VI_SRC).unwrap();
        let ek: BTreeSet<_> = en.keys().collect();
        let vk: BTreeSet<_> = vi.keys().collect();
        assert_eq!(ek.difference(&vk).collect::<Vec<_>>(), Vec::<&&String>::new(), "keys missing in vi.toml");
        assert_eq!(vk.difference(&ek).collect::<Vec<_>>(), Vec::<&&String>::new(), "keys missing in en.toml");
        for (k, v) in &en {
            assert_eq!(placeholders(v), placeholders(&vi[k]), "placeholders differ for {k}");
        }
    }

    /// Every `t!`/`tf!` call in the workspace names a key that exists, `tf!` passes exactly the
    /// placeholders of its text, and no key in the files is left unused.
    #[test]
    fn code_and_locale_files_agree() {
        let en = parse_locale(EN_SRC).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut files = Vec::new();
        for d in ["rebroom-core/src", "rebroom-core/src/platform", "rebroom-tui/src"] {
            for e in std::fs::read_dir(root.join(d)).unwrap().flatten() {
                let p = e.path();
                if p.extension().map(|x| x == "rs").unwrap_or(false) && p.file_name().unwrap() != "i18n.rs" {
                    files.push(p);
                }
            }
        }
        let mut used = BTreeSet::new();
        for f in files {
            let src = std::fs::read_to_string(&f).unwrap();
            for (mac, is_tf) in [("t!(\"", false), ("tf!(\"", true)] {
                for (i, _) in src.match_indices(mac) {
                    // `print!("` also ends in `t!("`: the macro name must start right here
                    if src[..i].chars().next_back().map(|c| c.is_alphanumeric() || c == '_').unwrap_or(false) {
                        continue;
                    }
                    let start = i + mac.len();
                    let key = &src[start..start + src[start..].find('"').unwrap()];
                    assert!(en.contains_key(key), "{}: unknown key {key}", f.display());
                    used.insert(key.to_string());
                    if is_tf {
                        let names = call_arg_names(&src[i + mac.len() - 2..]);
                        assert_eq!(names, placeholders(&en[key]), "{}: values passed to {key}", f.display());
                    }
                }
            }
        }
        let unused: Vec<_> = en.keys().filter(|k| !used.contains(*k)).collect();
        assert!(unused.is_empty(), "keys not used in code: {unused:?}");
    }

    /// Names of `name = value` arguments at the top level of a call starting at `(`.
    fn call_arg_names(s: &str) -> BTreeSet<String> {
        let (mut depth, mut in_str, mut esc) = (0i32, false, false);
        let mut args = vec![String::new()];
        for c in s.chars() {
            if in_str {
                if c == '"' && !esc {
                    in_str = false;
                }
                esc = !esc && c == '\\';
                args.last_mut().unwrap().push(c);
                continue;
            }
            match c {
                '"' => in_str = true,
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                ',' if depth == 1 => {
                    args.push(String::new());
                    continue;
                }
                _ => {}
            }
            if depth >= 1 {
                args.last_mut().unwrap().push(c);
            }
        }
        args.iter()
            .skip(1)
            .filter_map(|a| a.split_once('=').map(|(n, _)| n.trim().to_string()))
            .filter(|n| !n.is_empty())
            .collect()
    }
}
