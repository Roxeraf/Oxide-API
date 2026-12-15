//! The user's collections and environments, loaded from the same data
//! directory as the desktop app, and how to find things in them by name.

use std::path::Path;
use std::sync::{Arc, RwLock};

use oxide_core::collection::{Collection, Environment, Item, SavedRequest, layered_variables};
use oxide_core::{Auth, Variables};
use oxide_storage::{FileStore, History, HistoryLimits, KeyringStore, SecretStore, Settings};

pub struct Library {
    pub files: FileStore,
    collections: RwLock<Vec<Collection>>,
    /// The collections as they were when loaded. Changes made through the
    /// MCP server never widen what is trusted (see [`crate::guard`]).
    baseline: Vec<Collection>,
    pub environments: Vec<Environment>,
    pub history: Option<History>,
    /// The environment selected in the app, used when none is given.
    pub default_environment: Option<String>,
    /// Problems while loading (missing secrets, unreadable files), for the user.
    pub notes: Vec<String>,
}

/// A request found in a collection.
#[derive(Clone)]
pub struct Found {
    pub collection: Collection,
    /// Index path of the request in the collection tree.
    pub path: Vec<usize>,
    /// "Folder/Sub folder/Request name".
    pub display_path: String,
    pub request: SavedRequest,
}

impl Found {
    /// The auth the request is sent with (`Inherit` resolved).
    pub fn effective_auth(&self) -> Auth {
        let parent = &self.path[..self.path.len() - 1];
        self.request
            .spec
            .auth
            .or_inherited(&self.collection.inherited_auth(parent))
    }

    /// Where an inheriting request gets its auth from.
    pub fn auth_source(&self) -> String {
        match self.request.spec.auth {
            Auth::Inherit => self
                .collection
                .inherited_auth_source(&self.path[..self.path.len() - 1]),
            _ => "the request".into(),
        }
    }
}

impl Library {
    /// Opens the data directory with the OS credential store (or without
    /// secrets if there is none, with a note saying so).
    pub fn open(dir: &Path) -> Self {
        let mut notes = Vec::new();
        let secrets: Arc<dyn SecretStore> = match KeyringStore::open() {
            Ok(s) => Arc::new(s),
            Err(e) => {
                notes.push(format!(
                    "No OS credential store ({e}); secret values are not available."
                ));
                Arc::new(oxide_storage::UnavailableStore(e.to_string()))
            }
        };
        let mut lib = Self::open_with(dir, secrets);
        notes.append(&mut lib.notes);
        lib.notes = notes;
        lib
    }

    pub fn open_with(dir: &Path, secrets: Arc<dyn SecretStore>) -> Self {
        let files = FileStore::new(dir, secrets);
        let (mut collections, n1) = files.load_collections();
        let (environments, n2) = files.load_environments();
        collections.sort_by_key(|c| c.name.to_lowercase());
        let notes = n1
            .into_iter()
            .chain(n2)
            .map(|n| format!("{}: {}", n.location, n.message))
            .collect();
        let history = std::fs::create_dir_all(dir).ok().and_then(|()| {
            History::open(&dir.join("history.sqlite3"), HistoryLimits::default()).ok()
        });
        let default_environment = Settings::load(dir).active_environment;
        Self {
            files,
            baseline: collections.clone(),
            collections: RwLock::new(collections),
            environments,
            history,
            default_environment,
            notes,
        }
    }

    pub fn collections(&self) -> Vec<Collection> {
        self.collections.read().unwrap().clone()
    }

    pub fn baseline(&self) -> &[Collection] {
        &self.baseline
    }

    pub fn collection(&self, query: &str) -> Result<Collection, String> {
        let all = self.collections.read().unwrap();
        pick(
            "collection",
            query,
            all.iter().map(|c| (c.id.as_str(), c.name.as_str(), c)),
            || all.iter().map(|c| c.name.clone()).collect(),
        )
        .cloned()
    }

    /// Finds a request by id, by path ("Folder/Request name") or by a name
    /// that is unique in the collection (case-insensitive).
    pub fn request(&self, collection: &str, query: &str) -> Result<Found, String> {
        let c = self.collection(collection)?;
        let mut all: Vec<(String, Vec<usize>)> = Vec::new();
        walk(&c.items, &mut Vec::new(), &mut Vec::new(), &mut all);
        let q = query.trim().trim_matches('/');
        let ql = q.to_lowercase();
        let by_id = all
            .iter()
            .find(|(_, p)| matches!(c.item(p), Some(Item::Request(r)) if r.id == q));
        let hit = by_id.cloned().map(Ok).unwrap_or_else(|| {
            let exact: Vec<_> = all.iter().filter(|(d, _)| d.to_lowercase() == ql).collect();
            let named: Vec<_> = all
                .iter()
                .filter(|(d, _)| d.rsplit('/').next().unwrap_or(d).to_lowercase() == ql)
                .collect();
            let contains: Vec<_> = all
                .iter()
                .filter(|(d, _)| d.to_lowercase().contains(&ql))
                .collect();
            for set in [exact, named, contains] {
                match set.len() {
                    0 => continue,
                    1 => return Ok(set[0].clone()),
                    _ => {
                        let list: Vec<String> = set.iter().take(15).map(|(d, _)| format!("  {d}")).collect();
                        return Err(format!(
                            "\"{q}\" matches {} requests in \"{}\"; use the full path or the id:\n{}",
                            set.len(),
                            c.name,
                            list.join("\n")
                        ));
                    }
                }
            }
            Err(format!(
                "No request \"{q}\" in collection \"{}\" ({} requests). List them with `oxide requests \"{}\"` or the list_requests tool.",
                c.name,
                all.len(),
                c.name
            ))
        })?;
        let (display_path, path) = hit;
        let Some(Item::Request(request)) = c.item(&path).cloned() else {
            return Err("internal: request vanished".into());
        };
        Ok(Found {
            collection: c,
            path,
            display_path,
            request,
        })
    }

    /// Every request of a collection as (display path, request).
    pub fn requests(c: &Collection) -> Vec<(String, SavedRequest)> {
        let mut all = Vec::new();
        walk(&c.items, &mut Vec::new(), &mut Vec::new(), &mut all);
        all.into_iter()
            .filter_map(|(d, p)| match c.item(&p) {
                Some(Item::Request(r)) => Some((d, r.clone())),
                _ => None,
            })
            .collect()
    }

    /// The named environment, or the one selected in the app when `query`
    /// is `None`. `Some("none")` selects no environment.
    pub fn environment(&self, query: Option<&str>) -> Result<Option<Environment>, String> {
        match query.map(str::trim) {
            Some(q) if q.eq_ignore_ascii_case("none") || q.is_empty() => Ok(None),
            Some(q) => pick(
                "environment",
                q,
                self.environments
                    .iter()
                    .map(|e| (e.id.as_str(), e.name.as_str(), e)),
                || self.environments.iter().map(|e| e.name.clone()).collect(),
            )
            .cloned()
            .map(Some),
            None => Ok(self
                .default_environment
                .as_ref()
                .and_then(|id| self.environments.iter().find(|e| &e.id == id))
                .cloned()),
        }
    }

    pub fn variables(collection: Option<&Collection>, env: Option<&Environment>) -> Variables {
        layered_variables(collection, env)
    }

    /// Replaces a collection in memory and on disk.
    pub fn save_collection(&self, c: Collection) -> Result<Vec<String>, String> {
        let notes = self
            .files
            .save_collection(&c)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|n| format!("{}: {}", n.location, n.message))
            .collect();
        let mut all = self.collections.write().unwrap();
        match all.iter_mut().find(|x| x.id == c.id) {
            Some(slot) => *slot = c,
            None => {
                all.push(c);
                all.sort_by_key(|c| c.name.to_lowercase());
            }
        }
        Ok(notes)
    }
}

fn walk(
    items: &[Item],
    names: &mut Vec<String>,
    path: &mut Vec<usize>,
    out: &mut Vec<(String, Vec<usize>)>,
) {
    for (ix, item) in items.iter().enumerate() {
        path.push(ix);
        match item {
            Item::Request(r) => {
                let mut d = names.join("/");
                if !d.is_empty() {
                    d.push('/');
                }
                d.push_str(&r.name);
                out.push((d, path.clone()));
            }
            Item::Folder(f) => {
                names.push(f.name.clone());
                walk(&f.items, names, path, out);
                names.pop();
            }
        }
        path.pop();
    }
}

/// Picks one item by id, exact name, or unique prefix / substring (case-insensitive).
fn pick<'a, T>(
    kind: &str,
    query: &str,
    items: impl Iterator<Item = (&'a str, &'a str, &'a T)> + Clone,
    names: impl Fn() -> Vec<String>,
) -> Result<&'a T, String> {
    let q = query.trim();
    let ql = q.to_lowercase();
    if let Some((_, _, t)) = items.clone().find(|(id, _, _)| *id == q) {
        return Ok(t);
    }
    // Exact name, then prefix, then substring.
    let tiers: [fn(&str, &str) -> bool; 3] =
        [|n, q| n == q, |n, q| n.starts_with(q), |n, q| n.contains(q)];
    for tier in tiers {
        let hits: Vec<_> = items
            .clone()
            .filter(|(_, n, _)| tier(&n.to_lowercase(), &ql))
            .collect();
        match hits.len() {
            0 => continue,
            1 => return Ok(hits[0].2),
            _ => {
                let list: Vec<&str> = hits.iter().map(|(_, n, _)| *n).collect();
                return Err(format!(
                    "\"{q}\" matches several {kind}s: {}",
                    list.join(", ")
                ));
            }
        }
    }
    let all = names();
    Err(if all.is_empty() {
        format!("No {kind} \"{q}\": there are none yet.")
    } else {
        format!("No {kind} \"{q}\". Available: {}", all.join(", "))
    })
}
