//! Translations. The English text is the key; languages/xx.json holds the other languages.
//! `t("…")` is for plain text, `f("… {0}", …)` for text with values. `{0:N0}` separates thousands.

use std::collections::HashMap;
use std::sync::OnceLock;

struct Language {
    code: &'static str,
    texts: HashMap<String, String>,
}
static LANGUAGE: OnceLock<Language> = OnceLock::new();

/// English is in the sources.
const FILES: [(&str, &str); 5] = [
    ("de", include_str!("../languages/de.json")),
    ("es", include_str!("../languages/es.json")),
    ("fr", include_str!("../languages/fr.json")),
    ("it", include_str!("../languages/it.json")),
    ("pt-BR", include_str!("../languages/pt-BR.json")),
];

/// Follows the language of the desktop unless one is `forced`.
pub fn start(forced: Option<&str>) {
    let wanted: Vec<String> = match forced {
        Some(l) => vec![l.to_string()],
        None => gtk::glib::language_names().iter().map(|s| s.to_string()).collect(),
    };
    // Whoever speaks none of them gets English. "C" is at the end of every list and says nothing.
    let code = wanted.iter().filter(|w| *w != "C" && *w != "POSIX" && w.len() >= 2).find_map(|w| if w.starts_with("en") { Some("en") } else { FILES.iter().map(|f| f.0).find(|c| w.starts_with(&c[..2])) });
    let code = code.unwrap_or("en");
    let texts = FILES.iter().find(|x| x.0 == code).map(|x| serde_json::from_str(x.1).expect("language file")).unwrap_or_default();
    let _ = LANGUAGE.set(Language { code, texts });
}

pub fn code() -> &'static str {
    LANGUAGE.get().map_or("en", |l| l.code)
}

pub fn t(english: &str) -> String {
    LANGUAGE.get().and_then(|l| l.texts.get(english).cloned()).unwrap_or_else(|| english.to_string())
}

/// `1234567` becomes `1,234,567`, `1.234.567` or `1 234 567`.
pub fn number(n: usize) -> String {
    let digits = n.to_string();
    let gap = match code() {
        "en" => ",",
        "fr" => "\u{202F}",
        _ => ".",
    };
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push_str(gap);
        }
        out.push(c);
    }
    out
}

pub trait Value {
    fn show(&self, grouped: bool) -> String;
}
impl Value for usize {
    fn show(&self, grouped: bool) -> String {
        if grouped { number(*self) } else { self.to_string() }
    }
}
impl Value for String {
    fn show(&self, _: bool) -> String {
        self.clone()
    }
}
impl Value for &str {
    fn show(&self, _: bool) -> String {
        self.to_string()
    }
}

pub fn f(english: &str, values: &[&dyn Value]) -> String {
    fill(&t(english), values)
}

fn fill(text: &str, values: &[&dyn Value]) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let (what, next) = after.split_once('}').unwrap_or((after, ""));
        let (index, format) = what.split_once(':').unwrap_or((what, ""));
        if let Some(v) = index.parse::<usize>().ok().and_then(|i| values.get(i)) {
            out.push_str(&v.show(format == "N0"));
        }
        rest = next;
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    #[test]
    fn values_are_filled_in() {
        assert_eq!(fill("{0:N0} of {1}{2}", &[&1234567usize, &"a{0}", &String::from("!")]), "1,234,567 of a{0}!");
    }

    /// All texts in the sources: what stands between `t("` or `f("` and the closing quote.
    fn keys() -> BTreeSet<String> {
        fn read(dir: &Path, out: &mut BTreeSet<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                if e.path().is_dir() {
                    read(&e.path(), out);
                } else if e.path().extension().is_some_and(|x| x == "rs") && !e.path().ends_with("l10n.rs") {
                    let code = std::fs::read_to_string(e.path()).unwrap();
                    for (i, _) in code.match_indices("(\"") {
                        let before: Vec<char> = code[..i].chars().rev().take(2).collect();
                        let is_call = matches!(before.first(), Some('t' | 'f')) && !before.get(1).is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '.');
                        if is_call {
                            let mut end = i + 2;
                            while !(code.as_bytes()[end] == b'"' && code.as_bytes()[end - 1] != b'\\') {
                                end += 1;
                            }
                            out.insert(serde_json::from_str(&format!("\"{}\"", &code[i + 2..end])).unwrap());
                        }
                    }
                }
            }
        }
        let mut out = BTreeSet::new();
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        read(&here.join("src"), &mut out);
        out
    }

    fn values(s: &str) -> Vec<&str> {
        let mut v: Vec<_> = s.split('{').skip(1).filter_map(|x| x.split_once('}').map(|y| y.0)).collect();
        v.sort();
        v
    }

    /// A new text without translations fails here instead of showing up in English.
    #[test]
    fn every_text_is_translated() {
        let keys = keys();
        assert!(keys.len() > 100);
        for (code, file) in FILES {
            let texts: BTreeMap<String, String> = serde_json::from_str(file).unwrap();
            let missing: Vec<_> = keys.iter().filter(|k| !texts.contains_key(*k)).collect();
            let unused: Vec<_> = texts.keys().filter(|k| !keys.contains(*k)).collect();
            assert!(missing.is_empty() && unused.is_empty(), "{code} missing: {missing:#?}\nunused: {unused:#?}");
            for (k, v) in &texts {
                assert!(!v.trim().is_empty() && values(k) == values(v), "{code}: {k}");
                // Pieces that are put together need their commas and spaces.
                assert!(k.starts_with(',') == v.starts_with(',') && k.starts_with(' ') == v.starts_with(' '), "{code}: {k}");
            }
        }
    }
}
