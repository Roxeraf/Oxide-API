//! Postman Collection v2.1 and Postman environment import and export.
//!
//! Every Postman feature that is not carried over is listed in the import
//! report with the item it belongs to. Scripts are never executed; their
//! presence is reported. Exports never contain credentials: literal secrets
//! are left empty and listed in the export report.
//!
//! Carried over both ways: folders, requests, descriptions, auth on the
//! collection, folders and requests (with inheritance), OAuth 2.0 settings,
//! collection variables, path variables, file bodies and saved example responses.

use serde_json::{Map, Value, json};

use crate::collection::{
    Collection, EnvVar, Environment, Example, Folder, Item, SavedRequest, new_id,
};
use crate::model::{
    ApiKeyLocation, Auth, Body, ClientAuthentication, FormField, KeyValue, Method, OAuth2,
    OAuth2Grant, RequestSettings, RequestSpec, TokenPlacement,
};
use crate::secrets::{
    is_credential_field, is_sensitive_query_name, take_auth_secrets, take_secrets,
};

const SCHEMA_V21: &str = "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportNote {
    /// Where the note applies, e.g. `Orders / Create order`. Empty for the collection itself.
    pub location: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct CollectionImport {
    pub collection: Collection,
    pub notes: Vec<ImportNote>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PostmanError {
    #[error("not valid JSON: {0}")]
    Json(String),
    #[error("not a Postman collection (missing `info` or `item`)")]
    NotACollection,
    #[error("unsupported collection schema {0}; only v2.0 and v2.1 are supported")]
    UnsupportedSchema(String),
    #[error("not a Postman environment (missing `values`)")]
    NotAnEnvironment,
}

struct Ctx {
    notes: Vec<ImportNote>,
}

impl Ctx {
    fn note(&mut self, path: &[String], message: impl Into<String>) {
        self.notes.push(ImportNote {
            location: path.join(" / "),
            message: message.into(),
        });
    }
}

fn s(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn disabled(v: &Value) -> bool {
    v.get("disabled").and_then(Value::as_bool).unwrap_or(false)
}

/// A Postman description: a string or `{"content": "...", "type": "text/markdown"}`.
fn description(node: &Value) -> String {
    match node.get("description") {
        Some(Value::Object(o)) => o.get("content").map(s).unwrap_or_default(),
        Some(v) => s(v),
        None => String::new(),
    }
}

/// Gives an imported copy a distinct name without replacing workspace data.
pub fn import_copy_name<'a>(name: &str, existing: impl IntoIterator<Item = &'a str>) -> String {
    let existing: Vec<_> = existing.into_iter().collect();
    let taken = |name: &str| {
        existing
            .iter()
            .any(|other| other.eq_ignore_ascii_case(name))
    };
    if !taken(name) {
        return name.to_owned();
    }
    for number in 2.. {
        let copy = format!("{name} ({number})");
        if !taken(&copy) {
            return copy;
        }
    }
    unreachable!()
}

/// Imports a Postman collection export (v2.0/v2.1 JSON).
pub fn import_collection(json: &str) -> Result<CollectionImport, PostmanError> {
    let root: Value = serde_json::from_str(json).map_err(|e| PostmanError::Json(e.to_string()))?;
    let info = root.get("info").ok_or(PostmanError::NotACollection)?;
    let items = root
        .get("item")
        .and_then(Value::as_array)
        .ok_or(PostmanError::NotACollection)?;
    if let Some(schema) = info.get("schema").and_then(Value::as_str)
        && !(schema.contains("v2.1") || schema.contains("v2.0"))
    {
        return Err(PostmanError::UnsupportedSchema(schema.to_string()));
    }
    let name = info
        .get("name")
        .map(s)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Imported collection".into());

    let mut ctx = Ctx { notes: Vec::new() };
    let root_path: Vec<String> = Vec::new();
    note_common(&root, &root_path, &mut ctx);
    note_behavior(&root, &root_path, &mut ctx);

    let mut collection = Collection::new(name.clone());
    collection.description = description(info);
    collection.auth = match root.get("auth") {
        Some(a) => convert_auth(a, &root_path, &mut ctx),
        None => Auth::None,
    };
    collection.items = convert_items(items, &root_path, &mut ctx);

    if let Some(vars) = root.get("variable").and_then(Value::as_array) {
        let mut marked = Vec::new();
        for v in vars {
            let key = v.get("key").map(s).unwrap_or_default();
            if key.is_empty() {
                continue;
            }
            let mut var = EnvVar::new(key, v.get("value").map(s).unwrap_or_default());
            var.enabled = !disabled(v);
            var.secret = v.get("type").and_then(Value::as_str) == Some("secret");
            if !var.secret
                && (is_sensitive_query_name(&var.name) || is_credential_field(&var.name))
                && !var.value.is_empty()
            {
                var.secret = true;
                marked.push(var.name.clone());
            }
            collection.variables.push(var);
        }
        if !collection.variables.is_empty() {
            ctx.note(
                &root_path,
                format!(
                    "{} collection variable(s) imported; an active environment's values take precedence",
                    collection.variables.len()
                ),
            );
        }
        if !marked.is_empty() {
            ctx.note(
                &root_path,
                format!(
                    "variable(s) {} look like credentials and were marked secret (kept in the OS credential store, not in files)",
                    marked.join(", ")
                ),
            );
        }
    }

    Ok(CollectionImport {
        collection,
        notes: ctx.notes,
    })
}

/// Notes for features that can appear on collections, folders and requests.
fn note_common(node: &Value, path: &[String], ctx: &mut Ctx) {
    if let Some(events) = node.get("event").and_then(Value::as_array) {
        for e in events {
            let has_code = e
                .get("script")
                .and_then(|sc| sc.get("exec"))
                .map(|ex| match ex {
                    Value::Array(lines) => lines.iter().any(|l| !s(l).trim().is_empty()),
                    Value::String(t) => !t.trim().is_empty(),
                    _ => false,
                })
                .unwrap_or(false);
            if has_code {
                let kind = match e.get("listen").and_then(Value::as_str) {
                    Some("prerequest") => "pre-request script",
                    Some("test") => "test script",
                    _ => "script",
                };
                ctx.note(
                    path,
                    format!("{kind} not imported (scripts are never executed)"),
                );
            }
        }
    }
}

/// Collection- and folder-level `protocolProfileBehavior` has no equivalent.
fn note_behavior(node: &Value, path: &[String], ctx: &mut Ctx) {
    if node
        .get("protocolProfileBehavior")
        .is_some_and(|p| p.as_object().is_some_and(|o| !o.is_empty()))
    {
        ctx.note(path, "protocolProfileBehavior settings not imported");
    }
}

/// Request-level `protocolProfileBehavior`: TLS verification and redirect
/// settings map to request settings; anything else is reported.
fn apply_behavior(node: &Value, settings: &mut RequestSettings, path: &[String], ctx: &mut Ctx) {
    let Some(b) = node
        .get("protocolProfileBehavior")
        .and_then(Value::as_object)
    else {
        return;
    };
    let mut ignored = Vec::new();
    for (key, value) in b {
        match (key.as_str(), value) {
            ("strictSSL", Value::Bool(v)) => settings.verify_tls = *v,
            ("followRedirects", Value::Bool(v)) => settings.follow_redirects = *v,
            ("maxRedirects", v) if v.as_u64().is_some() => {
                settings.max_redirects = v.as_u64().unwrap_or(10).min(u32::MAX as u64) as u32
            }
            _ => ignored.push(key.clone()),
        }
    }
    if !settings.verify_tls {
        ctx.note(
            path,
            "TLS certificate verification is turned off for this request (strictSSL: false)",
        );
    }
    if !ignored.is_empty() {
        ctx.note(
            path,
            format!(
                "protocolProfileBehavior settings not imported: {}",
                ignored.join(", ")
            ),
        );
    }
}

fn convert_items(items: &[Value], parent: &[String], ctx: &mut Ctx) -> Vec<Item> {
    let mut out = Vec::new();
    for (ix, item) in items.iter().enumerate() {
        let name = item
            .get("name")
            .map(s)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Untitled {}", ix + 1));
        let mut path = parent.to_vec();
        path.push(name.clone());
        note_common(item, &path, ctx);
        if let Some(children) = item.get("item").and_then(Value::as_array) {
            note_behavior(item, &path, ctx);
            let mut folder = Folder::new(name);
            folder.description = description(item);
            folder.auth = match item.get("auth") {
                Some(a) => convert_auth(a, &path, ctx),
                None => Auth::Inherit,
            };
            folder.items = convert_items(children, &path, ctx);
            out.push(Item::Folder(folder));
        } else if let Some(request) = item.get("request") {
            let mut spec = convert_request(request, &path, ctx);
            apply_behavior(item, &mut spec.settings, &path, ctx);
            let mut saved = SavedRequest::new(name, spec);
            if let Some(responses) = item.get("response").and_then(Value::as_array) {
                let mut dropped = 0;
                saved.examples = responses
                    .iter()
                    .enumerate()
                    .map(|(i, r)| convert_example(r, i, &mut dropped))
                    .collect();
                if dropped > 0 {
                    ctx.note(
                        &path,
                        format!("{dropped} credential value(s) in saved examples were left out"),
                    );
                }
            }
            out.push(Item::Request(saved));
        } else {
            ctx.note(&path, "item without request or children skipped");
        }
    }
    out
}

/// A saved example response. Credentials in it (sensitive headers of the
/// response or of the original request, secret form fields, auth values) are
/// dropped and counted in `dropped`: examples are documentation.
fn convert_example(r: &Value, ix: usize, dropped: &mut usize) -> Example {
    let name = r
        .get("name")
        .map(s)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("Example {}", ix + 1));
    let headers = r
        .get("header")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|header| {
            KeyValue::new(
                header.get("key").map(s).unwrap_or_default(),
                header.get("value").map(s).unwrap_or_default(),
            )
        })
        .filter(|header| !header.name.is_empty())
        .collect();
    let request = r
        .get("originalRequest")
        .filter(|request| !request.is_null())
        .map(|request| {
            let mut scratch = Ctx { notes: Vec::new() };
            convert_request(request, &[], &mut scratch)
        });
    let mut example = Example {
        name,
        status: r
            .get("code")
            .and_then(Value::as_u64)
            .map(|c| c.min(u16::MAX as u64) as u16)
            .unwrap_or(0),
        status_text: r.get("status").map(s).unwrap_or_default(),
        headers,
        body: r.get("body").map(s).unwrap_or_default(),
        request,
    };
    *dropped += example.redact_secrets();
    example
}

fn convert_request(req: &Value, path: &[String], ctx: &mut Ctx) -> RequestSpec {
    // A request may be just a URL string.
    if let Value::String(url) = req {
        return RequestSpec::new(Method::Get, url.clone());
    }
    let method_name = req.get("method").map(s).unwrap_or_else(|| "GET".into());
    let method = Method::parse(&method_name).unwrap_or_else(|_| {
        ctx.note(path, format!("invalid method {method_name:?}, using GET"));
        Method::Get
    });
    let (url, query) = convert_url(req.get("url"));
    let mut spec = RequestSpec::new(method, url);
    spec.query = query;
    spec.path_vars = convert_path_vars(req.get("url"), &spec.url);

    match req.get("header") {
        Some(Value::Array(hs)) => {
            for h in hs {
                let mut kv = KeyValue::new(
                    h.get("key").map(s).unwrap_or_default(),
                    h.get("value").map(s).unwrap_or_default(),
                );
                kv.enabled = !disabled(h);
                if !kv.name.is_empty() {
                    spec.headers.push(kv);
                }
            }
        }
        Some(Value::String(raw)) => {
            for line in raw.lines() {
                if let Some((n, v)) = line.split_once(':') {
                    spec.headers.push(KeyValue::new(n.trim(), v.trim()));
                }
            }
        }
        _ => {}
    }

    // No `auth` means "inherit auth from parent" in Postman.
    spec.auth = match req.get("auth") {
        Some(a) => convert_auth(a, path, ctx),
        None => Auth::Inherit,
    };

    if let Some(body) = req.get("body") {
        spec.body = convert_body(body, &spec.headers, path, ctx);
    }
    spec.description = description(req);
    if spec.url.contains("{{$") || spec.headers.iter().any(|h| h.value.contains("{{$")) {
        ctx.note(path, "Postman dynamic variables ({{$...}}) are not supported and will be reported as unresolved");
    }
    spec
}

fn convert_url(url: Option<&Value>) -> (String, Vec<KeyValue>) {
    match url {
        None => (String::new(), Vec::new()),
        Some(Value::String(raw)) => (raw.clone(), Vec::new()),
        Some(obj) => {
            let raw = obj.get("raw").map(s).unwrap_or_default();
            // Keep the query in the URL text when there is a raw URL: it is
            // exactly what the user saw. Disabled params (not in the raw URL)
            // become disabled query entries.
            let disabled_params: Vec<KeyValue> = obj
                .get("query")
                .and_then(Value::as_array)
                .map(|q| {
                    q.iter()
                        .filter(|p| disabled(p))
                        .map(|p| KeyValue {
                            name: p.get("key").map(s).unwrap_or_default(),
                            value: p.get("value").map(s).unwrap_or_default(),
                            enabled: false,
                        })
                        .collect()
                })
                .unwrap_or_default();
            if !raw.is_empty() {
                return (raw, disabled_params);
            }
            if obj.get("host").is_none() && obj.get("path").is_none() {
                return (String::new(), disabled_params);
            }
            // Reassemble from parts.
            let protocol = obj.get("protocol").map(s).unwrap_or_else(|| "https".into());
            let host = match obj.get("host") {
                Some(Value::Array(parts)) => parts.iter().map(s).collect::<Vec<_>>().join("."),
                Some(v) => s(v),
                None => String::new(),
            };
            let port = obj
                .get("port")
                .map(|p| format!(":{}", s(p)))
                .unwrap_or_default();
            let p = match obj.get("path") {
                Some(Value::Array(parts)) => parts.iter().map(s).collect::<Vec<_>>().join("/"),
                Some(v) => s(v),
                None => String::new(),
            };
            let query = obj
                .get("query")
                .and_then(Value::as_array)
                .map(|q| {
                    q.iter()
                        .map(|p| KeyValue {
                            name: p.get("key").map(s).unwrap_or_default(),
                            value: p.get("value").map(s).unwrap_or_default(),
                            enabled: !disabled(p),
                        })
                        .collect()
                })
                .unwrap_or_default();
            (format!("{protocol}://{host}{port}/{p}"), query)
        }
    }
}

/// Postman's `url.variable` list, limited to the `:name`s the URL contains.
fn convert_path_vars(url: Option<&Value>, raw: &str) -> Vec<KeyValue> {
    let names = crate::resolve::path_variable_names(raw);
    let mut out = Vec::new();
    for v in url
        .and_then(|u| u.get("variable"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = v.get("key").map(s).unwrap_or_default();
        if names.contains(&name) && !out.iter().any(|kv: &KeyValue| kv.name == name) {
            out.push(KeyValue::new(
                name,
                v.get("value").map(s).unwrap_or_default(),
            ));
        }
    }
    out
}

fn kv_list_get(list: Option<&Value>, key: &str) -> String {
    // v2.0 exports use an object instead of a key/value list.
    if let Some(Value::Object(o)) = list {
        return o.get(key).map(s).unwrap_or_default();
    }
    list.and_then(Value::as_array)
        .and_then(|l| {
            l.iter()
                .find(|e| e.get("key").and_then(Value::as_str) == Some(key))
        })
        .and_then(|e| e.get("value"))
        .map(s)
        .unwrap_or_default()
}

fn convert_auth(auth: &Value, path: &[String], ctx: &mut Ctx) -> Auth {
    let ty = auth.get("type").and_then(Value::as_str).unwrap_or("noauth");
    match ty {
        "noauth" => Auth::None,
        "bearer" => Auth::Bearer {
            token: kv_list_get(auth.get("bearer"), "token"),
        },
        "basic" => Auth::Basic {
            username: kv_list_get(auth.get("basic"), "username"),
            password: kv_list_get(auth.get("basic"), "password"),
        },
        "apikey" => {
            let list = auth.get("apikey");
            Auth::ApiKey {
                name: kv_list_get(list, "key"),
                value: kv_list_get(list, "value"),
                location: if kv_list_get(list, "in") == "query" {
                    ApiKeyLocation::Query
                } else {
                    ApiKeyLocation::Header
                },
            }
        }
        "oauth2" => convert_oauth2(auth.get("oauth2"), path, ctx),
        other => {
            ctx.note(
                path,
                format!("auth type \"{other}\" is not supported yet; imported without auth"),
            );
            Auth::None
        }
    }
}

fn convert_oauth2(list: Option<&Value>, path: &[String], ctx: &mut Ctx) -> Auth {
    let get = |k: &str| kv_list_get(list, k);
    let grant = match get("grant_type").as_str() {
        "client_credentials" => OAuth2Grant::ClientCredentials,
        "password_credentials" | "password" => OAuth2Grant::Password,
        "authorization_code_with_pkce" if get("challengeMethod") != "plain" => {
            OAuth2Grant::AuthorizationCodePkce
        }
        // Postman's default grant is authorization code.
        "" | "authorization_code" | "authorization_code_with_pkce" | "implicit" => {
            let g = get("grant_type");
            let g = if g.is_empty() {
                "authorization_code"
            } else {
                g.as_str()
            };
            ctx.note(
                path,
                format!(
                    "OAuth 2.0 grant \"{g}\" is not supported yet (client credentials and password are); imported without auth"
                ),
            );
            return Auth::None;
        }
        other => {
            ctx.note(
                path,
                format!("OAuth 2.0 grant \"{other}\" is not supported; imported without auth"),
            );
            return Auth::None;
        }
    };
    let mut extra_params = Vec::new();
    for key in ["audience", "resource"] {
        let v = get(key);
        if !v.is_empty() {
            extra_params.push(KeyValue::new(key, v));
        }
    }
    let mut ignored_params = 0;
    if let Some(params) = list
        .and_then(Value::as_array)
        .and_then(|l| {
            l.iter()
                .find(|e| e.get("key").and_then(Value::as_str) == Some("tokenRequestParams"))
        })
        .and_then(|e| e.get("value"))
        .and_then(Value::as_array)
    {
        for p in params {
            let send_as = p
                .get("send_as")
                .and_then(Value::as_str)
                .unwrap_or("request_body");
            if send_as == "request_body" {
                let mut kv = KeyValue::new(
                    p.get("key").map(s).unwrap_or_default(),
                    p.get("value").map(s).unwrap_or_default(),
                );
                kv.enabled = p.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                if !kv.name.is_empty() {
                    extra_params.push(kv);
                }
            } else {
                ignored_params += 1;
            }
        }
    }
    if ignored_params > 0 {
        ctx.note(
            path,
            format!("{ignored_params} OAuth 2.0 token request parameter(s) sent as header or URL parameter not imported"),
        );
    }
    if !get("accessToken").is_empty() {
        ctx.note(
            path,
            "the access token saved in the collection was not imported; a new one is fetched when needed",
        );
    }
    let header_prefix = get("headerPrefix");
    Auth::OAuth2(OAuth2 {
        grant,
        token_url: get("accessTokenUrl"),
        authorization_url: get("authUrl"),
        redirect_url: get("redirect_uri"),
        client_id: get("clientId"),
        client_secret: get("clientSecret"),
        username: get("username"),
        password: get("password"),
        scope: get("scope"),
        client_authentication: if get("client_authentication") == "body" {
            ClientAuthentication::Body
        } else {
            ClientAuthentication::BasicHeader
        },
        add_token_to: if get("addTokenTo") == "queryParams" {
            TokenPlacement::Query
        } else {
            TokenPlacement::Header
        },
        header_prefix: if header_prefix.is_empty() {
            "Bearer".into()
        } else {
            header_prefix
        },
        extra_params,
    })
}

fn convert_body(body: &Value, headers: &[KeyValue], path: &[String], ctx: &mut Ctx) -> Body {
    if body
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Body::None;
    }
    let mode = body.get("mode").and_then(Value::as_str).unwrap_or("");
    let list = |key: &str| -> Vec<Value> {
        body.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    match mode {
        "" => Body::None,
        "raw" => {
            let raw = body.get("raw").map(s).unwrap_or_default();
            if raw.is_empty() {
                return Body::None;
            }
            let lang = body
                .get("options")
                .and_then(|o| o.get("raw"))
                .and_then(|r| r.get("language"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let ct = headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case("content-type"))
                .map(|h| h.value.to_ascii_lowercase())
                .unwrap_or_default();
            if lang == "json" || ct.contains("json") {
                Body::Json(raw)
            } else if lang == "xml" || ct.contains("xml") {
                Body::Xml(raw)
            } else {
                Body::Text(raw)
            }
        }
        "urlencoded" => Body::FormUrlEncoded(
            list("urlencoded")
                .iter()
                .map(|e| KeyValue {
                    name: e.get("key").map(s).unwrap_or_default(),
                    value: e.get("value").map(s).unwrap_or_default(),
                    enabled: !disabled(e),
                })
                .collect(),
        ),
        "formdata" => {
            let mut fields = Vec::new();
            for entry in list("formdata") {
                let name = entry.get("key").map(s).unwrap_or_default();
                let enabled = !disabled(&entry);
                let content_type = entry.get("contentType").map(s).unwrap_or_default();
                if entry.get("type").and_then(Value::as_str) == Some("file") {
                    let mut paths: Vec<String> = match entry.get("src") {
                        Some(Value::Array(paths)) => paths
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect(),
                        Some(Value::String(path)) => vec![path.clone()],
                        _ => Vec::new(),
                    };
                    paths.retain(|path| !path.trim().is_empty());
                    if paths.is_empty() {
                        ctx.note(
                            path,
                            format!("file field \"{name}\" has no file; choose one before sending"),
                        );
                        paths.push(String::new());
                    }
                    fields.extend(paths.into_iter().map(|path| FormField {
                        content_type: content_type.clone(),
                        enabled,
                        ..FormField::file(&name, path)
                    }));
                } else {
                    fields.push(FormField {
                        content_type,
                        enabled,
                        ..FormField::text(name, entry.get("value").map(s).unwrap_or_default())
                    });
                }
            }
            Body::Multipart(fields)
        }
        "graphql" => {
            let gql = body.get("graphql");
            let query = gql.and_then(|g| g.get("query")).map(s).unwrap_or_default();
            let variables = gql
                .and_then(|g| g.get("variables"))
                .map(s)
                .unwrap_or_default();
            let variables = if variables.trim().is_empty() {
                "{}"
            } else {
                variables.trim()
            };
            ctx.note(
                path,
                "GraphQL body converted to JSON with the original variables",
            );
            if serde_json::from_str::<Value>(variables).is_err()
                && crate::vars::references(variables).next().is_none()
            {
                ctx.note(
                    path,
                    "GraphQL variables are invalid JSON; correct them in Body before sending",
                );
            }
            Body::Json(format!(
                r#"{{"query":{},"variables":{variables}}}"#,
                Value::String(query)
            ))
        }
        "file" => {
            let src = file_src(body.get("file").and_then(|f| f.get("src")));
            if src.is_empty() {
                ctx.note(path, "binary body has no file; choose one before sending");
            } else {
                ctx.note(
                    path,
                    format!("binary body reads the file {src}; check that the path exists on this computer"),
                );
            }
            Body::Binary(src)
        }
        other => {
            ctx.note(
                path,
                format!("body mode \"{other}\" not supported; body not imported"),
            );
            Body::None
        }
    }
}

/// A Postman file `src`: a path, or a list of paths (only the first is kept).
fn file_src(v: Option<&Value>) -> String {
    match v {
        Some(Value::Array(a)) => a.first().map(s).unwrap_or_default(),
        Some(v) => s(v),
        None => String::new(),
    }
}

/// Imports a Postman environment export.
pub fn import_environment(json: &str) -> Result<Environment, PostmanError> {
    let root: Value = serde_json::from_str(json).map_err(|e| PostmanError::Json(e.to_string()))?;
    let values = root
        .get("values")
        .and_then(Value::as_array)
        .ok_or(PostmanError::NotAnEnvironment)?;
    let mut env = Environment::new(
        root.get("name")
            .map(s)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Imported environment".into()),
    );
    for v in values {
        let key = v.get("key").map(s).unwrap_or_default();
        if key.is_empty() {
            continue;
        }
        let mut var = EnvVar::new(key, v.get("value").map(s).unwrap_or_default());
        var.enabled = v.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        var.secret = v.get("type").and_then(Value::as_str) == Some("secret")
            || is_credential_field(&var.name);
        env.vars.push(var);
    }
    Ok(env)
}

// ---------------------------------------------------------------- export

#[derive(Debug, Clone)]
pub struct Export {
    /// Pretty-printed JSON.
    pub json: String,
    /// What was left out or changed, by item.
    pub notes: Vec<ImportNote>,
}

/// What to include in an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportOptions {
    /// Saved example responses (can make the file much larger).
    pub include_examples: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            include_examples: true,
        }
    }
}

/// Exports a collection as Postman Collection v2.1 JSON.
///
/// Literal secrets (auth values, sensitive headers, query parameters and form
/// fields, secret collection variables) are exported empty and reported;
/// `{{variable}}` references are kept.
pub fn export_collection(collection: &Collection) -> Export {
    export_collection_with(collection, ExportOptions::default())
}

pub fn export_collection_with(collection: &Collection, options: ExportOptions) -> Export {
    export_tree(
        &collection.id,
        &collection.name,
        &collection.description,
        &collection.auth,
        &collection.variables,
        &collection.items,
        options,
    )
}

/// Exports the folder at `folder_path` as a collection of its own. The auth
/// its requests inherit becomes the collection's auth; the collection's
/// variables are included. `None` if the path is not a folder.
pub fn export_folder(
    collection: &Collection,
    folder_path: &[usize],
    options: ExportOptions,
) -> Option<Export> {
    let Item::Folder(f) = collection.item(folder_path)? else {
        return None;
    };
    let auth = collection.inherited_auth(folder_path);
    Some(export_tree(
        &new_id(),
        &f.name,
        &f.description,
        &auth,
        &collection.variables,
        &f.items,
        options,
    ))
}

fn export_tree(
    id: &str,
    name: &str,
    description: &str,
    auth: &Auth,
    variables: &[EnvVar],
    items: &[Item],
    options: ExportOptions,
) -> Export {
    let mut ctx = Ctx { notes: Vec::new() };
    let root_path: Vec<String> = Vec::new();
    let items = export_items(items, &root_path, options, &mut ctx);
    let mut info = json!({"_postman_id": id, "name": name, "schema": SCHEMA_V21});
    if !description.is_empty() {
        info["description"] = Value::String(description.into());
    }
    let mut root = Map::new();
    root.insert("info".into(), info);
    root.insert("item".into(), Value::Array(items));
    // At the top, "inherit" has nothing to inherit from: same as no auth.
    if let Some(auth) = export_parent_auth(auth, &root_path, &mut ctx) {
        root.insert("auth".into(), auth);
    }
    if !variables.is_empty() {
        let vars = export_vars(variables, &root_path, &mut ctx, false);
        root.insert("variable".into(), Value::Array(vars));
    }
    Export {
        json: to_pretty(&Value::Object(root)),
        notes: ctx.notes,
    }
}

/// Collection or folder auth without literal secrets; `None` for inherit/none.
fn export_parent_auth(auth: &Auth, path: &[String], ctx: &mut Ctx) -> Option<Value> {
    let mut auth = auth.clone();
    let removed: Vec<String> = take_auth_secrets(&mut auth)
        .into_iter()
        .map(|(slot, _)| slot)
        .collect();
    if !removed.is_empty() {
        ctx.note(
            path,
            format!("secret value(s) left empty: {}", removed.join(", ")),
        );
    }
    match auth {
        Auth::Inherit | Auth::None => None,
        other => export_auth(&other),
    }
}

/// Exports an environment in Postman's environment format.
pub fn export_environment(env: &Environment) -> Export {
    let mut ctx = Ctx { notes: Vec::new() };
    let values = export_vars(&env.vars, std::slice::from_ref(&env.name), &mut ctx, true);
    let root = json!({
        "id": env.id,
        "name": env.name,
        "values": values,
        "_postman_variable_scope": "environment",
    });
    Export {
        json: to_pretty(&root),
        notes: ctx.notes,
    }
}

fn to_pretty(v: &Value) -> String {
    let mut text = serde_json::to_string_pretty(v).unwrap_or_default();
    text.push('\n');
    text
}

fn export_vars(vars: &[EnvVar], path: &[String], ctx: &mut Ctx, env_format: bool) -> Vec<Value> {
    let mut removed = Vec::new();
    let out = vars
        .iter()
        .map(|v| {
            let secret = v.secret || is_credential_field(&v.name);
            let value = if secret && !v.value.is_empty() {
                removed.push(v.name.clone());
                String::new()
            } else {
                v.value.clone()
            };
            let ty = if secret { "secret" } else { "default" };
            if env_format {
                json!({"key": v.name, "value": value, "type": ty, "enabled": v.enabled})
            } else {
                let mut o = json!({"key": v.name, "value": value, "type": ty});
                if !v.enabled {
                    o["disabled"] = Value::Bool(true);
                }
                o
            }
        })
        .collect();
    if !removed.is_empty() {
        ctx.note(
            path,
            format!("secret value(s) left empty: {}", removed.join(", ")),
        );
    }
    out
}

fn export_items(
    items: &[Item],
    parent: &[String],
    options: ExportOptions,
    ctx: &mut Ctx,
) -> Vec<Value> {
    items
        .iter()
        .map(|item| {
            let mut path = parent.to_vec();
            path.push(item.name().to_string());
            match item {
                Item::Folder(f) => {
                    let mut o = json!({"name": f.name, "item": export_items(&f.items, &path, options, ctx)});
                    if !f.description.is_empty() {
                        o["description"] = Value::String(f.description.clone());
                    }
                    match &f.auth {
                        Auth::Inherit => {}
                        Auth::None => o["auth"] = json!({"type": "noauth"}),
                        auth => {
                            if let Some(a) = export_parent_auth(auth, &path, ctx) {
                                o["auth"] = a;
                            }
                        }
                    }
                    o
                }
                Item::Request(r) => export_request(r, &path, options, ctx),
            }
        })
        .collect()
}

fn kv_entries(list: &[KeyValue], with_type: bool) -> Vec<Value> {
    list.iter()
        .map(|kv| {
            let mut o = json!({"key": kv.name, "value": kv.value});
            if with_type {
                o["type"] = Value::String("text".into());
            }
            if !kv.enabled {
                o["disabled"] = Value::Bool(true);
            }
            o
        })
        .collect()
}

fn export_request(
    r: &SavedRequest,
    path: &[String],
    options: ExportOptions,
    ctx: &mut Ctx,
) -> Value {
    let req = request_value(&r.spec, path, ctx);
    let spec = &r.spec;
    let mut item = Map::new();
    item.insert("name".into(), Value::String(r.name.clone()));
    let defaults = RequestSettings::default();
    let s = &spec.settings;
    let mut behavior = Map::new();
    if !s.verify_tls {
        behavior.insert("strictSSL".into(), Value::Bool(false));
    }
    if s.follow_redirects != defaults.follow_redirects {
        behavior.insert("followRedirects".into(), Value::Bool(s.follow_redirects));
    }
    if s.max_redirects != defaults.max_redirects {
        behavior.insert("maxRedirects".into(), json!(s.max_redirects));
    }
    if !behavior.is_empty() {
        item.insert("protocolProfileBehavior".into(), Value::Object(behavior));
    }
    if s.timeout != defaults.timeout {
        ctx.note(
            path,
            format!(
                "timeout ({} ms) not exported: Postman has no per-request timeout",
                s.timeout.as_millis()
            ),
        );
    }
    if s.max_body_bytes != defaults.max_body_bytes {
        ctx.note(path, "response size limit not exported");
    }
    item.insert("request".into(), req);
    if options.include_examples && !r.examples.is_empty() {
        let examples = r
            .examples
            .iter()
            .map(|e| export_example(e, path, ctx))
            .collect();
        item.insert("response".into(), Value::Array(examples));
    }
    Value::Object(item)
}

fn export_example(e: &Example, path: &[String], ctx: &mut Ctx) -> Value {
    let mut e = e.clone();
    let removed = e.redact_secrets();
    if removed > 0 {
        ctx.note(
            path,
            format!("{removed} credential value(s) redacted from a saved example"),
        );
    }
    let json_body = e.content_type().is_some_and(|c| c.contains("json"));
    let mut o = json!({
        "name": e.name,
        "status": e.status_text,
        "code": e.status,
        "_postman_previewlanguage": if json_body { "json" } else { "text" },
        "header": kv_entries(&e.headers, false),
        "cookie": [],
        "body": e.body,
    });
    if let Some(req) = &e.request {
        let mut scratch = Ctx { notes: Vec::new() };
        o["originalRequest"] = request_value(req, path, &mut scratch);
        ctx.notes.extend(
            scratch
                .notes
                .into_iter()
                .filter(|n| n.message.starts_with("secret")),
        );
    }
    o
}

/// The `request` object of an item (also used for examples' `originalRequest`).
fn request_value(spec: &RequestSpec, path: &[String], ctx: &mut Ctx) -> Value {
    let mut spec = spec.clone();
    let removed: Vec<String> = take_secrets(&mut spec)
        .into_iter()
        .map(|(slot, _)| slot)
        .collect();
    if !removed.is_empty() {
        ctx.note(
            path,
            format!("secret value(s) left empty: {}", removed.join(", ")),
        );
    }

    // Enabled query parameters go into the raw URL (what Postman shows and
    // sends); all of them, including disabled ones, into `query`.
    let mut raw = spec.url.clone();
    for kv in spec.query.iter().filter(|kv| kv.enabled) {
        raw.push(if raw.contains('?') { '&' } else { '?' });
        raw.push_str(&kv.name);
        raw.push('=');
        raw.push_str(&kv.value);
    }
    let mut url = json!({"raw": raw});
    let mut query: Vec<KeyValue> = spec
        .url
        .split_once('?')
        .map(|(_, q)| q.split('#').next().unwrap_or(""))
        .unwrap_or("")
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            KeyValue::new(k, v)
        })
        .collect();
    query.extend(spec.query.iter().cloned());
    if !query.is_empty() {
        url["query"] = Value::Array(kv_entries(&query, false));
    }
    let path_vars: Vec<KeyValue> = crate::resolve::path_variable_names(&spec.url)
        .into_iter()
        .map(|name| {
            let value = spec
                .path_vars
                .iter()
                .find(|kv| kv.name == name)
                .map(|kv| kv.value.clone())
                .unwrap_or_default();
            KeyValue::new(name, value)
        })
        .collect();
    if !path_vars.is_empty() {
        url["variable"] = Value::Array(kv_entries(&path_vars, false));
    }

    let mut req = Map::new();
    req.insert("method".into(), Value::String(spec.method.as_str().into()));
    req.insert(
        "header".into(),
        Value::Array(kv_entries(&spec.headers, false)),
    );
    // Postman reads a missing `auth` as "inherit from parent".
    match &spec.auth {
        Auth::Inherit => {}
        Auth::None => {
            req.insert("auth".into(), json!({"type": "noauth"}));
        }
        auth => {
            if let Some(a) = export_auth(auth) {
                req.insert("auth".into(), a);
            }
        }
    }
    if let Some(body) = export_body(&spec.body) {
        req.insert("body".into(), body);
    }
    req.insert("url".into(), url);
    if !spec.description.is_empty() {
        req.insert(
            "description".into(),
            Value::String(spec.description.clone()),
        );
    }
    Value::Object(req)
}

fn export_auth(auth: &Auth) -> Option<Value> {
    let entry = |k: &str, v: &str| json!({"key": k, "value": v, "type": "string"});
    match auth {
        Auth::None | Auth::Inherit => None,
        Auth::OAuth2(o) => {
            let mut list = vec![
                entry(
                    "grant_type",
                    match o.grant {
                        OAuth2Grant::ClientCredentials => "client_credentials",
                        OAuth2Grant::Password => "password_credentials",
                        OAuth2Grant::AuthorizationCodePkce => "authorization_code_with_pkce",
                    },
                ),
                entry("accessTokenUrl", &o.token_url),
                entry("clientId", &o.client_id),
                entry("clientSecret", &o.client_secret),
            ];
            if o.grant == OAuth2Grant::AuthorizationCodePkce {
                list.push(entry("authUrl", &o.authorization_url));
                list.push(entry("redirect_uri", &o.redirect_url));
                list.push(entry("challengeMethod", "S256"));
            }
            if o.grant == OAuth2Grant::Password {
                list.push(entry("username", &o.username));
                list.push(entry("password", &o.password));
            }
            if !o.scope.is_empty() {
                list.push(entry("scope", &o.scope));
            }
            list.push(entry(
                "client_authentication",
                match o.client_authentication {
                    ClientAuthentication::BasicHeader => "header",
                    ClientAuthentication::Body => "body",
                },
            ));
            list.push(entry(
                "addTokenTo",
                match o.add_token_to {
                    TokenPlacement::Header => "header",
                    TokenPlacement::Query => "queryParams",
                },
            ));
            list.push(entry("headerPrefix", &o.header_prefix));
            if !o.extra_params.is_empty() {
                let params: Vec<Value> = o
                    .extra_params
                    .iter()
                    .map(|kv| json!({"key": kv.name, "value": kv.value, "enabled": kv.enabled, "send_as": "request_body"}))
                    .collect();
                list.push(json!({"key": "tokenRequestParams", "value": params, "type": "any"}));
            }
            Some(json!({"type": "oauth2", "oauth2": list}))
        }
        Auth::Bearer { token } => {
            Some(json!({"type": "bearer", "bearer": [entry("token", token)]}))
        }
        Auth::Basic { username, password } => Some(json!({
            "type": "basic",
            "basic": [entry("username", username), entry("password", password)],
        })),
        Auth::ApiKey {
            name,
            value,
            location,
        } => {
            let place = match location {
                ApiKeyLocation::Header => "header",
                ApiKeyLocation::Query => "query",
            };
            Some(json!({
                "type": "apikey",
                "apikey": [entry("key", name), entry("value", value), entry("in", place)],
            }))
        }
    }
}

fn export_body(body: &Body) -> Option<Value> {
    let raw = |text: &str, lang: &str| json!({"mode": "raw", "raw": text, "options": {"raw": {"language": lang}}});
    match body {
        Body::None => None,
        Body::Json(t) => Some(raw(t, "json")),
        Body::Xml(t) => Some(raw(t, "xml")),
        Body::Text(t) => Some(raw(t, "text")),
        Body::FormUrlEncoded(list) => {
            Some(json!({"mode": "urlencoded", "urlencoded": kv_entries(list, false)}))
        }
        Body::Multipart(fields) => {
            let list: Vec<Value> = fields
                .iter()
                .map(|f| {
                    let mut o = if f.file {
                        json!({"key": f.name, "type": "file", "src": f.value})
                    } else {
                        json!({"key": f.name, "value": f.value, "type": "text"})
                    };
                    if !f.content_type.is_empty() {
                        o["contentType"] = json!(f.content_type);
                    }
                    if !f.enabled {
                        o["disabled"] = Value::Bool(true);
                    }
                    o
                })
                .collect();
            Some(json!({"mode": "formdata", "formdata": list}))
        }
        Body::Binary(path) => Some(json!({"mode": "file", "file": {"src": path}})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLLECTION: &str = r#"{
      "info": {"name": "Shop API", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "{{token}}", "type": "string"}]},
      "event": [{"listen": "prerequest", "script": {"exec": ["pm.environment.set('x', 1)"]}}],
      "variable": [{"key": "base_url", "value": "https://api.shop.test"}],
      "item": [
        {"name": "Orders", "item": [
          {"name": "List orders",
           "request": {"method": "GET", "header": [{"key": "Accept", "value": "application/json"},
                                                    {"key": "X-Off", "value": "1", "disabled": true}],
                       "url": {"raw": "{{base_url}}/orders?page=1", "host": ["{{base_url}}"], "path": ["orders"],
                               "query": [{"key": "page", "value": "1"}, {"key": "debug", "value": "1", "disabled": true}]}},
           "response": [{"name": "example"}]},
          {"name": "Create order",
           "event": [{"listen": "test", "script": {"exec": ["pm.test('ok', () => {})"]}}],
           "request": {"method": "POST", "header": [],
                       "auth": {"type": "basic", "basic": [{"key": "username", "value": "u"}, {"key": "password", "value": "p"}]},
                       "body": {"mode": "raw", "raw": "{\"qty\": 1}", "options": {"raw": {"language": "json"}}},
                       "url": "{{base_url}}/orders"}},
          {"name": "Upload",
           "request": {"method": "POST", "auth": {"type": "oauth2"},
                       "body": {"mode": "formdata", "formdata": [{"key": "note", "value": "hi", "type": "text"},
                                                                  {"key": "file", "type": "file", "src": "/tmp/a"}]},
                       "url": {"raw": "{{base_url}}/orders/:id/files", "variable": [{"key": "id", "value": "1"}]}}}
        ]},
        {"name": "Health", "request": "https://api.shop.test/health"}
      ]
    }"#;

    #[test]
    fn imports_every_file_in_a_postman_multipart_field() {
        let imported = import_collection(
            r#"{
            "info":{"name":"Files"},
            "item":[{"name":"Upload","request":{
                "method":"POST", "url":"https://example.test/upload",
                "body":{"mode":"formdata","formdata":[
                    {"key":"files","type":"file","src":["report.pdf","photo.png"]},
                    {"key":"draft","type":"file","src":["draft.pdf","draft.png"],"disabled":true},
                    {"key":"empty","type":"file","src":[]}
                ]}
            }}]
        }"#,
        )
        .unwrap();
        let Item::Request(request) = &imported.collection.items[0] else {
            panic!()
        };
        let Body::Multipart(parts) = &request.spec.body else {
            panic!()
        };
        assert_eq!(parts.len(), 5);
        assert!(parts.iter().all(|part| part.file));
        assert_eq!(parts[0], FormField::file("files", "report.pdf"));
        assert_eq!(parts[1], FormField::file("files", "photo.png"));
        assert!(!parts[2].enabled && !parts[3].enabled);
        assert_eq!(parts[4], FormField::file("empty", ""));
        assert!(
            imported
                .notes
                .iter()
                .any(|note| note.message.contains("choose one"))
        );
    }

    #[test]
    fn imports_structure_and_reports_gaps() {
        let r = import_collection(COLLECTION).unwrap();
        assert_eq!(r.collection.name, "Shop API");
        assert_eq!(r.collection.request_count(), 4);
        let Item::Folder(orders) = &r.collection.items[0] else {
            panic!()
        };
        let Item::Request(list) = &orders.items[0] else {
            panic!()
        };
        assert_eq!(list.spec.url, "{{base_url}}/orders?page=1");
        assert_eq!(list.spec.headers.len(), 2);
        assert!(!list.spec.headers[1].enabled);
        // Collection auth stays on the collection; the request inherits it.
        assert_eq!(list.spec.auth, Auth::Inherit);
        assert_eq!(
            r.collection.effective_auth(&list.id),
            Some(Auth::Bearer {
                token: "{{token}}".into()
            })
        );
        assert_eq!(list.examples.len(), 1);
        assert_eq!(list.examples[0].name, "example");

        let Item::Request(create) = &orders.items[1] else {
            panic!()
        };
        assert_eq!(create.spec.method, Method::Post);
        assert_eq!(
            create.spec.auth,
            Auth::Basic {
                username: "u".into(),
                password: "p".into()
            }
        );
        assert_eq!(create.spec.body, Body::Json("{\"qty\": 1}".into()));

        let Item::Request(upload) = &orders.items[2] else {
            panic!()
        };
        assert_eq!(upload.spec.auth, Auth::None);
        assert_eq!(
            upload.spec.body,
            Body::Multipart(vec![
                FormField::text("note", "hi"),
                FormField::file("file", "/tmp/a")
            ])
        );

        assert_eq!(
            r.collection.variables,
            vec![EnvVar::new("base_url", "https://api.shop.test")]
        );

        let text: Vec<String> = r
            .notes
            .iter()
            .map(|n| format!("{}: {}", n.location, n.message))
            .collect();
        let has = |needle: &str| text.iter().any(|t| t.contains(needle));
        assert!(has(": pre-request script not imported"), "{text:#?}");
        assert!(
            has("Orders / Create order: test script not imported"),
            "{text:#?}"
        );
        let Item::Request(list) = &orders.items[0] else {
            panic!()
        };
        assert_eq!(list.spec.url, "{{base_url}}/orders?page=1");
        assert_eq!(
            list.spec.query,
            vec![KeyValue {
                name: "debug".into(),
                value: "1".into(),
                enabled: false
            }]
        );
        assert!(
            has("Orders / Upload: OAuth 2.0 grant \"authorization_code\" is not supported yet"),
            "{text:#?}"
        );
        assert!(!has("path variables"), "{text:#?}");
        assert_eq!(upload.spec.path_vars, vec![KeyValue::new("id", "1")]);
        assert!(has("collection variable(s) imported;"), "{text:#?}");
    }

    /// Shaped like real ERP interface collections: OAuth 2.0 password grant on
    /// the collection, a login request with a password in its form body,
    /// documentation, many examples, a binary upload, empty collection scripts.
    const ERP: &str = r##"{
      "info": {"name": "ERP interface", "description": "# Interface\nSee **POST[]**.",
               "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "auth": {"type": "oauth2", "oauth2": [
        {"key": "clientId", "value": "interface.app", "type": "string"},
        {"key": "password", "value": "{{password}}", "type": "string"},
        {"key": "username", "value": "{{username}}", "type": "string"},
        {"key": "accessTokenUrl", "value": "{{baseUrl}}/auth/v1/login/", "type": "string"},
        {"key": "grant_type", "value": "password_credentials", "type": "string"},
        {"key": "addTokenTo", "value": "header", "type": "string"}]},
      "event": [{"listen": "prerequest", "script": {"type": "text/javascript", "exec": [""]}},
                {"listen": "test", "script": {"type": "text/javascript", "exec": [""]}}],
      "variable": [{"key": "baseUrl", "value": "https://erp.example.test"},
                   {"key": "username", "value": "api-user", "type": "string"},
                   {"key": "password", "value": "not-a-real-password", "type": "string"}],
      "item": [
        {"name": "auth", "description": "Login endpoints", "item": [
          {"name": "Get access token", "request": {
            "auth": {"type": "noauth"},
            "method": "POST", "header": [],
            "body": {"mode": "urlencoded", "urlencoded": [
              {"key": "grant_type", "value": "password"},
              {"key": "username", "value": "{{username}}"},
              {"key": "password", "value": "literal-login-password"}]},
            "url": {"raw": "{{baseUrl}}/auth/v1/login/", "host": ["{{baseUrl}}"], "path": ["auth", "v1", "login", ""]},
            "description": "Returns a token."},
           "response": [{"name": "Created", "status": "Created", "code": 201,
             "_postman_previewlanguage": "json",
             "header": [{"key": "Content-Type", "value": "application/json"},
                        {"key": "Set-Cookie", "value": "session=abc"}],
             "cookie": [], "body": "{\"access_token\": \"x\"}",
             "originalRequest": {"method": "POST", "header": [],
               "body": {"mode": "urlencoded", "urlencoded": [{"key": "password", "value": "literal-login-password"}]},
               "url": {"raw": "{{baseUrl}}/auth/v1/login/"}}}]}]},
        {"name": "items", "item": [
          {"name": "Upload image", "request": {"method": "POST", "header": [],
            "body": {"mode": "file", "file": {"src": "/C:/Users/someone/image.jpg"}},
            "url": {"raw": "{{baseUrl}}/items/:item/image/", "variable": [{"key": "item", "value": "4711"}]}},
           "response": []},
          {"name": "Get item", "request": {"method": "GET",
            "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "{{token}}", "type": "string"}]},
            "header": [{"key": "Accept", "value": "application/json"}],
            "url": {"raw": "{{baseUrl}}/items/:item", "variable": [{"key": "item", "value": "4711"}]}},
           "response": [{"name": "Not found", "code": 404, "status": "Not Found", "header": null, "body": null,
                         "originalRequest": {"method": "GET", "header": [], "url": {"raw": "{{baseUrl}}/items/0"}}}]}
        ]}
      ]
    }"##;

    #[test]
    fn erp_style_collection_imports_completely() {
        let r = import_collection(ERP).unwrap();
        let c = &r.collection;
        assert_eq!(c.description, "# Interface\nSee **POST[]**.");
        let Auth::OAuth2(o) = &c.auth else {
            panic!("{:?}", c.auth)
        };
        assert_eq!(o.grant, OAuth2Grant::Password);
        assert_eq!(o.token_url, "{{baseUrl}}/auth/v1/login/");
        assert_eq!(o.client_id, "interface.app");
        assert_eq!(o.username, "{{username}}");
        assert_eq!(o.client_authentication, ClientAuthentication::BasicHeader);
        assert_eq!(o.add_token_to, TokenPlacement::Header);

        let Item::Folder(auth) = &c.items[0] else {
            panic!()
        };
        assert_eq!(auth.description, "Login endpoints");
        assert_eq!(auth.auth, Auth::Inherit);
        let Item::Request(login) = &auth.items[0] else {
            panic!()
        };
        assert_eq!(login.spec.auth, Auth::None, "noauth is kept");
        assert_eq!(login.spec.description, "Returns a token.");
        assert_eq!(login.examples.len(), 1);
        let ex = &login.examples[0];
        assert_eq!((ex.status, ex.status_text.as_str()), (201, "Created"));
        assert_eq!(
            ex.headers,
            vec![KeyValue::new("Content-Type", "application/json")]
        );
        let ex_req = ex.request.as_ref().unwrap();
        assert_eq!(
            ex_req.body,
            Body::FormUrlEncoded(vec![KeyValue::new("password", "")]),
            "examples never keep credentials"
        );

        let Item::Folder(items) = &c.items[1] else {
            panic!()
        };
        let Item::Request(upload) = &items.items[0] else {
            panic!()
        };
        assert_eq!(
            upload.spec.body,
            Body::Binary("/C:/Users/someone/image.jpg".into())
        );
        assert_eq!(upload.spec.path_vars, vec![KeyValue::new("item", "4711")]);
        assert_eq!(c.effective_auth(&upload.id), Some(c.auth.clone()));
        let Item::Request(get) = &items.items[1] else {
            panic!()
        };
        assert!(matches!(get.spec.auth, Auth::Bearer { .. }));
        assert_eq!(get.examples[0].status, 404);
        assert_eq!(get.examples[0].body, "");

        let pw = c.variables.iter().find(|v| v.name == "password").unwrap();
        assert!(pw.secret, "credential-like variables become secret");
        assert!(
            !c.variables
                .iter()
                .find(|v| v.name == "username")
                .unwrap()
                .secret
        );

        let text: Vec<String> = r
            .notes
            .iter()
            .map(|n| format!("{}: {}", n.location, n.message))
            .collect();
        assert!(
            !text.iter().any(|t| t.contains("script")),
            "empty scripts are not reported: {text:#?}"
        );
        assert!(
            text.iter().any(|t| t.contains("marked secret")),
            "{text:#?}"
        );
        assert!(
            text.iter()
                .any(|t| t.contains("3 credential value(s) in saved examples")),
            "{text:#?}"
        );
        assert!(
            text.iter()
                .any(|t| t.contains("binary body reads the file")),
            "{text:#?}"
        );
        assert!(
            !text.iter().any(|t| t.contains("not imported")),
            "{text:#?}"
        );
    }

    #[test]
    fn erp_style_collection_round_trips() {
        let original = import_collection(ERP).unwrap().collection;
        let e = export_collection(&original);
        assert!(!e.json.contains("literal-login-password"));
        assert!(!e.json.contains("not-a-real-password"));
        let v: Value = serde_json::from_str(&e.json).unwrap();
        assert_eq!(v["auth"]["type"], "oauth2");
        assert_eq!(v["item"][0]["item"][0]["request"]["auth"]["type"], "noauth");
        assert!(
            v["item"][1]["item"][0]["request"].get("auth").is_none(),
            "inherit = no auth key"
        );
        assert_eq!(
            v["item"][1]["item"][0]["request"]["body"]["file"]["src"],
            "/C:/Users/someone/image.jpg"
        );
        assert_eq!(v["item"][0]["item"][0]["response"][0]["code"], 201);

        let back = import_collection(&e.json).unwrap().collection;
        assert_eq!(back.description, original.description);
        assert_eq!(back.auth, original.auth);
        let strip = |c: &Collection| {
            let mut out = Vec::new();
            c.for_each_request(|p, r| {
                let mut spec = r.spec.clone();
                take_secrets(&mut spec);
                out.push((p.join("/"), r.name.clone(), spec, r.examples.clone()));
            });
            out
        };
        assert_eq!(strip(&back), strip(&original));
        let Item::Folder(f) = &back.items[0] else {
            panic!()
        };
        assert_eq!(f.description, "Login endpoints");

        let small = export_collection_with(
            &original,
            ExportOptions {
                include_examples: false,
            },
        );
        assert!(!small.json.contains("\"response\""));

        let folder = export_folder(&original, &[1], ExportOptions::default()).unwrap();
        let fv: Value = serde_json::from_str(&folder.json).unwrap();
        assert_eq!(fv["info"]["name"], "items");
        assert_eq!(
            fv["auth"]["type"], "oauth2",
            "the inherited auth comes along"
        );
        assert_eq!(fv["item"].as_array().unwrap().len(), 2);
        assert!(export_folder(&original, &[1, 0], ExportOptions::default()).is_none());
    }

    #[test]
    fn oauth2_client_credentials_options_round_trip() {
        let mut c = Collection::new("CC");
        c.auth = Auth::OAuth2(OAuth2 {
            grant: OAuth2Grant::ClientCredentials,
            token_url: "https://id.test/token".into(),
            client_id: "app".into(),
            client_secret: "{{client_secret}}".into(),
            scope: "a b".into(),
            client_authentication: ClientAuthentication::Body,
            add_token_to: TokenPlacement::Query,
            header_prefix: "Token".into(),
            extra_params: vec![KeyValue::new("audience", "api")],
            ..OAuth2::default()
        });
        let mut folder = Folder::new("F");
        folder.auth = Auth::OAuth2(OAuth2 {
            client_secret: "literal".into(),
            ..OAuth2::default()
        });
        c.items = vec![Item::Folder(folder)];
        let e = export_collection(&c);
        assert!(!e.json.contains("literal"));
        assert!(
            e.notes
                .iter()
                .any(|n| n.location == "F" && n.message.contains("auth.client_secret"))
        );
        let back = import_collection(&e.json).unwrap().collection;
        assert_eq!(back.auth, c.auth);
        let Item::Folder(f) = &back.items[0] else {
            panic!()
        };
        let Auth::OAuth2(o) = &f.auth else { panic!() };
        assert_eq!(o.client_secret, "");
    }

    #[test]
    fn request_without_url_stays_empty() {
        let json = r#"{"info": {"name": "x"}, "item": [{"name": "Draft", "request": {"method": "GET", "header": []}}]}"#;
        let c = import_collection(json).unwrap().collection;
        let back = import_collection(&export_collection(&c).json)
            .unwrap()
            .collection;
        let Item::Request(r) = &back.items[0] else {
            panic!()
        };
        assert_eq!(r.spec.url, "");
    }

    #[test]
    fn rejects_non_collections() {
        assert!(matches!(
            import_collection("{}"),
            Err(PostmanError::NotACollection)
        ));
        assert!(matches!(
            import_collection("nope"),
            Err(PostmanError::Json(_))
        ));
        let v1 = r#"{"info": {"name": "x", "schema": "https://schema.getpostman.com/json/collection/v1.0.0/collection.json"}, "item": []}"#;
        assert!(matches!(
            import_collection(v1),
            Err(PostmanError::UnsupportedSchema(_))
        ));
    }

    #[test]
    fn url_from_parts_and_graphql() {
        let json = r#"{"info": {"name": "x"}, "item": [{"name": "q", "request": {
            "method": "POST",
            "url": {"protocol": "http", "host": ["localhost"], "port": "8080", "path": ["graphql"],
                    "query": [{"key": "a", "value": "1"}]},
            "body": {"mode": "graphql", "graphql": {"query": "{ me { id } }", "variables": "{\"x\": 1}"}}}}]}"#;
        let r = import_collection(json).unwrap();
        let Item::Request(q) = &r.collection.items[0] else {
            panic!()
        };
        assert_eq!(q.spec.url, "http://localhost:8080/graphql");
        assert_eq!(q.spec.query, vec![KeyValue::new("a", "1")]);
        let Body::Json(b) = &q.spec.body else {
            panic!()
        };
        let v: Value = serde_json::from_str(b).unwrap();
        assert_eq!(v["query"], "{ me { id } }");
        assert_eq!(v["variables"]["x"], 1);
    }

    #[test]
    fn migration_keeps_graphql_templates_and_part_types() {
        let collection = import_collection(r#"{
            "info":{"name":"Migration"},
            "item":[
                {"name":"GraphQL","request":{"method":"POST","url":"https://example.test/graphql","body":{
                    "mode":"graphql","graphql":{"query":"query { item { id } }","variables":"{\"id\":{{itemId}}}"}
                }}},
                {"name":"Multipart","request":{"method":"POST","url":"https://example.test/upload","body":{
                    "mode":"formdata","formdata":[
                        {"type":"text","key":"metadata","value":"{}","contentType":"application/json"},
                        {"type":"file","key":"attachment","src":["report.txt","summary.txt"],"contentType":"text/csv"}
                    ]
                }}}
            ]
        }"#).unwrap().collection;
        let Item::Request(graphql) = &collection.items[0] else {
            panic!()
        };
        let mut variables = crate::Variables::new();
        variables.set("itemId", "7");
        let body = crate::resolve(&graphql.spec, &variables).unwrap().body;
        let crate::ResolvedBody::Bytes { content, .. } = body else {
            panic!()
        };
        let result: Value = serde_json::from_slice(&content).unwrap();
        assert_eq!(result["variables"]["id"], 7);

        let exported = export_collection(&collection);
        let round_trip = import_collection(&exported.json).unwrap().collection;
        let Item::Request(request) = &round_trip.items[1] else {
            panic!()
        };
        let Body::Multipart(parts) = &request.spec.body else {
            panic!()
        };
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].content_type, "application/json");
        assert_eq!(parts[1].content_type, "text/csv");
        assert_eq!(parts[2].content_type, "text/csv");
    }

    #[test]
    fn legacy_exports_mask_json_examples_and_environment_credentials() {
        let mut collection = Collection::new("Login");
        let mut request = SavedRequest::new(
            "Login",
            RequestSpec::new(Method::Post, "https://example.test"),
        );
        request.examples.push(Example {
            name: "Response".into(),
            headers: vec![KeyValue::new("Set-Cookie", "session=fixture-session")],
            status: 200,
            status_text: String::new(),
            body: r#"{"data":[{"accessToken":"fixture-token","key":"metadata"}]}"#.into(),
            request: None,
        });
        collection.items.push(Item::Request(request));
        let result = export_collection(&collection);
        assert!(!result.json.contains("fixture-token"));
        assert!(!result.json.contains("fixture-session"));
        assert!(result.json.contains("metadata"));
        assert!(
            result
                .notes
                .iter()
                .any(|note| note.message.contains("2 credential value(s)"))
        );

        let mut environment = Environment::new("Legacy");
        environment
            .vars
            .push(EnvVar::new("clientSecret", "fixture-password"));
        assert!(
            !export_environment(&environment)
                .json
                .contains("fixture-password")
        );
    }

    #[test]
    fn environment() {
        let json = r#"{"name": "Staging", "values": [
            {"key": "base_url", "value": "https://staging.test", "enabled": true, "type": "default"},
            {"key": "token", "value": "s3cret", "enabled": true, "type": "secret"},
            {"key": "old", "value": "x", "enabled": false},
            {"key": "clientSecret", "value": "synthetic", "type": "default"}],
            "_postman_variable_scope": "environment"}"#;
        let env = import_environment(json).unwrap();
        assert_eq!(env.name, "Staging");
        assert_eq!(env.vars.len(), 4);
        assert!(env.vars[1].secret);
        assert!(!env.vars[2].enabled);
        assert!(env.vars[3].secret);
        assert!(matches!(
            import_environment("{}"),
            Err(PostmanError::NotAnEnvironment)
        ));
    }

    fn sample() -> Collection {
        let mut c = Collection::new("Round trip");
        let mut list = RequestSpec::new(Method::Get, "{{base_url}}/orders?page=1");
        list.query = vec![
            KeyValue::new("limit", "{{page_size}}"),
            KeyValue {
                name: "debug".into(),
                value: "1".into(),
                enabled: false,
            },
        ];
        list.headers = vec![
            KeyValue::new("Accept", "application/json"),
            KeyValue::new("X-Api-Key", "literal-header-secret"),
        ];
        list.auth = Auth::Bearer {
            token: "{{token}}".into(),
        };
        list.settings.verify_tls = false;
        list.settings.max_redirects = 3;
        let mut create = RequestSpec::new(Method::Post, "{{base_url}}/orders");
        create.auth = Auth::Basic {
            username: "u".into(),
            password: "literal-password".into(),
        };
        create.body = Body::Json("{\"qty\": 1}".into());
        create.settings.timeout = std::time::Duration::from_secs(5);
        let mut form = RequestSpec::new(Method::Custom("PURGE".into()), "https://x.test/f/:fid");
        form.path_vars = vec![KeyValue::new("fid", "7")];
        form.body = Body::FormUrlEncoded(vec![KeyValue::new("a", "1")]);
        form.auth = Auth::ApiKey {
            name: "key".into(),
            value: "{{api_key}}".into(),
            location: ApiKeyLocation::Query,
        };
        let req = |name: &str, spec| Item::Request(SavedRequest::new(name, spec));
        let mut orders = Folder::new("Orders");
        orders.items = vec![req("List", list), req("Create", create)];
        c.items = vec![Item::Folder(orders), req("Purge", form)];
        c.variables = vec![
            EnvVar::new("page_size", "20"),
            EnvVar::secret("partner_key", "collection-secret"),
        ];
        c
    }

    #[test]
    fn export_has_no_literal_secrets_and_reports_them() {
        let e = export_collection(&sample());
        for secret in [
            "literal-header-secret",
            "literal-password",
            "collection-secret",
        ] {
            assert!(!e.json.contains(secret), "{secret} leaked:\n{}", e.json);
        }
        assert!(e.json.contains("{{token}}"), "references are kept");
        let text: Vec<String> = e
            .notes
            .iter()
            .map(|n| format!("{}: {}", n.location, n.message))
            .collect();
        assert_eq!(
            text,
            vec![
                "Orders / List: secret value(s) left empty: header.x-api-key",
                "Orders / Create: secret value(s) left empty: auth.password",
                "Orders / Create: timeout (5000 ms) not exported: Postman has no per-request timeout",
                ": secret value(s) left empty: partner_key",
            ]
        );
    }

    #[test]
    fn export_then_import_round_trips() {
        let original = sample();
        let e = export_collection(&original);
        let v: Value = serde_json::from_str(&e.json).unwrap();
        assert_eq!(v["info"]["schema"], SCHEMA_V21);
        assert_eq!(
            v["item"][0]["item"][0]["request"]["url"]["raw"],
            "{{base_url}}/orders?page=1&limit={{page_size}}"
        );
        assert_eq!(
            v["item"][0]["item"][0]["request"]["url"]["query"]
                .as_array()
                .unwrap()
                .len(),
            3
        );

        let back = import_collection(&e.json).unwrap();
        let c = back.collection;
        assert_eq!(c.name, original.name);
        let Item::Folder(orders) = &c.items[0] else {
            panic!()
        };
        let Item::Request(list) = &orders.items[0] else {
            panic!()
        };
        // Enabled query params come back as part of the URL (as Postman shows them).
        assert_eq!(
            list.spec.url,
            "{{base_url}}/orders?page=1&limit={{page_size}}"
        );
        assert_eq!(list.spec.query.len(), 1);
        assert!(!list.spec.query[0].enabled);
        assert_eq!(list.spec.headers[1].value, "", "secret header left empty");
        assert_eq!(
            list.spec.auth,
            Auth::Bearer {
                token: "{{token}}".into()
            }
        );
        assert!(!list.spec.settings.verify_tls);
        assert_eq!(list.spec.settings.max_redirects, 3);

        let Item::Request(create) = &orders.items[1] else {
            panic!()
        };
        assert_eq!(create.spec.method, Method::Post);
        assert_eq!(create.spec.body, Body::Json("{\"qty\": 1}".into()));
        assert_eq!(
            create.spec.auth,
            Auth::Basic {
                username: "u".into(),
                password: String::new()
            }
        );

        let Item::Request(purge) = &c.items[1] else {
            panic!()
        };
        let Item::Request(orig_purge) = &original.items[1] else {
            panic!()
        };
        assert_eq!(
            purge.spec, orig_purge.spec,
            "requests without secrets survive unchanged"
        );

        assert_eq!(c.variables[0], EnvVar::new("page_size", "20"));
        assert!(c.variables[1].secret);
        assert_eq!(c.variables[1].value, "");
        assert!(
            back.notes
                .iter()
                .any(|n| n.message.contains("strictSSL: false")),
            "turning TLS verification off is reported on import"
        );
    }

    #[test]
    fn environment_export_round_trips_without_secrets() {
        let mut env = Environment::new("Staging");
        env.vars = vec![
            EnvVar::new("base_url", "https://staging.test"),
            EnvVar::secret("token", "s3cret"),
        ];
        env.vars.push(EnvVar {
            enabled: false,
            ..EnvVar::new("old", "x")
        });
        let e = export_environment(&env);
        assert!(!e.json.contains("s3cret"));
        assert_eq!(e.notes.len(), 1);
        assert_eq!(e.notes[0].location, "Staging");
        let back = import_environment(&e.json).unwrap();
        assert_eq!(back.name, "Staging");
        assert_eq!(back.vars[0], env.vars[0]);
        assert!(back.vars[1].secret && back.vars[1].value.is_empty());
        assert!(!back.vars[2].enabled);
    }
}
