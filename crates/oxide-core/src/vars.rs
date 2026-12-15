//! `{{variable}}` substitution.
//!
//! Rules (deliberately simple and predictable):
//! - A reference is `{{name}}`; whitespace inside the braces is ignored.
//! - Names consist of ASCII letters, digits, `_`, `-` and `.`.
//! - Substitution is a single pass: values are inserted literally and are never
//!   expanded again, so a value containing `{{x}}` cannot trigger further lookups.
//! - Any reference without a value is an error listing *all* missing names.
//! - Text that only looks similar (`{{ }}`, `{{a b}}`, unmatched `{{`) is kept verbatim.

use std::collections::{BTreeMap, BTreeSet};

/// A variable value and whether it is sensitive (password, token, ...).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Variable {
    pub value: String,
    pub secret: bool,
}

/// The set of variables visible to a request (e.g. the active environment).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Variables {
    vars: BTreeMap<String, Variable>,
}

impl Variables {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.vars.insert(
            name.into(),
            Variable {
                value: value.into(),
                secret: false,
            },
        );
        self
    }

    pub fn set_secret(&mut self, name: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.vars.insert(
            name.into(),
            Variable {
                value: value.into(),
                secret: true,
            },
        );
        self
    }

    pub fn get(&self, name: &str) -> Option<&Variable> {
        self.vars.get(name)
    }

    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    /// All variables, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Variable)> {
        self.vars.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// The outcome of substituting one string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Substituted {
    pub text: String,
    /// True if at least one secret value was inserted; the text must then be
    /// treated as sensitive (redacted in history and logs).
    pub contains_secret: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unresolved variable{}: {}", if .0.len() == 1 { "" } else { "s" }, .0.iter().map(|n| format!("{{{{{n}}}}}")).collect::<Vec<_>>().join(", "))]
pub struct UnresolvedVariables(pub BTreeSet<String>);

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// Iterates over `(start, end, name)` of every well-formed reference in `text`.
pub fn references(text: &str) -> impl Iterator<Item = (usize, usize, &str)> {
    let mut pos = 0;
    std::iter::from_fn(move || {
        while let Some(rel) = text[pos..].find("{{") {
            let start = pos + rel;
            let inner_start = start + 2;
            let Some(close_rel) = text[inner_start..].find("}}") else {
                pos = text.len();
                return None;
            };
            let inner_end = inner_start + close_rel;
            let name = text[inner_start..inner_end].trim();
            if !name.is_empty() && name.bytes().all(is_name_byte) {
                pos = inner_end + 2;
                return Some((start, inner_end + 2, name));
            }
            // Not a reference: continue scanning after this "{{".
            pos = start + 1;
        }
        None
    })
}

impl Variables {
    /// Substitutes every reference in `text`, failing if any is undefined.
    pub fn substitute(&self, text: &str) -> Result<Substituted, UnresolvedVariables> {
        let mut out = String::with_capacity(text.len());
        let mut missing = BTreeSet::new();
        let mut contains_secret = false;
        let mut last = 0;
        for (start, end, name) in references(text) {
            out.push_str(&text[last..start]);
            match self.vars.get(name) {
                Some(v) => {
                    out.push_str(&v.value);
                    contains_secret |= v.secret;
                }
                None => {
                    missing.insert(name.to_string());
                }
            }
            last = end;
        }
        out.push_str(&text[last..]);
        if missing.is_empty() {
            Ok(Substituted {
                text: out,
                contains_secret,
            })
        } else {
            Err(UnresolvedVariables(missing))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Variables {
        let mut v = Variables::new();
        v.set("base_url", "https://api.example.com")
            .set("id", "42")
            .set("loop", "{{id}}")
            .set_secret("token", "s3cr3t");
        v
    }

    #[test]
    fn substitutes_and_tracks_secrets() {
        let v = vars();
        let s = v.substitute("{{base_url}}/api/orders/{{ id }}").unwrap();
        assert_eq!(s.text, "https://api.example.com/api/orders/42");
        assert!(!s.contains_secret);
        let s = v.substitute("Bearer {{token}}").unwrap();
        assert_eq!(s.text, "Bearer s3cr3t");
        assert!(s.contains_secret);
    }

    #[test]
    fn single_pass_no_recursion() {
        assert_eq!(vars().substitute("{{loop}}").unwrap().text, "{{id}}");
    }

    #[test]
    fn reports_all_missing() {
        let err = vars()
            .substitute("{{a}}/{{base_url}}/{{b}}/{{a}}")
            .unwrap_err();
        assert_eq!(err.0.into_iter().collect::<Vec<_>>(), vec!["a", "b"]);
        let msg = vars().substitute("{{x}}").unwrap_err().to_string();
        assert_eq!(msg, "unresolved variable: {{x}}");
    }

    #[test]
    fn leaves_non_references_alone() {
        let v = vars();
        for s in [
            "{{}}",
            "{{ }}",
            "{{a b}}",
            "{{id",
            "a}}b",
            "{\"json\": {{\"x\":1}}}",
        ] {
            assert_eq!(v.substitute(s).unwrap().text, s, "{s}");
        }
        assert_eq!(v.substitute("{{{id}}}").unwrap().text, "{42}");
    }
}
