//! Locale resolution and desktop-entry string unescaping.
//!
//! Pure parsing helpers shared by any crate that reads `.desktop` files
//! or localized key-value maps.

use std::collections::HashMap;

/// Resolves `key[locale]` variants from a desktop file's key-value map.
pub struct LocaleResolver;

impl LocaleResolver {
    /// `$LC_MESSAGES` (else `$LANG`) reduced to `language_TERRITORY`,
    /// codeset and modifier dropped.
    pub fn system_locale() -> String {
        let raw = std::env::var("LC_MESSAGES")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("LANG").ok().filter(|s| !s.is_empty()))
            .unwrap_or_default();
        let no_codeset = raw.split('.').next().unwrap_or("");
        match no_codeset.split_once('@') {
            Some((head, _)) => head.to_string(),
            None => no_codeset.to_string(),
        }
    }

    /// `key[<locale>]` exact, then `key[<language>]`, then bare `key`.
    pub fn pick<'a>(
        map: &'a HashMap<String, String>,
        key: &str,
        locale: &str,
    ) -> Option<&'a String> {
        if !locale.is_empty() {
            if let Some(v) = map.get(&format!("{key}[{locale}]")) {
                return Some(v);
            }
            let lang = locale.split(['_', '@']).next().unwrap_or(locale);
            if lang != locale {
                if let Some(v) = map.get(&format!("{key}[{lang}]")) {
                    return Some(v);
                }
            }
        }
        map.get(key)
    }
}

/// Desktop-entry string escapes: `\s \n \t \r \\`.
pub struct Unescaper;

impl Unescaper {
    pub fn unescape(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('s') => out.push(' '),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        }
        out
    }

    /// `;`-separated list with empty trailing slots dropped.
    pub fn split_list(v: &str) -> Vec<String> {
        v.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    }
}
