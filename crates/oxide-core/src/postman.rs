//! Postman Collection v2.1 and Postman environment import.
//!
//! Every Postman feature that is not carried over is listed in the import
//! report with the item it belongs to. Scripts are never executed; their
//! presence is reported.

use serde_json::Value;

use crate::collection::{Collection, EnvVar, Environment, Folder, Item, SavedRequest, new_id};
use crate::model::{ApiKeyLocation, Auth, Body, KeyValue, Method, RequestSpec};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportNote {
    /// Where the note applies, e.g. `Orders / Create order`. Empty for the collection itself.
    pub location: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct CollectionImport {
    pub collection: Collection,
    /// Collection-level variables, as an environment the user can activate.
    pub variables: Option<Environment>,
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
    let root_auth = root
        .get("auth")
        .map(|a| convert_auth(a, &root_path, &mut ctx));

    let mut collection = Collection::new(name.clone());
    collection.items = convert_items(items, &root_path, root_auth.as_ref(), &mut ctx);

    let variables = root
        .get("variable")
        .and_then(Value::as_array)
        .filter(|v| !v.is_empty())
        .map(|vars| {
            let mut env = Environment::new(format!("{name} (collection variables)"));
            for v in vars {
                let key = v.get("key").map(s).unwrap_or_default();
                if key.is_empty() {
                    continue;
                }
                let mut var = EnvVar::new(key, v.get("value").map(s).unwrap_or_default());
                var.enabled = !disabled(v);
                var.secret = v.get("type").and_then(Value::as_str) == Some("secret");
                env.vars.push(var);
            }
            ctx.note(
                &root_path,
                format!(
                    "{} collection variable(s) imported as environment \"{}\"",
                    env.vars.len(),
                    env.name
                ),
            );
            env
        });

    Ok(CollectionImport {
        collection,
        variables,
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
    if node
        .get("protocolProfileBehavior")
        .is_some_and(|p| p.as_object().is_some_and(|o| !o.is_empty()))
    {
        ctx.note(path, "protocolProfileBehavior settings not imported");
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
            let own_auth = item.get("auth").map(|a| convert_auth(a, &path, ctx));
            let auth = own_auth.as_ref().or(inherited_auth);
            out.push(Item::Folder(Folder {
                name,
                items: convert_items(children, &path, auth, ctx),
            }));
        } else if let Some(request) = item.get("request") {
            let spec = convert_request(request, &path, inherited_auth, ctx);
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
    let (url, query) = convert_url(req.get("url"), path, ctx);
    let mut spec = RequestSpec::new(method, url);
    spec.query = query;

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

fn convert_url(url: Option<&Value>, path: &[String], ctx: &mut Ctx) -> (String, Vec<KeyValue>) {
    match url {
        None => (String::new(), Vec::new()),
        Some(Value::String(raw)) => (raw.clone(), Vec::new()),
        Some(obj) => {
            let raw = obj.get("raw").map(s).unwrap_or_default();
            if let Some(vars) = obj
                .get("variable")
                .and_then(Value::as_array)
                .filter(|v| !v.is_empty())
            {
                let names: Vec<String> = vars.iter().filter_map(|v| v.get("key").map(s)).collect();
                ctx.note(
                    path,
                    format!(
                        "path variables ({}) not supported; URL kept with :name placeholders",
                        names.join(", ")
                    ),
                );
            }
            // Keep the query in the URL text when there is a raw URL: it is
            // exactly what the user saw. Disabled params are reported.
            let disabled_params: Vec<String> = obj
                .get("query")
                .and_then(Value::as_array)
                .map(|q| {
                    q.iter()
                        .filter(|p| disabled(p))
                        .filter_map(|p| p.get("key").map(s))
                        .collect()
                })
                .unwrap_or_default();
            if !disabled_params.is_empty() {
                ctx.note(
                    path,
                    format!(
                        "disabled query parameter(s) dropped: {}",
                        disabled_params.join(", ")
                    ),
                );
            }
            if !raw.is_empty() {
                return (raw, Vec::new());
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
                        .filter(|p| !disabled(p))
                        .map(|p| {
                            KeyValue::new(
                                p.get("key").map(s).unwrap_or_default(),
                                p.get("value").map(s).unwrap_or_default(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            (format!("{protocol}://{host}{port}/{p}"), query)
        }
    }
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

        let env = r.variables.unwrap();
        assert_eq!(
            env.vars,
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
        assert!(
            has("Orders / List orders: disabled query parameter(s) dropped: debug"),
            "{text:#?}"
        );
        assert!(has("Orders / Upload: auth type \"oauth2\""), "{text:#?}");
        assert!(has("Orders / Upload: file field \"file\""), "{text:#?}");
        assert!(has("Orders / Upload: path variables (id)"), "{text:#?}");
        assert!(has("collection variable(s) imported"), "{text:#?}");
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
}
