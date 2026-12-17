//! Finding literal secrets in a request so they can be kept out of files and history.
//!
//! A value counts as a literal secret when it sits in a secret position (auth
//! password/token/API key value, a header or query parameter with a sensitive
//! name) and still
//! contains text after its `{{variable}}` references and a leading scheme word
//! (`Bearer`, `Basic`, ...) are removed. `{{token}}` and `Bearer {{token}}` are
//! safe to persist: the secret lives in the environment, not in the request.

use crate::model::{Auth, Body, RequestSpec};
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

/// The secret fields of an auth with their slot names (`auth.password`, ...).
fn auth_secret_fields(auth: &mut Auth) -> Vec<(&'static str, &mut String)> {
    match auth {
        Auth::None | Auth::Inherit => Vec::new(),
        Auth::Basic { password, .. } => vec![("auth.password", password)],
        Auth::Bearer { token } => vec![("auth.token", token)],
        Auth::ApiKey { value, .. } => vec![("auth.value", value)],
        Auth::OAuth2(o) => vec![
            ("auth.client_secret", &mut o.client_secret),
            ("auth.password", &mut o.password),
        ],
    }
}

/// Removes literal secrets from an auth (of a request, folder or collection),
/// leaving empty values, and returns them keyed by slot name.
pub fn take_auth_secrets(auth: &mut Auth) -> Vec<(String, String)> {
    auth_secret_fields(auth)
        .into_iter()
        .filter(|(_, v)| is_literal_secret(v))
        .map(|(k, v)| (k.to_string(), std::mem::take(v)))
        .collect()
}

/// Puts a value taken by [`take_auth_secrets`] back. False for an unknown slot.
pub fn put_auth_secret(auth: &mut Auth, key: &str, secret: String) -> bool {
    match auth_secret_fields(auth)
        .into_iter()
        .find(|(k, _)| *k == key)
    {
        Some((_, v)) => {
            *v = secret;
            true
        }
        None => false,
    }
}

/// Removes literal secrets from `spec`, leaving empty values, and returns them
/// keyed by a stable slot name (`auth.password`, `auth.token`, `auth.value`,
/// `auth.client_secret`, `header.<lowercase name>`, `query.<lowercase name>`,
/// `body.<lowercase name>` for form fields, with `#n` for repeated names).
///
/// Secrets typed literally into the URL text or a raw body are not detected.
pub fn take_secrets(spec: &mut RequestSpec) -> Vec<(String, String)> {
    let mut out = take_auth_secrets(&mut spec.auth);
    let mut take = |key: String, value: &mut String| {
        if is_literal_secret(value) {
            out.push((key, std::mem::take(value)));
        }
    };
    for (prefix, values, sensitive) in named_values(spec) {
        let mut seen: Vec<String> = Vec::new();
        for (name, value) in values {
            if !sensitive(&name) {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            let n = seen.iter().filter(|s| **s == lower).count();
            seen.push(lower.clone());
            let key = if n == 0 {
                format!("{prefix}.{lower}")
            } else {
                format!("{prefix}.{lower}#{n}")
            };
            take(key, value);
        }
    }
    out
}

type NamedValues<'a> = (
    &'static str,
    Vec<(String, &'a mut String)>,
    fn(&str) -> bool,
);

/// Headers, query parameters and text form fields as (slot prefix, name/value list, sensitivity test).
fn kv_values(list: &mut [crate::model::KeyValue]) -> Vec<(String, &mut String)> {
    list.iter_mut()
        .map(|kv| (kv.name.clone(), &mut kv.value))
        .collect()
}

fn named_values(spec: &mut RequestSpec) -> Vec<NamedValues<'_>> {
    let kv = kv_values;
    let body: Vec<(String, &mut String)> = match &mut spec.body {
        Body::FormUrlEncoded(list) => kv(list),
        Body::Multipart(fields) => fields
            .iter_mut()
            .filter(|f| !f.file)
            .map(|f| (f.name.clone(), &mut f.value))
            .collect(),
        _ => Vec::new(),
    };
    vec![
        ("header", kv(&mut spec.headers), is_sensitive_header_name),
        ("query", kv(&mut spec.query), is_sensitive_query_name),
        ("body", body, is_sensitive_query_name),
    ]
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
        "passwd",
        "pwd",
        "refresh_token",
        "id_token",
        "private_key",
    ];
    NAMES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// Recognizes credential fields in imported variables and structured examples.
/// Generic data fields such as `key` are kept.
pub fn is_credential_field(name: &str) -> bool {
    let normalized: String = name
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|byte| byte.to_ascii_lowercase() as char)
        .collect();
    matches!(
        normalized.as_str(),
        "password"
            | "passwd"
            | "pwd"
            | "clientsecret"
            | "secret"
            | "token"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "bearertoken"
            | "apikey"
            | "xapikey"
            | "apitoken"
            | "privatekey"
            | "authorization"
            | "cookie"
            | "setcookie"
    )
}

/// Masks recognized fields in a JSON document, including nested objects and arrays.
/// Non-JSON text is preserved verbatim.
pub fn redact_example_json(text: &mut String) -> usize {
    fn redact(value: &mut serde_json::Value) -> usize {
        match value {
            serde_json::Value::Object(fields) => fields
                .iter_mut()
                .map(|(key, value)| {
                    if is_credential_field(key) {
                        if value.is_null() || matches!(value.as_str(), Some("" | "<redacted>")) {
                            return 0;
                        }
                        *value = "<redacted>".into();
                        1
                    } else {
                        redact(value)
                    }
                })
                .sum(),
            serde_json::Value::Array(items) => items.iter_mut().map(redact).sum(),
            _ => 0,
        }
    }

    if !text.trim_start().starts_with(['{', '[']) {
        return 0;
    }
    let Ok(mut value) = serde_json::from_str(text) else {
        return 0;
    };
    let count = redact(&mut value);
    if count > 0 {
        *text = value.to_string();
    }
    count
}

/// The slot names [`take_secrets`] would use for `spec`, whether or not they currently hold a value.
pub fn secret_slots(spec: &RequestSpec) -> Vec<String> {
    let mut copy = spec.clone();
    // Fill every slot with a literal so take_secrets reports all of them.
    for (_, v) in auth_secret_fields(&mut copy.auth) {
        *v = "x".into();
    }
    for (_, values, _) in named_values(&mut copy) {
        for (_, v) in values {
            *v = "x".into();
        }
    }
    take_secrets(&mut copy)
        .into_iter()
        .map(|(k, _)| k)
        .collect()
}

/// Puts a value taken by [`take_secrets`] back into its slot. Unknown slots are ignored.
pub fn put_secret(spec: &mut RequestSpec, key: &str, secret: String) -> bool {
    if key.starts_with("auth.") {
        return put_auth_secret(&mut spec.auth, key, secret);
    }
    let Some((prefix, rest)) = key.split_once('.') else {
        return false;
    };
    let (name, nth) = match rest.split_once('#') {
        Some((n, i)) => (n, i.parse::<usize>().unwrap_or(usize::MAX)),
        None => (rest, 0),
    };
    for (p, values, _) in named_values(spec) {
        if p != prefix {
            continue;
        }
        if let Some((_, v)) = values
            .into_iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name))
            .nth(nth)
        {
            *v = secret;
            return true;
        }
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

    #[test]
    fn form_fields_and_oauth2_secrets() {
        use crate::model::{FormField, OAuth2};
        let mut spec = RequestSpec::new(Method::Post, "https://x.test/login");
        spec.body = Body::FormUrlEncoded(vec![
            KeyValue::new("grant_type", "password"),
            KeyValue::new("username", "{{username}}"),
            KeyValue::new("password", "hunter2"),
        ]);
        spec.auth = Auth::OAuth2(OAuth2 {
            client_secret: "cs".into(),
            password: "{{password}}".into(),
            ..OAuth2::default()
        });
        let original = spec.clone();
        let taken = take_secrets(&mut spec);
        assert_eq!(
            taken,
            vec![
                ("auth.client_secret".to_string(), "cs".to_string()),
                ("body.password".to_string(), "hunter2".to_string()),
            ]
        );
        assert_eq!(
            secret_slots(&spec),
            vec!["auth.client_secret", "auth.password", "body.password"]
        );
        for (k, v) in taken {
            assert!(put_secret(&mut spec, &k, v));
        }
        assert_eq!(spec, original);

        let mut multi = RequestSpec::new(Method::Post, "https://x.test/upload");
        multi.body = Body::Multipart(vec![
            FormField::text("token", "t1"),
            FormField::file("key", "/tmp/k.pem"),
        ]);
        assert_eq!(
            take_secrets(&mut multi),
            vec![("body.token".to_string(), "t1".to_string())],
            "file paths are not secrets"
        );
    }
}
