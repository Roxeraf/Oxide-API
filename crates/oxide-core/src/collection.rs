//! Collections, folders, saved requests and environments (plain data).
//!
//! Persistence lives in `oxide-storage`; this module only defines the shapes
//! and operations that do not need I/O.

use serde::{Deserialize, Serialize};

use crate::model::RequestSpec;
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub name: String,
    pub items: Vec<Item>,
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
            variables: Vec::new(),
            items: Vec::new(),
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
                name: r.name.clone(),
                spec: r.spec.clone(),
            }),
            Item::Folder(f) => Item::Folder(Folder {
                name: f.name.clone(),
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
            Item::Request(SavedRequest {
                id: new_id(),
                name: n.into(),
                spec: RequestSpec::new(Method::Get, "http://x"),
            })
        };
        let mut c = Collection::new("C");
        c.items = vec![
            req("root"),
            Item::Folder(Folder {
                name: "A".into(),
                items: vec![
                    req("a1"),
                    Item::Folder(Folder {
                        name: "B".into(),
                        items: vec![req("b1")],
                    }),
                ],
            }),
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
