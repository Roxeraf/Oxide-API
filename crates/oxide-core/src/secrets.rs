//! Finding literal secrets in a request so they can be kept out of files and history.
//!
//! A value counts as a literal secret when it sits in a secret position (auth
//! password/token/API key value, a header or query parameter with a sensitive
//! name) and still
//! contains text after its `{{variable}}` references and a leading scheme word
//! (`Bearer`, `Basic`, ...) are removed. `{{token}}` and `Bearer {{token}}` are
//! safe to persist: the secret lives in the environment, not in the request.

use crate::model::{Auth, RequestSpec};
use crate::resolve::is_sensitive_header_name;
use crate::vars::references;

/// True if persisting `value` as-is would persist secret material.
pub fn is_literal_secret(value: &str) -> bool {
    let value = value.trim();
    // "Bearer {{token}}": a scheme word, whitespace, then only references.
    if let Some((word, rest)) = value.split_once(char::is_whitespace)
        && !word.is_empty()
        && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && references(rest).next().is_some()
    {
        return has_literal_text(rest);
    }
    has_literal_text(value)
}

/// True if `text` has anything besides `{{variable}}` references and whitespace.
fn has_literal_text(text: &str) -> bool {
    let mut last = 0;
    for (start, end, _) in references(text) {
        if !text[last..start].trim().is_empty() {
            return true;
        }
        last = end;
    }
    !text[last..].trim().is_empty()
}

/// Removes literal secrets from `spec`, leaving empty values, and returns them
/// keyed by a stable slot name (`auth.password`, `auth.token`, `auth.value`,
/// `header.<lowercase name>`, `query.<lowercase name>`, with `#n` for repeated names).
///
/// Secrets typed literally into the URL text are not detected.
pub fn take_secrets(spec: &mut RequestSpec) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut take = |key: String, value: &mut String| {
        if is_literal_secret(value) {
            out.push((key, std::mem::take(value)));
        }
    };
    match &mut spec.auth {
        Auth::None => {}
        Auth::Basic { password, .. } => take("auth.password".into(), password),
        Auth::Bearer { token } => take("auth.token".into(), token),
        Auth::ApiKey { value, .. } => take("auth.value".into(), value),
    }
    for (prefix, list, sensitive) in [
        (
            "header",
            &mut spec.headers,
            is_sensitive_header_name as fn(&str) -> bool,
        ),
        ("query", &mut spec.query, is_sensitive_query_name),
    ] {
        let mut seen: Vec<String> = Vec::new();
        for kv in list.iter_mut() {
            if !sensitive(&kv.name) {
                continue;
            }
            let lower = kv.name.to_ascii_lowercase();
            let n = seen.iter().filter(|s| **s == lower).count();
            seen.push(lower.clone());
            let key = if n == 0 {
                format!("{prefix}.{lower}")
            } else {
                format!("{prefix}.{lower}#{n}")
            };
            take(key, &mut kv.value);
        }
    }
    out
}

/// Query parameter names whose values are treated as credentials.
pub fn is_sensitive_query_name(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "api_key",
        "apikey",
        "api-key",
        "access_token",
        "token",
        "auth",
        "password",
        "secret",
        "client_secret",
        "key",
        "signature",
        "sig",
    ];
    NAMES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// The slot names [`take_secrets`] would use for `spec`, whether or not they currently hold a value.
pub fn secret_slots(spec: &RequestSpec) -> Vec<String> {
    let mut copy = spec.clone();
    // Fill every slot with a literal so take_secrets reports all of them.
    match &mut copy.auth {
        Auth::None => {}
        Auth::Basic { password, .. } => *password = "x".into(),
        Auth::Bearer { token } => *token = "x".into(),
        Auth::ApiKey { value, .. } => *value = "x".into(),
    }
    for kv in copy.headers.iter_mut().chain(copy.query.iter_mut()) {
        kv.value = "x".into();
    }
    take_secrets(&mut copy)
        .into_iter()
        .map(|(k, _)| k)
        .collect()
}

/// Puts a value taken by [`take_secrets`] back into its slot. Unknown slots are ignored.
pub fn put_secret(spec: &mut RequestSpec, key: &str, secret: String) -> bool {
    match (key, &mut spec.auth) {
        ("auth.password", Auth::Basic { password, .. }) => {
            *password = secret;
            return true;
        }
        ("auth.token", Auth::Bearer { token }) => {
            *token = secret;
            return true;
        }
        ("auth.value", Auth::ApiKey { value, .. }) => {
            *value = secret;
            return true;
        }
        _ => {}
    }
    let (list, rest) = if let Some(rest) = key.strip_prefix("header.") {
        (&mut spec.headers, rest)
    } else if let Some(rest) = key.strip_prefix("query.") {
        (&mut spec.query, rest)
    } else {
        return false;
    };
    let (name, nth) = match rest.split_once('#') {
        Some((n, i)) => (n, i.parse::<usize>().unwrap_or(usize::MAX)),
        None => (rest, 0),
    };
    if let Some(h) = list
        .iter_mut()
        .filter(|h| h.name.eq_ignore_ascii_case(name))
        .nth(nth)
    {
        h.value = secret;
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{KeyValue, Method};

    #[test]
    fn literal_detection() {
        assert!(!is_literal_secret(""));
        assert!(!is_literal_secret("{{token}}"));
        assert!(!is_literal_secret(" {{ token }} "));
        assert!(!is_literal_secret("Bearer {{token}}"));
        assert!(is_literal_secret("abc"));
        assert!(is_literal_secret("Bearer abc"));
        assert!(is_literal_secret("abc{{x}}"));
        assert!(is_literal_secret("Bearer abc {{x}}"));
        assert!(is_literal_secret("{{unterminated"));
    }

    #[test]
    fn take_and_put_round_trip() {
        let mut spec = RequestSpec::new(Method::Get, "https://x.test");
        spec.auth = Auth::Bearer {
            token: "s3cret".into(),
        };
        spec.headers = vec![
            KeyValue::new("Accept", "application/json"),
            KeyValue::new("X-Api-Key", "k1"),
            KeyValue::new("x-api-key", "{{key}}"),
            KeyValue::new("Cookie", "a=b"),
        ];
        spec.query = vec![KeyValue::new("page", "1"), KeyValue::new("api_key", "q1")];
        let original = spec.clone();
        let taken = take_secrets(&mut spec);
        assert_eq!(
            taken,
            vec![
                ("auth.token".to_string(), "s3cret".to_string()),
                ("header.x-api-key".to_string(), "k1".to_string()),
                ("header.cookie".to_string(), "a=b".to_string()),
                ("query.api_key".to_string(), "q1".to_string()),
            ]
        );
        assert_eq!(
            spec.auth,
            Auth::Bearer {
                token: String::new()
            }
        );
        assert_eq!(spec.headers[0].value, "application/json");
        assert_eq!(spec.headers[2].value, "{{key}}");
        assert_eq!(
            secret_slots(&spec),
            vec![
                "auth.token",
                "header.x-api-key",
                "header.x-api-key#1",
                "header.cookie",
                "query.api_key"
            ]
        );
        for (k, v) in taken {
            assert!(put_secret(&mut spec, &k, v));
        }
        assert_eq!(spec, original);
        assert!(!put_secret(&mut spec, "auth.password", "x".into()));
    }
}
