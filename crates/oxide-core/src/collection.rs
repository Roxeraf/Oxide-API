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
    pub items: Vec<Item>,
}

impl Collection {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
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
        for var in self.vars.iter().filter(|v| v.enabled) {
            if var.secret {
                v.set_secret(&var.name, &var.value);
            } else {
                v.set(&var.name, &var.value);
            }
        }
        v
    }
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
        assert!(v.get("token").unwrap().secret);
        assert!(v.get("off").is_none());
        assert_ne!(new_id(), new_id());
    }
}
