//! Injectable environment snapshot.
//!
//! The JS providers read `process.env` directly everywhere; the Rust port
//! takes an [`Env`] value instead so precedence rules are testable without
//! mutating process env (which races across parallel tests). Production
//! code builds one via [`Env::from_process`].
//!
//! JS truthiness is preserved: an empty-string value behaves as unset for
//! `a || b` chains ([`Env::get`] returns `None`), while `Number("")` is 0
//! for numeric parsing ([`Env::js_number`]).

use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
pub struct Env {
    vars: HashMap<String, String>,
}

impl Env {
    pub fn from_process() -> Self {
        Env {
            vars: std::env::vars().collect(),
        }
    }

    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        Env {
            vars: pairs
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    /// Raw value, including empty string (JS `process.env.X`).
    pub fn raw(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str)
    }

    /// Value for `||` chains: `None` when unset OR empty (both falsy in JS).
    pub fn get(&self, name: &str) -> Option<&str> {
        self.raw(name).filter(|v| !v.is_empty())
    }

    /// JS `Number(process.env[name])`: unset → NaN, "" → 0, whitespace
    /// trimmed, non-numeric → NaN. (Hex/binary literals not handled;
    /// nobody sane puts `0x10` in MODEL_MAX_TOKENS.)
    pub fn js_number(&self, name: &str) -> f64 {
        match self.raw(name) {
            None => f64::NAN,
            Some(v) => {
                let t = v.trim();
                if t.is_empty() {
                    0.0
                } else {
                    t.parse::<f64>().unwrap_or(f64::NAN)
                }
            }
        }
    }

    /// First truthy value among `names`, in order — a JS `a || b || c` chain.
    pub fn first_of(&self, names: &[&str]) -> Option<&str> {
        names.iter().find_map(|n| self.get(n))
    }

    /// Salinan snapshot dengan override per-request (mis. swarm chat
    /// container / provider switch WebUI) tanpa mutasi env global —
    /// pengganti pola JS `process.env.X = ...` + restore.
    pub fn with_overrides<'a>(&self, pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Env {
        let mut vars = self.vars.clone();
        for (k, v) in pairs {
            vars.insert(k.to_string(), v.to_string());
        }
        Env { vars }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_truthiness_and_number() {
        let e = Env::from_pairs([("EMPTY", ""), ("SP", "  "), ("N", " 42 "), ("BAD", "abc")]);
        assert_eq!(e.get("EMPTY"), None);
        assert_eq!(e.get("SP"), Some("  ")); // whitespace is truthy in JS
        assert!(e.js_number("MISSING").is_nan());
        assert_eq!(e.js_number("EMPTY"), 0.0);
        assert_eq!(e.js_number("SP"), 0.0);
        assert_eq!(e.js_number("N"), 42.0);
        assert!(e.js_number("BAD").is_nan());
        assert_eq!(e.first_of(&["EMPTY", "N"]), Some(" 42 "));
    }
}
