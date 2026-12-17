//! Collections, folders, saved requests and environments (plain data).
//!
//! Persistence lives in `oxide-storage`; this module only defines the shapes
//! and operations that do not need I/O.

use serde::{Deserialize, Serialize};

use crate::model::{Auth, KeyValue, RequestSpec};
use crate::vars::Variables;

/// A new random identifier (UUID v4, lowercase hyphenated).
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedRequest {
    /// Stable identity, independent of name and location (used for secrets).
    pub id: String,
    pub name: String,
    pub spec: RequestSpec,
    /// Saved example responses (Postman "examples"), for documentation.
    pub examples: Vec<Example>,
}

impl SavedRequest {
    pub fn new(name: impl Into<String>, spec: RequestSpec) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            spec,
            examples: Vec::new(),
        }
    }
}

/// A saved response: what the API answered at some point, kept as documentation.
/// Known credential fields are redacted before examples are stored or exported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Example {
    pub name: String,
    /// HTTP status code; 0 if unknown.
    #[serde(default)]
    pub status: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// The request that produced it, if it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestSpec>,
}

impl Example {
    /// Removes recognized credentials from this shareable snapshot.
    pub fn redact_secrets(&mut self) -> usize {
        use crate::resolve::is_sensitive_header_name;
        use crate::secrets::{redact_example_json, take_secrets};

        let mut count = self.headers.len();
        self.headers
            .retain(|header| !is_sensitive_header_name(&header.name));
        count -= self.headers.len();
        count += redact_example_json(&mut self.body);
        if let Some(request) = &mut self.request {
            count += take_secrets(request).len();
            request.headers.retain(|header| {
                !header.value.is_empty() || !is_sensitive_header_name(&header.name)
            });
            if let crate::Body::Json(body) | crate::Body::Text(body) = &mut request.body {
                count += redact_example_json(body);
            }
        }
        count
    }

    /// The `Content-Type` header value, if any.
    pub fn content_type(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("content-type"))
            .map(|h| h.value.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    /// Stable identity (used for the credential-store entries of its auth).
    pub id: String,
    pub name: String,
    /// Auth for requests in this folder that inherit theirs.
    pub auth: Auth,
    /// Documentation (Markdown).
    pub description: String,
    pub items: Vec<Item>,
}

impl Folder {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            auth: Auth::Inherit,
            description: String::new(),
            items: Vec::new(),
        }
    }
}

// Most items are requests; boxing them would add an allocation per request
// to save a few bytes per folder.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Folder(Folder),
    Request(SavedRequest),
}

impl Item {
    pub fn name(&self) -> &str {
        match self {
            Item::Folder(f) => &f.name,
            Item::Request(r) => &r.name,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Collection {
    pub id: String,
    pub name: String,
    /// Auth for requests and folders that inherit theirs.
    pub auth: Auth,
    /// Documentation (Markdown).
    pub description: String,
    /// Variables that apply to every request in the collection. An active
    /// environment's variables take precedence over these.
    pub variables: Vec<EnvVar>,
    pub items: Vec<Item>,
}

impl Collection {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            auth: Auth::None,
            description: String::new(),
            variables: Vec::new(),
            items: Vec::new(),
        }
    }

    /// The auth a request inheriting from the folder at `folder_path` (indices
    /// from the root; empty for the collection itself) gets: the nearest
    /// folder auth that is not `Inherit`, else the collection's.
    pub fn inherited_auth(&self, folder_path: &[usize]) -> Auth {
        let mut auth = self.auth.or_inherited(&Auth::None);
        let mut items = &self.items;
        for ix in folder_path {
            match items.get(*ix) {
                Some(Item::Folder(f)) => {
                    auth = f.auth.or_inherited(&auth);
                    items = &f.items;
                }
                _ => break,
            }
        }
        auth
    }

    /// The auth the request with this id is sent with (`Inherit` resolved).
    pub fn effective_auth(&self, request_id: &str) -> Option<Auth> {
        let path = self.find_request(request_id)?;
        let Some(Item::Request(r)) = self.item(&path) else {
            return None;
        };
        let parent = self.inherited_auth(&path[..path.len() - 1]);
        Some(r.spec.auth.or_inherited(&parent))
    }

    /// The folder that provides auth to an inheriting request. An empty path
    /// identifies the collection itself.
    pub fn inherited_auth_source_path<'a>(&self, folder_path: &'a [usize]) -> &'a [usize] {
        let mut source = &folder_path[..0];
        let mut items = &self.items;
        for (depth, index) in folder_path.iter().enumerate() {
            match items.get(*index) {
                Some(Item::Folder(folder)) => {
                    if folder.auth != Auth::Inherit {
                        source = &folder_path[..=depth];
                    }
                    items = &folder.items;
                }
                _ => break,
            }
        }
        source
    }

    /// The display name of the collection or folder that provides inherited auth.
    pub fn inherited_auth_source(&self, folder_path: &[usize]) -> String {
        match self.item(self.inherited_auth_source_path(folder_path)) {
            Some(Item::Folder(folder)) => format!("folder \"{}\"", folder.name),
            _ => format!("collection \"{}\"", self.name),
        }
    }

    /// Visits every request with its folder path.
    pub fn for_each_request<'a>(&'a self, mut f: impl FnMut(&[&'a str], &'a SavedRequest)) {
        fn walk<'a>(
            items: &'a [Item],
            path: &mut Vec<&'a str>,
            f: &mut impl FnMut(&[&'a str], &'a SavedRequest),
        ) {
            for item in items {
                match item {
                    Item::Request(r) => f(path, r),
                    Item::Folder(folder) => {
                        path.push(&folder.name);
                        walk(&folder.items, path, f);
                        path.pop();
                    }
                }
            }
        }
        walk(&self.items, &mut Vec::new(), &mut f);
    }

    pub fn request_count(&self) -> usize {
        let mut n = 0;
        self.for_each_request(|_, _| n += 1);
        n
    }

    /// The item at `path` (indices from the collection root down).
    pub fn item(&self, path: &[usize]) -> Option<&Item> {
        let (last, parents) = path.split_last()?;
        self.children(parents)?.get(*last)
    }

    pub fn item_mut(&mut self, path: &[usize]) -> Option<&mut Item> {
        let (last, parents) = path.split_last()?;
        self.children_mut(parents)?.get_mut(*last)
    }

    /// The child list of the folder at `path`; the empty path is the root.
    pub fn children(&self, path: &[usize]) -> Option<&Vec<Item>> {
        let mut items = &self.items;
        for ix in path {
            match items.get(*ix)? {
                Item::Folder(f) => items = &f.items,
                Item::Request(_) => return None,
            }
        }
        Some(items)
    }

    pub fn children_mut(&mut self, path: &[usize]) -> Option<&mut Vec<Item>> {
        let mut items = &mut self.items;
        for ix in path {
            match items.get_mut(*ix)? {
                Item::Folder(f) => items = &mut f.items,
                Item::Request(_) => return None,
            }
        }
        Some(items)
    }

    pub fn remove(&mut self, path: &[usize]) -> Option<Item> {
        let (last, parents) = path.split_last()?;
        let items = self.children_mut(parents)?;
        (*last < items.len()).then(|| items.remove(*last))
    }

    /// Path of the request with this id.
    pub fn find_request(&self, id: &str) -> Option<Vec<usize>> {
        fn walk(items: &[Item], id: &str, path: &mut Vec<usize>) -> bool {
            for (ix, item) in items.iter().enumerate() {
                path.push(ix);
                match item {
                    Item::Request(r) if r.id == id => return true,
                    Item::Folder(f) if walk(&f.items, id, path) => return true,
                    _ => {}
                }
                path.pop();
            }
            false
        }
        let mut path = Vec::new();
        walk(&self.items, id, &mut path).then_some(path)
    }

    pub fn request_mut(&mut self, id: &str) -> Option<&mut SavedRequest> {
        let path = self.find_request(id)?;
        match self.item_mut(&path)? {
            Item::Request(r) => Some(r),
            Item::Folder(_) => None,
        }
    }
}

impl Item {
    /// A deep copy with fresh request ids.
    pub fn duplicate(&self) -> Item {
        match self {
            Item::Request(r) => Item::Request(SavedRequest {
                id: new_id(),
                ..r.clone()
            }),
            Item::Folder(f) => Item::Folder(Folder {
                id: new_id(),
                name: f.name.clone(),
                auth: f.auth.clone(),
                description: f.description.clone(),
                items: f.items.iter().map(Item::duplicate).collect(),
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvVar {
    pub name: String,
    /// For secret variables this is the value in memory; it is never written
    /// to the environment file (see `oxide-storage`).
    pub value: String,
    #[serde(default)]
    pub secret: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

impl EnvVar {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            secret: false,
            enabled: true,
        }
    }

    pub fn secret(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            secret: true,
            ..Self::new(name, value)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Environment {
    pub id: String,
    pub name: String,
    pub vars: Vec<EnvVar>,
}

impl Environment {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            vars: Vec::new(),
        }
    }

    /// The variables used for `{{substitution}}` (enabled ones only).
    pub fn variables(&self) -> Variables {
        let mut v = Variables::new();
        add_vars(&mut v, &self.vars);
        v
    }
}

fn add_vars(v: &mut Variables, vars: &[EnvVar]) {
    for var in vars.iter().filter(|v| v.enabled) {
        if var.secret {
            v.set_secret(&var.name, &var.value);
        } else {
            v.set(&var.name, &var.value);
        }
    }
}

/// Variables for a request: the collection's, overridden by the environment's.
pub fn layered_variables(collection: Option<&Collection>, env: Option<&Environment>) -> Variables {
    let mut v = Variables::new();
    if let Some(c) = collection {
        add_vars(&mut v, &c.variables);
    }
    if let Some(e) = env {
        add_vars(&mut v, &e.vars);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Method;

    #[test]
    fn walk_requests_with_paths() {
        let req = |n: &str| {
            Item::Request(SavedRequest::new(
                n,
                RequestSpec::new(Method::Get, "http://x"),
            ))
        };
        let folder = |n: &str, items| {
            let mut f = Folder::new(n);
            f.items = items;
            Item::Folder(f)
        };
        let mut c = Collection::new("C");
        c.items = vec![
            req("root"),
            folder("A", vec![req("a1"), folder("B", vec![req("b1")])]),
        ];
        let mut seen = Vec::new();
        c.for_each_request(|path, r| seen.push(format!("{}/{}", path.join("/"), r.name)));
        assert_eq!(seen, vec!["/root", "A/a1", "A/B/b1"]);
        assert_eq!(c.request_count(), 3);

        let Item::Folder(a) = &c.items[1] else {
            panic!()
        };
        let Item::Folder(b) = &a.items[1] else {
            panic!()
        };
        let Item::Request(b1) = &b.items[0] else {
            panic!()
        };
        let id = b1.id.clone();
        assert_eq!(c.find_request(&id), Some(vec![1, 1, 0]));
        assert_eq!(c.item(&[1, 1, 0]).unwrap().name(), "b1");
        assert!(c.children(&[0]).is_none(), "a request has no children");
        c.request_mut(&id).unwrap().name = "renamed".into();
        let copy = c.item(&[1]).unwrap().duplicate();
        c.items.push(copy);
        assert_eq!(c.request_count(), 5);
        assert_eq!(
            c.find_request(&id),
            Some(vec![1, 1, 0]),
            "copies get new ids"
        );
        assert_eq!(c.remove(&[1, 1, 0]).unwrap().name(), "renamed");
        assert_eq!(c.find_request(&id), None);
        assert!(c.remove(&[9]).is_none());
    }

    #[test]
    fn auth_inheritance() {
        let bearer = |t: &str| Auth::Bearer { token: t.into() };
        let mut inherit = RequestSpec::new(Method::Get, "http://x");
        inherit.auth = Auth::Inherit;
        let mut own = inherit.clone();
        own.auth = bearer("own");
        let r1 = SavedRequest::new("r1", inherit.clone());
        let r2 = SavedRequest::new("r2", inherit.clone());
        let r3 = SavedRequest::new("r3", own);
        let r4 = SavedRequest::new("r4", inherit.clone());
        let (id1, id2, id3, id4) = (r1.id.clone(), r2.id.clone(), r3.id.clone(), r4.id.clone());
        let mut inner = Folder::new("Inner"); // inherits
        inner.items = vec![Item::Request(r2)];
        let mut outer = Folder::new("Outer");
        outer.auth = bearer("folder");
        outer.items = vec![Item::Folder(inner), Item::Request(r3)];
        let mut c = Collection::new("C");
        c.auth = bearer("collection");
        c.items = vec![Item::Request(r1), Item::Folder(outer), Item::Request(r4)];

        assert_eq!(c.effective_auth(&id1), Some(bearer("collection")));
        assert_eq!(
            c.effective_auth(&id2),
            Some(bearer("folder")),
            "nearest folder wins"
        );
        assert_eq!(c.effective_auth(&id3), Some(bearer("own")));
        assert_eq!(c.inherited_auth_source(&[1, 0]), "folder \"Outer\"");
        assert_eq!(c.inherited_auth_source(&[]), "collection \"C\"");
        c.auth = Auth::Inherit;
        assert_eq!(
            c.effective_auth(&id4),
            Some(Auth::None),
            "inherit at the top means none"
        );
        assert_eq!(c.effective_auth("missing"), None);
    }

    #[test]
    fn env_variables_respect_enabled_and_secret() {
        let mut e = Environment::new("Dev");
        e.vars.push(EnvVar::new("base", "http://a"));
        e.vars.push(EnvVar::secret("token", "t"));
        let mut off = EnvVar::new("off", "x");
        off.enabled = false;
        e.vars.push(off);
        let v = e.variables();
        assert_eq!(v.get("base").unwrap().value, "http://a");
        let mut c = Collection::new("C");
        c.variables = vec![
            EnvVar::new("base", "http://collection"),
            EnvVar::new("page", "20"),
        ];
        let layered = layered_variables(Some(&c), Some(&e));
        assert_eq!(
            layered.get("base").unwrap().value,
            "http://a",
            "environment wins"
        );
        assert_eq!(layered.get("page").unwrap().value, "20");
        assert_eq!(
            layered_variables(Some(&c), None).get("base").unwrap().value,
            "http://collection"
        );
        assert!(v.get("token").unwrap().secret);
        assert!(v.get("off").is_none());
        assert_ne!(new_id(), new_id());
    }
}
