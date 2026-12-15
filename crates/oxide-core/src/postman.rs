//! Postman Collection v2.1 and Postman environment import and export.
//!
//! Every Postman feature that is not carried over is listed in the import
//! report with the item it belongs to. Scripts are never executed; their
//! presence is reported. Exports never contain credentials: literal secrets
//! are left empty and listed in the export report.

use serde_json::{Map, Value, json};

use crate::collection::{Collection, EnvVar, Environment, Folder, Item, SavedRequest, new_id};
use crate::model::{ApiKeyLocation, Auth, Body, KeyValue, Method, RequestSettings, RequestSpec};
use crate::secrets::take_secrets;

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
    let root_auth = root
        .get("auth")
        .map(|a| convert_auth(a, &root_path, &mut ctx));

    let mut collection = Collection::new(name.clone());
    collection.items = convert_items(items, &root_path, root_auth.as_ref(), &mut ctx);

    if let Some(vars) = root.get("variable").and_then(Value::as_array) {
        for v in vars {
            let key = v.get("key").map(s).unwrap_or_default();
            if key.is_empty() {
                continue;
            }
            let mut var = EnvVar::new(key, v.get("value").map(s).unwrap_or_default());
            var.enabled = !disabled(v);
            var.secret = v.get("type").and_then(Value::as_str) == Some("secret");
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

fn convert_items(
    items: &[Value],
    parent: &[String],
    inherited_auth: Option<&Auth>,
    ctx: &mut Ctx,
) -> Vec<Item> {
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
            let own_auth = item.get("auth").map(|a| convert_auth(a, &path, ctx));
            let auth = own_auth.as_ref().or(inherited_auth);
            out.push(Item::Folder(Folder {
                name,
                items: convert_items(children, &path, auth, ctx),
            }));
        } else if let Some(request) = item.get("request") {
            let mut spec = convert_request(request, &path, inherited_auth, ctx);
            apply_behavior(item, &mut spec.settings, &path, ctx);
            if let Some(n) = item
                .get("response")
                .and_then(Value::as_array)
                .map(Vec::len)
                .filter(|n| *n > 0)
            {
                ctx.note(&path, format!("{n} saved example response(s) not imported"));
            }
            out.push(Item::Request(SavedRequest {
                id: new_id(),
                name,
                spec,
            }));
        } else {
            ctx.note(&path, "item without request or children skipped");
        }
    }
    out
}

fn convert_request(
    req: &Value,
    path: &[String],
    inherited_auth: Option<&Auth>,
    ctx: &mut Ctx,
) -> RequestSpec {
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

    spec.auth = match req.get("auth") {
        Some(a) => convert_auth(a, path, ctx),
        None => inherited_auth.cloned().unwrap_or_default(),
    };
    if req.get("auth").is_none() && inherited_auth.is_some_and(|a| *a != Auth::None) {
        ctx.note(
            path,
            "auth inherited from parent was copied into the request",
        );
    }

    if let Some(body) = req.get("body") {
        spec.body = convert_body(body, &spec.headers, path, ctx);
    }
    if req
        .get("description")
        .is_some_and(|d| !s(d).trim().is_empty())
    {
        ctx.note(path, "description not imported");
    }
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
        other => {
            ctx.note(
                path,
                format!(
                    "auth type \"{other}\" is not supported yet; request imported without auth"
                ),
            );
            Auth::None
        }
    }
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
    let kvs = |key: &str, ctx: &mut Ctx| -> Vec<KeyValue> {
        body.get(key)
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|e| {
                        let name = e.get("key").map(s).unwrap_or_default();
                        if e.get("type").and_then(Value::as_str) == Some("file") {
                            ctx.note(path, format!("file field \"{name}\" not imported (file parts are not supported yet)"));
                            return None;
                        }
                        let mut kv = KeyValue::new(name, e.get("value").map(s).unwrap_or_default());
                        kv.enabled = !disabled(e);
                        Some(kv)
                    })
                    .collect()
            })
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
        "urlencoded" => Body::FormUrlEncoded(kvs("urlencoded", ctx)),
        "formdata" => Body::Multipart(kvs("formdata", ctx)),
        "graphql" => {
            let gql = body.get("graphql");
            let query = gql.and_then(|g| g.get("query")).map(s).unwrap_or_default();
            let variables = gql
                .and_then(|g| g.get("variables"))
                .map(s)
                .filter(|v| !v.trim().is_empty())
                .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                .unwrap_or(Value::Object(Default::default()));
            ctx.note(
                path,
                "GraphQL body converted to a JSON body ({\"query\", \"variables\"})",
            );
            Body::Json(serde_json::json!({"query": query, "variables": variables}).to_string())
        }
        "file" => {
            ctx.note(path, "binary file body not imported");
            Body::None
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
        var.secret = v.get("type").and_then(Value::as_str) == Some("secret");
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

/// Exports a collection as Postman Collection v2.1 JSON.
///
/// Literal secrets (auth values, sensitive headers and query parameters, secret
/// collection variables) are exported empty and reported; `{{variable}}`
/// references are kept.
pub fn export_collection(collection: &Collection) -> Export {
    let mut ctx = Ctx { notes: Vec::new() };
    let root_path: Vec<String> = Vec::new();
    let items = export_items(&collection.items, &root_path, &mut ctx);
    let mut root = Map::new();
    root.insert(
        "info".into(),
        json!({"_postman_id": collection.id, "name": collection.name, "schema": SCHEMA_V21}),
    );
    root.insert("item".into(), Value::Array(items));
    if !collection.variables.is_empty() {
        let vars = export_vars(&collection.variables, &root_path, &mut ctx, false);
        root.insert("variable".into(), Value::Array(vars));
    }
    Export {
        json: to_pretty(&Value::Object(root)),
        notes: ctx.notes,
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
            let value = if v.secret && !v.value.is_empty() {
                removed.push(v.name.clone());
                String::new()
            } else {
                v.value.clone()
            };
            let ty = if v.secret { "secret" } else { "default" };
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

fn export_items(items: &[Item], parent: &[String], ctx: &mut Ctx) -> Vec<Value> {
    items
        .iter()
        .map(|item| {
            let mut path = parent.to_vec();
            path.push(item.name().to_string());
            match item {
                Item::Folder(f) => {
                    json!({"name": f.name, "item": export_items(&f.items, &path, ctx)})
                }
                Item::Request(r) => export_request(r, &path, ctx),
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

fn export_request(r: &SavedRequest, path: &[String], ctx: &mut Ctx) -> Value {
    let mut spec = r.spec.clone();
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
    if let Some(auth) = export_auth(&spec.auth) {
        req.insert("auth".into(), auth);
    }
    if let Some(body) = export_body(&spec.body) {
        req.insert("body".into(), body);
    }
    req.insert("url".into(), url);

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
    item.insert("request".into(), Value::Object(req));
    Value::Object(item)
}

fn export_auth(auth: &Auth) -> Option<Value> {
    let entry = |k: &str, v: &str| json!({"key": k, "value": v, "type": "string"});
    match auth {
        Auth::None => None,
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
        Body::Multipart(list) => {
            Some(json!({"mode": "formdata", "formdata": kv_entries(list, true)}))
        }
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
        // Inherited collection auth.
        assert_eq!(
            list.spec.auth,
            Auth::Bearer {
                token: "{{token}}".into()
            }
        );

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
            Body::Multipart(vec![KeyValue::new("note", "hi")])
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
        assert!(has("Orders / List orders: 1 saved example"), "{text:#?}");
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
        assert!(has("Orders / Upload: auth type \"oauth2\""), "{text:#?}");
        assert!(has("Orders / Upload: file field \"file\""), "{text:#?}");
        assert!(!has("path variables"), "{text:#?}");
        assert_eq!(upload.spec.path_vars, vec![KeyValue::new("id", "1")]);
        assert!(has("collection variable(s) imported;"), "{text:#?}");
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
    fn environment() {
        let json = r#"{"name": "Staging", "values": [
            {"key": "base_url", "value": "https://staging.test", "enabled": true, "type": "default"},
            {"key": "token", "value": "s3cret", "enabled": true, "type": "secret"},
            {"key": "old", "value": "x", "enabled": false}],
            "_postman_variable_scope": "environment"}"#;
        let env = import_environment(json).unwrap();
        assert_eq!(env.name, "Staging");
        assert_eq!(env.vars.len(), 3);
        assert!(env.vars[1].secret);
        assert!(!env.vars[2].enabled);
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
        let req = |name: &str, spec| {
            Item::Request(SavedRequest {
                id: new_id(),
                name: name.into(),
                spec,
            })
        };
        c.items = vec![
            Item::Folder(Folder {
                name: "Orders".into(),
                items: vec![req("List", list), req("Create", create)],
            }),
            req("Purge", form),
        ];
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
