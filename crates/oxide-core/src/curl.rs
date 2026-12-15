//! cURL command import and export.
//!
//! Import understands the flags people actually paste from browsers, docs and
//! Postman. Anything else is reported in [`CurlImport::warnings`], never
//! silently dropped.

use std::time::Duration;

use crate::model::{ApiKeyLocation, Auth, Body, FormField, KeyValue, Method, RequestSpec};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurlImport {
    pub spec: RequestSpec,
    /// Flags or values that were ignored or only partially understood.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CurlError {
    #[error("not a curl command (it must start with `curl`)")]
    NotCurl,
    #[error("unterminated quote in command")]
    UnterminatedQuote,
    #[error("option {0} needs a value")]
    MissingValue(String),
    #[error("no URL found in command")]
    NoUrl,
    #[error("{0}")]
    Invalid(String),
}

/// Splits a shell command line into words (POSIX-ish: '', "", \, $'' and
/// line continuations). Also accepts Windows `^` line continuations.
pub fn shell_words(input: &str) -> Result<Vec<String>, CurlError> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut has_word = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('\n') => {}
                Some('\r') => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                }
                Some(n) => {
                    cur.push(n);
                    has_word = true;
                }
                None => {}
            },
            '^' if matches!(chars.peek(), Some('\n') | Some('\r')) => {
                while matches!(chars.peek(), Some('\n') | Some('\r')) {
                    chars.next();
                }
            }
            '\'' => {
                has_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(ch) => cur.push(ch),
                        None => return Err(CurlError::UnterminatedQuote),
                    }
                }
            }
            '$' if chars.peek() == Some(&'\'') => {
                chars.next();
                has_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some('\\') => match chars.next() {
                            Some('n') => cur.push('\n'),
                            Some('t') => cur.push('\t'),
                            Some('r') => cur.push('\r'),
                            Some(o) => cur.push(o),
                            None => return Err(CurlError::UnterminatedQuote),
                        },
                        Some(ch) => cur.push(ch),
                        None => return Err(CurlError::UnterminatedQuote),
                    }
                }
            }
            '"' => {
                has_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(n @ ('"' | '\\' | '$' | '`')) => cur.push(n),
                            Some('\n') => {}
                            Some(o) => {
                                cur.push('\\');
                                cur.push(o);
                            }
                            None => return Err(CurlError::UnterminatedQuote),
                        },
                        Some(ch) => cur.push(ch),
                        None => return Err(CurlError::UnterminatedQuote),
                    }
                }
            }
            c if c.is_whitespace() => {
                if has_word {
                    words.push(std::mem::take(&mut cur));
                    has_word = false;
                }
            }
            c => {
                cur.push(c);
                has_word = true;
            }
        }
    }
    if has_word {
        words.push(cur);
    }
    Ok(words)
}

enum DataKind {
    Raw,
    UrlEncode,
}

/// Parses a `curl …` command into a request.
pub fn import(command: &str) -> Result<CurlImport, CurlError> {
    let words = shell_words(command.trim())?;
    let mut it = words.into_iter().peekable();
    match it.next() {
        Some(w) if w == "curl" || w.ends_with("/curl") || w.eq_ignore_ascii_case("curl.exe") => {}
        _ => return Err(CurlError::NotCurl),
    }

    let mut warnings = Vec::new();
    let mut method: Option<String> = None;
    let mut url: Option<String> = None;
    let mut headers: Vec<KeyValue> = Vec::new();
    let mut data: Vec<(DataKind, String)> = Vec::new();
    let mut json_flag = false;
    let mut form: Vec<FormField> = Vec::new();
    let mut user: Option<String> = None;
    let mut get = false;
    let mut head = false;
    let mut follow = false;
    let mut insecure = false;
    let mut timeout: Option<Duration> = None;

    while let Some(word) = it.next() {
        // Support --opt=value and -Xvalue forms.
        let (flag, inline): (String, Option<String>) = if let Some(rest) = word.strip_prefix("--") {
            match rest.split_once('=') {
                Some((f, v)) => (format!("--{f}"), Some(v.to_string())),
                None => (word.clone(), None),
            }
        } else if word.starts_with('-') && word.len() > 2 && !word.starts_with("--") {
            let f = word[..2].to_string();
            if matches!(
                f.as_str(),
                "-X" | "-H" | "-d" | "-u" | "-F" | "-m" | "-A" | "-b" | "-e"
            ) {
                (f, Some(word[2..].to_string()))
            } else {
                // Combined short flags like -sSL.
                let mut unknown = Vec::new();
                for ch in word[1..].chars() {
                    match ch {
                        'L' => follow = true,
                        'k' => insecure = true,
                        'G' => get = true,
                        'I' => head = true,
                        's' | 'S' | 'v' | 'i' => {}
                        o => unknown.push(o),
                    }
                }
                if !unknown.is_empty() {
                    warnings.push(format!(
                        "ignored flags: {}",
                        unknown
                            .iter()
                            .map(|c| format!("-{c}"))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ));
                }
                continue;
            }
        } else {
            (word.clone(), None)
        };

        let mut value = |name: &str| -> Result<String, CurlError> {
            match inline.clone() {
                Some(v) => Ok(v),
                None => it
                    .next()
                    .ok_or_else(|| CurlError::MissingValue(name.to_string())),
            }
        };

        match flag.as_str() {
            "-X" | "--request" => method = Some(value(&flag)?),
            "-H" | "--header" => {
                let h = value(&flag)?;
                match h.split_once(':') {
                    Some((n, v)) => headers.push(KeyValue::new(n.trim(), v.trim())),
                    None => warnings.push(format!("header without value ignored: {h}")),
                }
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-ascii" => {
                let v = value(&flag)?;
                if v.starts_with('@') && flag != "--data-raw" {
                    warnings.push(format!(
                        "data from file {v} is not imported; the body is empty"
                    ));
                } else {
                    data.push((DataKind::Raw, v));
                }
            }
            "--data-urlencode" => data.push((DataKind::UrlEncode, value(&flag)?)),
            "--json" => {
                json_flag = true;
                data.push((DataKind::Raw, value(&flag)?));
            }
            "-F" | "--form" | "--form-string" => {
                let v = value(&flag)?;
                match v.split_once('=') {
                    Some((n, val)) if flag != "--form-string" && val.starts_with('@') => {
                        // `@path;type=...;filename=...`: keep the path.
                        let path = val[1..].split(';').next().unwrap_or("");
                        if val.contains(';') {
                            warnings.push(format!(
                                "file field {n}: type/filename options are not imported"
                            ));
                        }
                        form.push(FormField::file(n, path));
                    }
                    Some((n, val)) if flag != "--form-string" && val.starts_with('<') => warnings
                        .push(format!(
                            "form field {n} reads its value from a file (<); not imported"
                        )),
                    Some((n, val)) => form.push(FormField::text(n, val)),
                    None => warnings.push(format!("form field ignored: {v}")),
                }
            }
            "-u" | "--user" => user = Some(value(&flag)?),
            "-A" | "--user-agent" => headers.push(KeyValue::new("User-Agent", value(&flag)?)),
            "-b" | "--cookie" => {
                let v = value(&flag)?;
                if v.contains('=') {
                    headers.push(KeyValue::new("Cookie", v));
                } else {
                    warnings.push(format!("cookie file {v} is not imported"));
                }
            }
            "-e" | "--referer" => headers.push(KeyValue::new("Referer", value(&flag)?)),
            "-m" | "--max-time" => {
                let v = value(&flag)?;
                match v.parse::<f64>() {
                    Ok(s) if s > 0.0 => timeout = Some(Duration::from_secs_f64(s)),
                    _ => warnings.push(format!("invalid --max-time {v}")),
                }
            }
            "--url" => url = Some(value(&flag)?),
            "-G" | "--get" => get = true,
            "-I" | "--head" => head = true,
            "-L" | "--location" => follow = true,
            "-k" | "--insecure" => insecure = true,
            "--compressed" | "-s" | "--silent" | "-S" | "--show-error" | "-v" | "--verbose"
            | "-i" | "--include" | "--http1.1" | "--http2" | "-f" | "--fail" => {}
            "-o" | "--output" | "--connect-timeout" | "--retry" | "-x" | "--proxy" | "--cacert"
            | "--cert" | "--key" | "-w" | "--write-out" | "--resolve" => {
                let v = value(&flag)?;
                warnings.push(format!("{flag} {v} is not supported and was ignored"));
            }
            f if f.starts_with('-') => warnings.push(format!("unknown option {f} ignored")),
            _ => {
                if url.is_none() {
                    url = Some(word);
                } else {
                    warnings.push(format!("extra argument ignored: {word}"));
                }
            }
        }
    }

    let mut url = url.ok_or(CurlError::NoUrl)?;
    let mut spec_headers = headers;

    // Body.
    let mut body = Body::None;
    if !data.is_empty() {
        let joined = data
            .iter()
            .map(|(kind, v)| match kind {
                DataKind::Raw => v.clone(),
                DataKind::UrlEncode => match v.split_once('=') {
                    Some((n, val)) => format!("{n}={}", url_encode(val)),
                    None => url_encode(v),
                },
            })
            .collect::<Vec<_>>()
            .join("&");
        if get {
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str(&joined);
        } else {
            let content_type =
                header_value(&spec_headers, "content-type").map(str::to_ascii_lowercase);
            let is_json = json_flag
                || content_type.as_deref().is_some_and(|c| c.contains("json"))
                || (content_type.is_none() && looks_like_json(&joined));
            let is_xml = content_type.as_deref().is_some_and(|c| c.contains("xml"));
            body = if is_json {
                Body::Json(joined)
            } else if is_xml {
                Body::Xml(joined)
            } else if content_type.is_none()
                || content_type
                    .as_deref()
                    .is_some_and(|c| c.contains("x-www-form-urlencoded"))
            {
                match parse_urlencoded(&joined) {
                    Some(kvs) => Body::FormUrlEncoded(kvs),
                    None => Body::Text(joined),
                }
            } else {
                Body::Text(joined)
            };
            // The body type sets the content type; drop an identical explicit header.
            if let (Some(ct), Some(default)) =
                (content_type.as_deref(), body.default_content_type())
                && default.starts_with(ct.split(';').next().unwrap_or(ct).trim())
            {
                spec_headers.retain(|h| !h.name.eq_ignore_ascii_case("content-type"));
            }
            if json_flag
                && !spec_headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case("accept"))
            {
                spec_headers.push(KeyValue::new("Accept", "application/json"));
            }
        }
    } else if !form.is_empty() {
        body = Body::Multipart(form);
    }

    let method = match (method, head) {
        (Some(m), _) => Method::parse(&m).map_err(|e| CurlError::Invalid(e.to_string()))?,
        (None, true) => Method::Head,
        (None, false) if matches!(body, Body::None) => Method::Get,
        (None, false) => Method::Post,
    };

    // Basic auth from -u, or an Authorization: Bearer header → structured auth.
    let mut auth = Auth::None;
    if let Some(u) = user {
        let (username, password) = match u.split_once(':') {
            Some((a, b)) => (a.to_string(), b.to_string()),
            None => {
                warnings.push("-u without password: curl would prompt; password left empty".into());
                (u, String::new())
            }
        };
        auth = Auth::Basic { username, password };
    } else if let Some(pos) = spec_headers
        .iter()
        .position(|h| h.name.eq_ignore_ascii_case("authorization"))
    {
        let v = spec_headers[pos].value.clone();
        if let Some(token) = v
            .strip_prefix("Bearer ")
            .or_else(|| v.strip_prefix("bearer "))
        {
            auth = Auth::Bearer {
                token: token.trim().to_string(),
            };
            spec_headers.remove(pos);
        }
    }

    let mut spec = RequestSpec::new(method, url);
    spec.headers = spec_headers;
    spec.body = body;
    spec.auth = auth;
    spec.settings.follow_redirects = follow;
    spec.settings.verify_tls = !insecure;
    if insecure {
        warnings.push("-k/--insecure: TLS verification is turned OFF for this request".into());
    }
    if let Some(t) = timeout {
        spec.settings.timeout = t;
    }
    Ok(CurlImport { spec, warnings })
}

fn header_value<'a>(headers: &'a [KeyValue], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn looks_like_json(s: &str) -> bool {
    let t = s.trim_start();
    (t.starts_with('{') || t.starts_with('['))
        && serde_json::from_str::<serde::de::IgnoredAny>(s).is_ok()
}

fn url_encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn parse_urlencoded(s: &str) -> Option<Vec<KeyValue>> {
    if s.is_empty() || !s.contains('=') || s.contains('\n') {
        return None;
    }
    Some(
        url::form_urlencoded::parse(s.as_bytes())
            .map(|(k, v)| KeyValue::new(k.into_owned(), v.into_owned()))
            .collect(),
    )
}

/// Quotes a word for POSIX shells.
fn sh_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@,+%".contains(&b))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Renders a request as a curl command (POSIX shell quoting). Variables are
/// kept as `{{name}}` so no environment secret ends up in the clipboard.
pub fn export(spec: &RequestSpec) -> String {
    let mut parts: Vec<String> = vec!["curl".into()];
    let body_present = !matches!(spec.body, Body::None);
    let default_method = if body_present {
        Method::Post
    } else {
        Method::Get
    };
    if spec.method == Method::Head {
        parts.push("--head".into());
    } else if spec.method != default_method {
        parts.push(format!("-X {}", sh_quote(spec.method.as_str())));
    }

    // Path variables with a value are filled in; others stay as `:name`.
    let mut url = crate::resolve::replace_path_variables(&spec.url, |name| {
        spec.path_vars
            .iter()
            .find(|kv| kv.name == name && !kv.value.is_empty())
            .map(|kv| kv.value.clone())
    });
    let mut query: Vec<(String, String)> = spec
        .query
        .iter()
        .filter(|q| q.enabled)
        .map(|q| (q.name.clone(), q.value.clone()))
        .collect();
    let mut headers: Vec<(String, String)> = spec
        .headers
        .iter()
        .filter(|h| h.enabled)
        .map(|h| (h.name.clone(), h.value.clone()))
        .collect();
    match &spec.auth {
        Auth::None | Auth::Inherit => {}
        Auth::OAuth2(o) => headers.push((
            "Authorization".into(),
            format!("{} {{{{access_token}}}}", o.header_prefix.trim()),
        )),
        Auth::Basic { username, password } => parts.push(format!(
            "-u {}",
            sh_quote(&format!("{username}:{password}"))
        )),
        Auth::Bearer { token } => headers.push(("Authorization".into(), format!("Bearer {token}"))),
        Auth::ApiKey {
            name,
            value,
            location,
        } => match location {
            ApiKeyLocation::Header => headers.push((name.clone(), value.clone())),
            ApiKeyLocation::Query => query.push((name.clone(), value.clone())),
        },
    }
    if !query.is_empty() {
        let q = query
            .iter()
            .map(|(n, v)| format!("{}={}", url_encode(n), url_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&q);
    }
    let has_ct = headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("content-type"));
    if let Some(ct) = spec.body.default_content_type().filter(|_| !has_ct) {
        headers.push(("Content-Type".into(), ct.to_string()));
    }
    for (n, v) in &headers {
        parts.push(format!("-H {}", sh_quote(&format!("{n}: {v}"))));
    }
    match &spec.body {
        Body::None => {}
        Body::Json(t) | Body::Xml(t) | Body::Text(t) => {
            parts.push(format!("--data-raw {}", sh_quote(t)))
        }
        Body::FormUrlEncoded(kvs) => {
            for kv in kvs.iter().filter(|k| k.enabled) {
                parts.push(format!(
                    "--data-urlencode {}",
                    sh_quote(&format!("{}={}", kv.name, kv.value))
                ));
            }
        }
        Body::Multipart(fields) => {
            for f in fields.iter().filter(|k| k.enabled) {
                let (flag, value) = if f.file {
                    ("--form", format!("{}=@{}", f.name, f.value))
                } else {
                    ("--form-string", format!("{}={}", f.name, f.value))
                };
                parts.push(format!("{flag} {}", sh_quote(&value)));
            }
        }
        Body::Binary(path) => {
            parts.push(format!("--data-binary {}", sh_quote(&format!("@{path}"))))
        }
    }
    if spec.settings.follow_redirects {
        parts.push("-L".into());
    }
    if !spec.settings.verify_tls {
        parts.push("-k".into());
    }
    parts.push(sh_quote(&url));
    parts.join(" \\\n  ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!(
            shell_words(r#"curl -H 'A: b c' "x\"y" a\ b $'l1\nl2'"#).unwrap(),
            vec!["curl", "-H", "A: b c", "x\"y", "a b", "l1\nl2"]
        );
        assert_eq!(
            shell_words("curl \\\n  -X POST").unwrap(),
            vec!["curl", "-X", "POST"]
        );
        assert_eq!(shell_words("curl ^\r\n -k").unwrap(), vec!["curl", "-k"]);
        assert_eq!(shell_words("curl ''").unwrap(), vec!["curl", ""]);
        assert!(matches!(
            shell_words("curl 'x"),
            Err(CurlError::UnterminatedQuote)
        ));
    }

    #[test]
    fn chrome_copy_as_curl() {
        let cmd = r#"curl 'https://api.example.com/v1/orders?page=2' \
  -H 'accept: application/json' \
  -H 'authorization: Bearer abc.def' \
  -H 'content-type: application/json' \
  --data-raw '{"qty":2}' \
  --compressed"#;
        let r = import(cmd).unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.spec.method, Method::Post);
        assert_eq!(r.spec.url, "https://api.example.com/v1/orders?page=2");
        assert_eq!(
            r.spec.auth,
            Auth::Bearer {
                token: "abc.def".into()
            }
        );
        assert_eq!(r.spec.body, Body::Json(r#"{"qty":2}"#.into()));
        assert_eq!(
            r.spec.headers,
            vec![KeyValue::new("accept", "application/json")]
        );
    }

    #[test]
    fn methods_and_flags() {
        let r = import("curl -X DELETE -sSL -k --max-time 5 https://x.test/a").unwrap();
        assert_eq!(r.spec.method, Method::Delete);
        assert!(r.spec.settings.follow_redirects);
        assert!(!r.spec.settings.verify_tls);
        assert_eq!(r.spec.settings.timeout, Duration::from_secs(5));
        assert_eq!(r.warnings.len(), 1, "insecure is reported");

        assert_eq!(import("curl -I x.test").unwrap().spec.method, Method::Head);
        assert_eq!(
            import("curl --request=PROPFIND x.test")
                .unwrap()
                .spec
                .method,
            Method::Custom("PROPFIND".into())
        );
        assert_eq!(
            import("curl -XPUT x.test").unwrap().spec.method,
            Method::Put
        );
    }

    #[test]
    fn form_and_get_data() {
        let r = import("curl -d a=1 -d 'b=two words' https://x.test").unwrap();
        assert_eq!(r.spec.method, Method::Post);
        assert_eq!(
            r.spec.body,
            Body::FormUrlEncoded(vec![
                KeyValue::new("a", "1"),
                KeyValue::new("b", "two words")
            ])
        );
        let r = import("curl -G --data-urlencode 'q=a b' https://x.test/s").unwrap();
        assert_eq!(r.spec.method, Method::Get);
        assert_eq!(r.spec.url, "https://x.test/s?q=a+b");
        let r = import("curl -F name=x -F file=@a.png -F 'c=<c.txt' https://x.test").unwrap();
        assert_eq!(
            r.spec.body,
            Body::Multipart(vec![
                FormField::text("name", "x"),
                FormField::file("file", "a.png")
            ])
        );
        assert_eq!(r.warnings.len(), 1);
        let out = export(&r.spec);
        assert!(out.contains("--form file=@a.png"), "{out}");
        assert!(out.contains("--form-string name=x"), "{out}");
    }

    #[test]
    fn basic_auth_and_unknown_flags() {
        let r = import("curl -u user:pa:ss --frobnicate -o out.json https://x.test").unwrap();
        assert_eq!(
            r.spec.auth,
            Auth::Basic {
                username: "user".into(),
                password: "pa:ss".into()
            }
        );
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
    }

    #[test]
    fn json_flag() {
        let r = import(r#"curl --json '{"a":1}' https://x.test"#).unwrap();
        assert_eq!(r.spec.body, Body::Json(r#"{"a":1}"#.into()));
        assert_eq!(
            r.spec.headers,
            vec![KeyValue::new("Accept", "application/json")]
        );
    }

    #[test]
    fn errors() {
        assert_eq!(import("wget x"), Err(CurlError::NotCurl));
        assert_eq!(import("curl -H"), Err(CurlError::MissingValue("-H".into())));
        assert_eq!(import("curl -L"), Err(CurlError::NoUrl));
    }

    #[test]
    fn export_roundtrip() {
        let mut spec = RequestSpec::new(Method::Patch, "{{base_url}}/orders/1");
        spec.headers.push(KeyValue::new("X-Note", "it's"));
        spec.auth = Auth::Bearer {
            token: "{{token}}".into(),
        };
        spec.body = Body::Json(r#"{"status":"done"}"#.into());
        spec.settings.follow_redirects = false;
        let cmd = export(&spec);
        let mut with_path = RequestSpec::new(Method::Get, "{{base_url}}/orders/:id/:part");
        with_path.path_vars = vec![KeyValue::new("id", "{{order_id}}")];
        assert!(
            export(&with_path).contains("'{{base_url}}/orders/{{order_id}}/:part'"),
            "{}",
            export(&with_path)
        );
        assert!(
            cmd.contains("-H 'Authorization: Bearer {{token}}'"),
            "{cmd}"
        );
        let back = import(&cmd).unwrap();
        assert_eq!(back.spec.method, spec.method);
        assert_eq!(back.spec.url, spec.url);
        assert_eq!(back.spec.auth, spec.auth);
        assert_eq!(back.spec.body, spec.body);
        assert_eq!(back.spec.headers, spec.headers);
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
    }
}
