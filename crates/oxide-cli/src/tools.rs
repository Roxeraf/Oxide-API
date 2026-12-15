//! The tools an agent gets over MCP. Independent of the transport.

use std::sync::Arc;

use oxide_core::collection::{Collection, Folder, Item, SavedRequest};
use oxide_core::secrets::{put_auth_secret, put_secret, take_auth_secrets, take_secrets};
use oxide_core::{Auth, Body, Method, RequestSpec};
use serde_json::{Map, Value, json};

use crate::guard::{self, REDACTED, Redactor};
use crate::library::{Found, Library};
use crate::send::{Ctx, Overrides, SendResult, truncate};

/// A tool's answer: shown to the model as JSON text and as structured content.
pub struct ToolOutput {
    pub value: Value,
    pub is_error: bool,
}

impl ToolOutput {
    fn ok(value: Value) -> Self {
        Self {
            value,
            is_error: false,
        }
    }

    fn error(message: impl Into<String>) -> Self {
        Self {
            value: json!({ "error": message.into() }),
            is_error: true,
        }
    }
}

pub struct Tools {
    pub ctx: Arc<Ctx>,
    pub allow_edits: bool,
}

const DEFAULT_BODY_CHARS: usize = 20_000;
const MAX_BODY_CHARS: usize = 400_000;

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn overrides_properties() -> Map<String, Value> {
    let obj = |d: &str| json!({"type": "object", "additionalProperties": {"type": "string"}, "description": d});
    let mut m = Map::new();
    m.insert(
        "method".into(),
        json!({"type": "string", "description": "HTTP method, e.g. GET, POST."}),
    );
    m.insert(
        "url".into(),
        json!({"type": "string", "description": "URL; may use {{variables}} and :path variables."}),
    );
    m.insert(
        "variables".into(),
        obj("Extra or replaced {{variables}} for this send."),
    );
    m.insert(
        "path_variables".into(),
        obj("Values for :name segments in the URL."),
    );
    m.insert(
        "query".into(),
        obj("Query parameters to set (replacing ones with the same name)."),
    );
    m.insert(
        "headers".into(),
        obj("Headers to set (replacing ones with the same name)."),
    );
    m.insert("body".into(), json!({"description": "New body: a JSON value for JSON bodies, a string for text/XML, an object of fields for form bodies."}));
    m.insert("body_type".into(), json!({"type": "string", "enum": ["json", "text", "xml", "form", "none"], "description": "Default: keep the request's body type."}));
    m.insert(
        "timeout_ms".into(),
        json!({"type": "integer", "minimum": 100, "maximum": 300000}),
    );
    m
}

impl Tools {
    pub fn definitions(&self) -> Vec<Value> {
        let read =
            |title: &str| json!({"title": title, "readOnlyHint": true, "openWorldHint": false});
        let collection = json!({"type": "string", "description": "Collection name or id (case-insensitive; a unique part of the name is enough)."});
        let request = json!({"type": "string", "description": "Request id, path (\"Folder/Request name\") or a name unique in the collection."});
        let environment = json!({"type": "string", "description": "Environment name or id; \"none\" for no environment. Default: the environment selected in the Oxide API app."});
        let max_chars = json!({"type": "integer", "minimum": 100, "maximum": MAX_BODY_CHARS, "description": format!("Maximum characters of the response body returned (default {DEFAULT_BODY_CHARS}).")});

        let mut send_props = overrides_properties();
        send_props.insert("collection".into(), collection.clone());
        send_props.insert("request".into(), request.clone());
        send_props.insert("environment".into(), environment.clone());
        send_props.insert("max_body_chars".into(), max_chars.clone());

        let mut http_props = overrides_properties();
        http_props.insert("collection".into(), json!({"type": "string", "description": "Optional collection whose variables are used."}));
        http_props.insert("environment".into(), environment.clone());
        http_props.insert("max_body_chars".into(), max_chars);

        let mut tools = vec![
            json!({
                "name": "list_collections",
                "title": "List collections",
                "description": "Lists the user's API collections in Oxide API with request counts, auth and documentation excerpt. Start here.",
                "inputSchema": schema(json!({}), &[]),
                "annotations": read("List collections"),
            }),
            json!({
                "name": "list_requests",
                "title": "List requests",
                "description": "Lists the saved requests of a collection (id, folder path, method, URL template).",
                "inputSchema": schema(json!({
                    "collection": collection,
                    "filter": {"type": "string", "description": "Only requests whose path, method or URL contains this text."}
                }), &["collection"]),
                "annotations": read("List requests"),
            }),
            json!({
                "name": "get_request",
                "title": "Show a request",
                "description": "Shows a saved request: method, URL, path variables, query, headers, body, auth (secret values shown as ‹redacted›), documentation and saved example responses.",
                "inputSchema": schema(json!({"collection": collection, "request": request}), &["collection", "request"]),
                "annotations": read("Show a request"),
            }),
            json!({
                "name": "get_example",
                "title": "Show a saved example response",
                "description": "Shows one saved example response of a request (status, headers, body). Nothing is sent.",
                "inputSchema": schema(json!({
                    "collection": collection,
                    "request": request,
                    "example": {"type": "string", "description": "Example number (1 = first) or name."},
                    "max_body_chars": {"type": "integer", "minimum": 100, "maximum": MAX_BODY_CHARS}
                }), &["collection", "request", "example"]),
                "annotations": read("Show an example"),
            }),
            json!({
                "name": "list_environments",
                "title": "List environments",
                "description": "Lists environments with their variables (secret values are not shown) and which one the app has selected.",
                "inputSchema": schema(json!({}), &[]),
                "annotations": read("List environments"),
            }),
            json!({
                "name": "send_request",
                "title": "Send a saved request",
                "description": "Sends a saved request with the given environment and optional changes for this one send (nothing is saved). \
                    Auth (including OAuth 2.0 tokens) and secret variables are filled in by Oxide API; you never see them. \
                    Returns status, headers, timing and the (redacted, possibly shortened) body, or why it failed. \
                    Requests that change data against production environments are refused unless the user allowed it.",
                "inputSchema": schema(Value::Object(send_props), &["collection", "request"]),
                "annotations": {"title": "Send a saved request", "readOnlyHint": false, "destructiveHint": true, "openWorldHint": true},
            }),
            json!({
                "name": "send_http",
                "title": "Send an ad-hoc request",
                "description": "Sends a request that is not saved, e.g. to try an endpoint. {{variables}} come from the environment and optional collection. \
                    Credentials (auth, secret variables) are only sent to hosts the user's saved requests already use.",
                "inputSchema": schema(Value::Object(http_props), &["method", "url"]),
                "annotations": {"title": "Send an ad-hoc request", "readOnlyHint": false, "destructiveHint": true, "openWorldHint": true},
            }),
            json!({
                "name": "recent_history",
                "title": "Recent history",
                "description": "Recently sent requests (from the app, the CLI and agents) with status or error.",
                "inputSchema": schema(json!({
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200},
                    "filter": {"type": "string", "description": "Only entries whose URL or method contains this text."}
                }), &[]),
                "annotations": read("Recent history"),
            }),
        ];
        if self.allow_edits {
            let mut props = overrides_properties();
            props.remove("timeout_ms");
            props.remove("variables");
            props.insert("collection".into(), collection);
            props.insert("request".into(), json!({"type": "string", "description": "Existing request to update (id or path). Omit to create a new request."}));
            props.insert("folder".into(), json!({"type": "string", "description": "For a new request: folder path (\"Orders/Returns\"), created if missing. Default: collection root."}));
            props.insert("name".into(), json!({"type": "string", "description": "Name of a new request, or a new name for an existing one."}));
            props.insert(
                "description".into(),
                json!({"type": "string", "description": "Documentation (Markdown)."}),
            );
            tools.push(json!({
                "name": "save_request",
                "title": "Create or update a saved request",
                "description": "Creates a request in a collection or changes a saved one (method, URL, query, headers, body, documentation). \
                    New requests inherit the collection's auth. Auth settings and secrets cannot be changed here.",
                "inputSchema": schema(Value::Object(props), &["collection"]),
                "annotations": {"title": "Save a request", "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false},
            }));
        }
        tools
    }

    pub async fn call(&self, name: &str, args: Value) -> Option<ToolOutput> {
        let args = match args {
            Value::Object(m) => m,
            Value::Null => Map::new(),
            _ => return Some(ToolOutput::error("arguments must be an object")),
        };
        let out = match name {
            "list_collections" => Ok(self.list_collections()),
            "list_requests" => self.list_requests(&args),
            "get_request" => self.get_request(&args),
            "get_example" => self.get_example(&args),
            "list_environments" => Ok(self.list_environments()),
            "send_request" => self.send_request(args).await,
            "send_http" => self.send_http(args).await,
            "recent_history" => self.recent_history(&args),
            "save_request" if self.allow_edits => self.save_request(args),
            _ => return None,
        };
        Some(out.unwrap_or_else(ToolOutput::error))
    }

    /// Redacts the collection's credentials and the default environment's secrets.
    fn redactor_for(&self, c: &Collection) -> Redactor {
        let env = self.ctx.lib.environment(None).ok().flatten();
        let vars = Library::variables(Some(c), env.as_ref());
        Redactor::new(&vars, Some(c), self.ctx.tokens.secret_values())
    }

    fn list_collections(&self) -> ToolOutput {
        let items: Vec<Value> = self
            .ctx
            .lib
            .collections()
            .iter()
            .map(|c| {
                let mut d = c.description.clone();
                let cut = truncate(&mut d, 300);
                json!({
                    "id": c.id,
                    "name": c.name,
                    "requests": c.request_count(),
                    "auth": match &c.auth { Auth::None | Auth::Inherit => "none".into(), a => a.label().to_string() },
                    "variables": c.variables.iter().map(|v| v.name.clone()).collect::<Vec<_>>(),
                    "looks_like_production": guard::is_production(&c.name),
                    "description": if cut { format!("{d}…") } else { d },
                })
            })
            .collect();
        ToolOutput::ok(json!({ "collections": items }))
    }

    fn list_requests(&self, args: &Map<String, Value>) -> Result<ToolOutput, String> {
        let c = self.ctx.lib.collection(str_arg(args, "collection")?)?;
        let filter = args
            .get("filter")
            .and_then(Value::as_str)
            .map(str::to_lowercase);
        let requests: Vec<Value> = Library::requests(&c)
            .into_iter()
            .filter(|(path, r)| {
                filter.as_ref().is_none_or(|f| {
                    format!("{path} {} {}", r.spec.method.as_str(), r.spec.url)
                        .to_lowercase()
                        .contains(f)
                })
            })
            .map(|(path, r)| {
                json!({"id": r.id, "path": path, "method": r.spec.method.as_str(), "url": r.spec.url})
            })
            .collect();
        Ok(ToolOutput::ok(json!({
            "collection": c.name,
            "count": requests.len(),
            "requests": requests,
        })))
    }

    fn get_request(&self, args: &Map<String, Value>) -> Result<ToolOutput, String> {
        let found = self
            .ctx
            .lib
            .request(str_arg(args, "collection")?, str_arg(args, "request")?)?;
        let mut v = describe(&found);
        self.redactor_for(&found.collection).json_strings(&mut v);
        Ok(ToolOutput::ok(v))
    }

    fn get_example(&self, args: &Map<String, Value>) -> Result<ToolOutput, String> {
        let found = self
            .ctx
            .lib
            .request(str_arg(args, "collection")?, str_arg(args, "request")?)?;
        let q = match args.get("example") {
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::String(s)) => s.trim().to_string(),
            _ => return Err("example (number or name) is required".into()),
        };
        let examples = &found.request.examples;
        let ex = q
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| examples.get(i))
            .or_else(|| examples.iter().find(|e| e.name.eq_ignore_ascii_case(&q)))
            .ok_or_else(|| {
                format!(
                    "No example \"{q}\". The request has {} example(s): {}",
                    examples.len(),
                    examples
                        .iter()
                        .enumerate()
                        .map(|(i, e)| format!("{} = {}", i + 1, e.name))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
        let max = max_chars(args);
        let r = self.redactor_for(&found.collection);
        let mut body = match serde_json::from_str::<Value>(&ex.body) {
            Ok(mut v) => {
                r.json(&mut v);
                serde_json::to_string_pretty(&v).unwrap_or_default()
            }
            Err(_) => r.text(&ex.body),
        };
        let cut = truncate(&mut body, max);
        Ok(ToolOutput::ok(json!({
            "request": found.display_path,
            "name": ex.name,
            "status": ex.status,
            "status_text": ex.status_text,
            "headers": ex.headers.iter().map(|h| (h.name.clone(), r.header(&h.name, &h.value))).collect::<Vec<_>>(),
            "body": body,
            "body_truncated": cut,
        })))
    }

    fn list_environments(&self) -> ToolOutput {
        let lib = &self.ctx.lib;
        let envs: Vec<Value> = lib
            .environments
            .iter()
            .map(|e| {
                json!({
                    "id": e.id,
                    "name": e.name,
                    "selected_in_app": lib.default_environment.as_deref() == Some(e.id.as_str()),
                    "looks_like_production": guard::is_production(&e.name),
                    "variables": e.vars.iter().map(|v| json!({
                        "name": v.name,
                        "value": if v.secret { REDACTED.to_string() } else { v.value.clone() },
                        "secret": v.secret,
                        "enabled": v.enabled,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        ToolOutput::ok(json!({ "environments": envs }))
    }

    async fn send_request(&self, mut args: Map<String, Value>) -> Result<ToolOutput, String> {
        let collection = take_str(&mut args, "collection")?.ok_or("collection is required")?;
        let request = take_str(&mut args, "request")?.ok_or("request is required")?;
        let environment = take_str(&mut args, "environment")?;
        let max = max_chars(&args);
        args.remove("max_body_chars");
        let overrides: Overrides = serde_json::from_value(Value::Object(args))
            .map_err(|e| format!("invalid arguments: {e}"))?;
        let p =
            self.ctx
                .prepare_saved(&collection, &request, environment.as_deref(), &overrides)?;
        Ok(send_output(self.ctx.send(p, max).await?))
    }

    async fn send_http(&self, mut args: Map<String, Value>) -> Result<ToolOutput, String> {
        let method = take_str(&mut args, "method")?.ok_or("method is required")?;
        let url = take_str(&mut args, "url")?.ok_or("url is required")?;
        let collection = take_str(&mut args, "collection")?;
        let environment = take_str(&mut args, "environment")?;
        let max = max_chars(&args);
        args.remove("max_body_chars");
        let overrides: Overrides = serde_json::from_value(Value::Object(args))
            .map_err(|e| format!("invalid arguments: {e}"))?;
        let p = self.ctx.prepare_adhoc(
            &method,
            &url,
            collection.as_deref(),
            environment.as_deref(),
            &overrides,
        )?;
        Ok(send_output(self.ctx.send(p, max).await?))
    }

    fn recent_history(&self, args: &Map<String, Value>) -> Result<ToolOutput, String> {
        let Some(h) = &self.ctx.lib.history else {
            return Err("History is not available.".into());
        };
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 200) as u32;
        let filter = args.get("filter").and_then(Value::as_str);
        let entries = h.list(limit, filter).map_err(|e| e.to_string())?;
        let items: Vec<Value> = entries
            .iter()
            .map(|e| {
                let outcome = match &e.outcome {
                    oxide_storage::Outcome::Response {
                        status,
                        duration,
                        size,
                    } => json!({
                        "status": status, "time_ms": duration.as_millis() as u64, "size_bytes": size
                    }),
                    oxide_storage::Outcome::Failed { error, .. } => json!({ "error": error }),
                };
                json!({
                    "at_unix_ms": e.at_ms,
                    "method": e.spec.method.as_str(),
                    "url": e.spec.url,
                    "environment": e.environment,
                    "saved_request_id": e.collection_request_id,
                    "outcome": outcome,
                })
            })
            .collect();
        Ok(ToolOutput::ok(json!({ "entries": items })))
    }

    fn save_request(&self, mut args: Map<String, Value>) -> Result<ToolOutput, String> {
        let collection = take_str(&mut args, "collection")?.ok_or("collection is required")?;
        let request = take_str(&mut args, "request")?;
        let folder = take_str(&mut args, "folder")?;
        let name = take_str(&mut args, "name")?;
        let description = take_str(&mut args, "description")?;
        let overrides: Overrides = serde_json::from_value(Value::Object(args))
            .map_err(|e| format!("invalid arguments: {e}"))?;
        let lib = &self.ctx.lib;
        let (mut c, id, created) = match request {
            Some(q) => {
                let found = lib.request(&collection, &q)?;
                (found.collection, found.request.id, false)
            }
            None => {
                let name = name.clone().ok_or("name is required for a new request")?;
                if overrides.url.is_none() {
                    return Err("url is required for a new request".into());
                }
                let mut c = lib.collection(&collection)?;
                let mut spec = RequestSpec::new(Method::Get, "");
                spec.auth = Auth::Inherit;
                let r = SavedRequest::new(name, spec);
                let id = r.id.clone();
                folder_items(&mut c, folder.as_deref().unwrap_or("")).push(Item::Request(r));
                (c, id, true)
            }
        };
        let r = c.request_mut(&id).ok_or("internal: request vanished")?;
        if let Some(n) = name {
            r.name = n;
        }
        if let Some(d) = description {
            r.spec.description = d;
        }
        overrides.apply(&mut r.spec)?;
        let mut notes = lib.save_collection(c)?;
        notes.push(
            "If the Oxide API app is open, restart it to see this change; saving the same collection in the app \
             before that would overwrite it."
                .into(),
        );
        let found = lib.request(&collection, &id)?;
        let mut described = describe(&found);
        self.redactor_for(&found.collection)
            .json_strings(&mut described);
        Ok(ToolOutput::ok(json!({
            "saved": if created { "created" } else { "updated" },
            "request": described,
            "notes": notes,
        })))
    }
}

fn send_output(result: SendResult) -> ToolOutput {
    let is_error = matches!(result, SendResult::Failed(_));
    ToolOutput {
        value: serde_json::to_value(&result).unwrap_or(Value::Null),
        is_error,
    }
}

fn str_arg<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{key} is required"))
}

fn take_str(args: &mut Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match args.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn max_chars(args: &Map<String, Value>) -> usize {
    args.get("max_body_chars")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(100, MAX_BODY_CHARS))
        .unwrap_or(DEFAULT_BODY_CHARS)
}

/// The items of the folder at `path` ("A/B"), creating folders as needed.
fn folder_items<'a>(c: &'a mut Collection, path: &str) -> &'a mut Vec<Item> {
    let mut items = &mut c.items;
    for name in path.split('/').map(str::trim).filter(|n| !n.is_empty()) {
        let ix = match items
            .iter()
            .position(|i| matches!(i, Item::Folder(f) if f.name.eq_ignore_ascii_case(name)))
        {
            Some(ix) => ix,
            None => {
                items.push(Item::Folder(Folder::new(name)));
                items.len() - 1
            }
        };
        let Item::Folder(f) = &mut items[ix] else {
            unreachable!()
        };
        items = &mut f.items;
    }
    items
}

/// A request as an agent sees it: secret values replaced by ‹redacted›.
pub fn describe(found: &Found) -> Value {
    let mut spec = found.request.spec.clone();
    for (slot, _) in take_secrets(&mut spec) {
        put_secret(&mut spec, &slot, REDACTED.into());
    }
    let mut auth = found.effective_auth();
    for (slot, _) in take_auth_secrets(&mut auth) {
        put_auth_secret(&mut auth, &slot, REDACTED.into());
    }
    let kv = |list: &[oxide_core::KeyValue]| -> Vec<Value> {
        list.iter()
            .map(|k| json!({"name": k.name, "value": k.value, "enabled": k.enabled}))
            .collect()
    };
    let body = match &spec.body {
        Body::None => json!(null),
        Body::Json(t) => json!({"type": "json", "content": t}),
        Body::Xml(t) => json!({"type": "xml", "content": t}),
        Body::Text(t) => json!({"type": "text", "content": t}),
        Body::FormUrlEncoded(f) => json!({"type": "form", "fields": kv(f)}),
        Body::Multipart(f) => json!({"type": "multipart", "fields": f.iter().map(|x| json!({
            "name": x.name, "value": x.value, "file": x.file, "enabled": x.enabled
        })).collect::<Vec<_>>()}),
        Body::Binary(path) => json!({"type": "file", "path": path}),
    };
    json!({
        "id": found.request.id,
        "collection": found.collection.name,
        "path": found.display_path,
        "name": found.request.name,
        "method": spec.method.as_str(),
        "url": spec.url,
        "path_variables": kv(&spec.path_vars),
        "query": kv(&spec.query),
        "headers": kv(&spec.headers),
        "body": body,
        "auth": {
            "type": auth.label(),
            "from": found.auth_source(),
            "settings": serde_json::to_value(&auth).unwrap_or(Value::Null),
        },
        "settings": {
            "timeout_ms": spec.settings.timeout.as_millis() as u64,
            "follow_redirects": spec.settings.follow_redirects,
            "verify_tls": spec.settings.verify_tls,
        },
        "documentation": spec.description,
        "examples": found.request.examples.iter().enumerate().map(|(i, e)| json!({
            "number": i + 1, "name": e.name, "status": e.status
        })).collect::<Vec<_>>(),
    })
}
