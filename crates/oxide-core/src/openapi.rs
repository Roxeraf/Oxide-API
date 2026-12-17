//! OpenAPI 3 import and validation of documented JSON response structures.

use serde_json::Value;

use crate::{
    Body, KeyValue, Method, RequestSettings, RequestSpec,
    collection::{Collection, EnvVar, Item, SavedRequest},
    postman::{CollectionImport, ImportNote},
};

const METHODS: &[&str] = &[
    "get", "post", "put", "patch", "delete", "head", "options", "trace",
];

pub fn import(text: &str) -> Result<CollectionImport, String> {
    let root: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => serde_yaml::from_str(text).map_err(|error| error.to_string())?,
    };
    if !root["openapi"]
        .as_str()
        .is_some_and(|version| version.starts_with("3."))
    {
        return Err("Expected an OpenAPI 3 specification.".into());
    }
    let paths = root["paths"]
        .as_object()
        .ok_or("The specification has no paths.")?;
    let title = root["info"]["title"].as_str().unwrap_or("OpenAPI");
    let mut collection = Collection::new(title);
    collection.description = root["info"]["description"]
        .as_str()
        .unwrap_or_default()
        .into();
    let mut notes = Vec::new();
    if let Some(server) = server_url(&root) {
        collection.variables.push(EnvVar::new("base_url", server));
    } else {
        notes.push(note(title, "Set base_url before sending requests."));
    }

    for (route, path) in paths {
        let path = match dereference(&root, path) {
            Some(path) => path,
            None => {
                notes.push(note(
                    route,
                    "The path references a definition outside this file.",
                ));
                continue;
            }
        };
        for method in METHODS {
            let Some(operation) = path.get(method) else {
                continue;
            };
            let method = Method::parse(&method.to_ascii_uppercase()).expect("valid HTTP method");
            let label = operation["summary"]
                .as_str()
                .or(operation["operationId"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{method} {route}"));
            let server = server_url(operation).or_else(|| server_url(path));
            let base = server.as_deref().unwrap_or("{{base_url}}");
            let mut spec = RequestSpec::new(method, format!("{base}{}", ox_path(route)));
            spec.description = operation["description"].as_str().unwrap_or_default().into();
            let mut parameters = std::collections::BTreeMap::new();
            for node in [path, operation] {
                for parameter in node["parameters"].as_array().into_iter().flatten() {
                    let Some(parameter) = dereference(&root, parameter) else {
                        notes.push(note(
                            &label,
                            "A parameter reference could not be resolved locally.",
                        ));
                        continue;
                    };
                    if let (Some(location), Some(name)) =
                        (parameter["in"].as_str(), parameter["name"].as_str())
                    {
                        parameters.insert((location, name), parameter);
                    }
                }
            }
            for ((location, name), parameter) in parameters {
                let schema = dereference(&root, &parameter["schema"]);
                let value = parameter
                    .get("example")
                    .or_else(|| schema.and_then(|schema| schema.get("default")));
                let mut field = KeyValue::new(name, value.map(scalar).unwrap_or_default());
                match location {
                    "path" => spec.path_vars.push(field),
                    "query" | "header" => {
                        field.enabled = value.is_some() || parameter["required"] == true;
                        if location == "query" {
                            spec.query.push(field);
                        } else {
                            spec.headers.push(field);
                        }
                    }
                    _ => notes.push(note(
                        &label,
                        format!("Parameter {name} in {location} needs manual configuration."),
                    )),
                }
            }
            if let Some(body) = dereference(&root, &operation["requestBody"]) {
                let (json, schema) = json_content(&body["content"]);
                if let Some(example) = json.and_then(|json| json.get("example")).or_else(|| {
                    schema
                        .and_then(|schema| dereference(&root, schema))
                        .and_then(|schema| schema.get("example"))
                }) {
                    spec.body = Body::Json(
                        serde_json::to_string_pretty(example).map_err(|error| error.to_string())?,
                    );
                } else if body["required"] == true {
                    notes.push(note(
                        &label,
                        "This operation needs a request body. Add its payload before sending.",
                    ));
                }
            }
            let security = operation.get("security").or(root.get("security"));
            if security.and_then(Value::as_array).is_some_and(|schemes| {
                schemes
                    .iter()
                    .any(|entry| entry.as_object().is_some_and(|map| !map.is_empty()))
            }) {
                notes.push(note(
                    &label,
                    "Configure authentication for this operation or its collection.",
                ));
                spec.auth = crate::Auth::Inherit;
            }
            if let Some(responses) = operation["responses"].as_object() {
                for (status, response) in responses {
                    let Some(response) = dereference(&root, response) else {
                        notes.push(note(
                            &label,
                            "A response reference could not be resolved locally.",
                        ));
                        continue;
                    };
                    let (_, schema) = json_content(&response["content"]);
                    if let Some(schema) = schema {
                        let mut seen = Vec::new();
                        let mut budget = 8192;
                        match inline_schema(&root, schema, &mut seen, &mut budget) {
                            Some(schema) => { spec.settings.response_schemas.insert(status.to_ascii_uppercase(), schema.to_string()); }
                            None => notes.push(note(&label, format!("Response {status} uses a recursive, external, or oversized schema."))),
                        }
                    }
                }
            }
            collection
                .items
                .push(Item::Request(SavedRequest::new(label, spec)));
        }
    }
    if collection.items.is_empty() {
        return Err("The specification contains no supported HTTP operations.".into());
    }
    Ok(CollectionImport { collection, notes })
}

fn note(location: &str, message: impl Into<String>) -> ImportNote {
    ImportNote {
        location: location.to_string(),
        message: message.into(),
    }
}

fn server_url(node: &Value) -> Option<String> {
    let server = node["servers"].as_array()?.first()?;
    let mut url = server["url"].as_str()?.trim_end_matches('/').to_owned();
    if let Some(variables) = server["variables"].as_object() {
        for (name, value) in variables {
            if let Some(default) = value["default"].as_str() {
                url = url.replace(&format!("{{{name}}}"), default);
            }
        }
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        Some(url)
    } else {
        None
    }
}

fn ox_path(route: &str) -> String {
    route
        .split('/')
        .map(|segment| {
            if let Some(name) = segment
                .strip_prefix('{')
                .and_then(|value| value.strip_suffix('}'))
            {
                format!(":{name}")
            } else {
                segment.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn scalar(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn json_content(content: &Value) -> (Option<&Value>, Option<&Value>) {
    let json = content.get("application/json").or_else(|| {
        content
            .as_object()?
            .iter()
            .find(|(kind, _)| kind.ends_with("+json"))
            .map(|(_, value)| value)
    });
    (json, json.and_then(|json| json.get("schema")))
}

fn dereference<'a>(root: &'a Value, value: &'a Value) -> Option<&'a Value> {
    let mut current = value;
    for _ in 0..24 {
        let Some(reference) = current["$ref"].as_str() else {
            return Some(current);
        };
        current = root.pointer(reference.strip_prefix('#')?)?;
    }
    None
}

fn inline_schema(
    root: &Value,
    value: &Value,
    seen: &mut Vec<String>,
    budget: &mut usize,
) -> Option<Value> {
    *budget = budget.checked_sub(1)?;
    if let Some(reference) = value["$ref"].as_str() {
        if seen.len() >= 24 || seen.iter().any(|item| item == reference) {
            return None;
        }
        seen.push(reference.to_owned());
        let target = root.pointer(reference.strip_prefix('#')?)?;
        let resolved = inline_schema(root, target, seen, budget);
        seen.pop();
        return resolved;
    }
    match value {
        Value::Array(items) => Some(Value::Array(
            items
                .iter()
                .map(|item| inline_schema(root, item, seen, budget))
                .collect::<Option<_>>()?,
        )),
        Value::Object(map) => Some(Value::Object(
            map.iter()
                .map(|(key, item)| Some((key.clone(), inline_schema(root, item, seen, budget)?)))
                .collect::<Option<_>>()?,
        )),
        _ => Some(value.clone()),
    }
}

/// Returns schema diagnostics for the status-specific JSON shape (required fields,
/// properties, types, arrays, enums and allOf). Historical requests have no schema.
pub fn validate_response(
    settings: &RequestSettings,
    status: u16,
    body: &[u8],
) -> Option<Vec<String>> {
    let code = status.to_string();
    let class = format!("{}XX", status / 100);
    let schema = settings
        .response_schemas
        .get(&code)
        .or_else(|| settings.response_schemas.get(&class))
        .or_else(|| settings.response_schemas.get("DEFAULT"))?;
    let Ok(schema) = serde_json::from_str(schema) else {
        return Some(vec!["Invalid stored response schema.".into()]);
    };
    let Ok(value) = serde_json::from_slice(body) else {
        return Some(vec!["Expected a JSON response body.".into()]);
    };
    let mut notes = Vec::new();
    check(&schema, &value, "$", 0, &mut notes);
    Some(notes)
}

fn check(schema: &Value, value: &Value, path: &str, depth: u8, notes: &mut Vec<String>) {
    if depth >= 64 || notes.len() >= 60 {
        return;
    }
    if value.is_null() && schema["nullable"] == true {
        return;
    }
    let matches_type = |name| match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "number" => value.is_number(),
        "integer" => value.as_f64().is_some_and(|n| n.fract() == 0.),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "null" => value.is_null(),
        _ => true,
    };
    let ty = &schema["type"];
    let valid_type = ty
        .as_str()
        .map(matches_type)
        .or_else(|| {
            ty.as_array()
                .map(|args| args.iter().filter_map(Value::as_str).any(matches_type))
        })
        .unwrap_or(true);
    if !valid_type {
        notes.push(format!("{path}: expected {ty}."));
        return;
    }
    if schema["enum"]
        .as_array()
        .is_some_and(|values| !values.contains(value))
    {
        notes.push(format!("{path}: value is outside the documented enum."));
    }
    for required in schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if value.is_object() && value.get(required).is_none() {
            notes.push(format!("{path}/{required}: required field is missing."));
            if notes.len() >= 60 {
                return;
            }
        }
    }
    if let Some(properties) = schema["properties"].as_object() {
        for (name, shape) in properties {
            if let Some(value) = value.get(name) {
                check(shape, value, &format!("{path}/{name}"), depth + 1, notes);
            }
        }
    }
    if let Some(items) = value.as_array()
        && let Some(shape) = schema.get("items")
    {
        for (index, item) in items.iter().enumerate() {
            check(shape, item, &format!("{path}/{index}"), depth + 1, notes);
            if notes.len() >= 60 {
                break;
            }
        }
    }
    for shape in schema["allOf"].as_array().into_iter().flatten() {
        check(shape, value, path, depth + 1, notes);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn imports_yaml_and_checks_local_schema_refs() {
        let text = "
openapi: 3.1.0
info: { title: Orders }
servers: [{ url: 'https://api.example.test' }]
paths:
  /orders/{id}:
    get:
      summary: Get order
      responses:
        '200':
          content:
            application/json:
              schema: { '$ref': '#/components/schemas/Order' }
components:
  schemas:
    Order:
      type: object
      required: [id]
      properties:
        id: { type: integer }
";
        let imported = super::import(text).unwrap();
        let crate::collection::Item::Request(request) = &imported.collection.items[0] else {
            panic!()
        };
        assert_eq!(request.spec.url, "{{base_url}}/orders/:id");
        assert_eq!(
            super::validate_response(&request.spec.settings, 200, br#"{"id":2}"#),
            Some(vec![])
        );
        assert_eq!(
            super::validate_response(&request.spec.settings, 200, br#"{}"#)
                .unwrap()
                .len(),
            1
        );
        assert!(super::validate_response(&request.spec.settings, 400, br#"{}"#).is_none());
    }
}
