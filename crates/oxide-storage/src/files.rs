//! Collections and environments as plain TOML files.
//!
//! ```text
//! <root>/collections/<collection>/collection.toml       id, name, auth, description, order
//! <root>/collections/<collection>/<request>.request.toml
//! <root>/collections/<collection>/<request>.examples.toml  saved example responses
//! <root>/collections/<collection>/<folder>/folder.toml   id, name, auth, description, order
//! <root>/environments/<environment>.env.toml
//! ```
//!
//! One file per request keeps diffs and merges small. Key order is fixed by
//! the structs below, so saving the same data twice gives identical bytes.
//! Literal secrets are moved to the OS credential store and only their slot
//! names (`secrets = ["auth.token"]`) appear in the file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use oxide_core::collection::{
    Collection, EnvVar, Environment, Example, Folder, Item, SavedRequest, new_id,
};
use oxide_core::model::{Auth, Body, KeyValue, Method, RequestSettings, RequestSpec};
use oxide_core::secrets::{put_auth_secret, put_secret, take_auth_secrets, take_secrets};
use serde::{Deserialize, Serialize};

use crate::fsutil::{read_limited, slug, unique, write_if_changed};
use crate::secret_store::{
    SecretError, SecretStore, auth_key, collection_key, env_key, request_key,
};

const FORMAT_VERSION: u32 = 1;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const REQUEST_SUFFIX: &str = ".request.toml";
const EXAMPLES_SUFFIX: &str = ".examples.toml";
const COLLECTION_AUTH: &str = "collection-auth";
const FOLDER_AUTH: &str = "folder-auth";
const ENV_SUFFIX: &str = ".env.toml";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// File or item the note is about.
    pub location: String,
    pub message: String,
}

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not encode {0}: {1}")]
    Encode(String, String),
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> StorageError + '_ {
    move |source| StorageError::Io {
        path: path.to_path_buf(),
        source,
    }
}

// ---- file shapes -----------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct CollectionFile {
    format: u32,
    id: String,
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    /// Auth slots whose values are in the OS credential store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    order: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    vars: Vec<EnvVarFile>,
    #[serde(default, skip_serializing_if = "is_default")]
    auth: Auth,
}

fn inherit() -> Auth {
    Auth::Inherit
}
fn is_inherit(a: &Auth) -> bool {
    *a == Auth::Inherit
}

#[derive(Serialize, Deserialize)]
struct FolderFile {
    /// Missing in files written before folders had auth; assigned on load.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    id: String,
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    order: Vec<String>,
    #[serde(default = "inherit", skip_serializing_if = "is_inherit")]
    auth: Auth,
}

#[derive(Serialize, Deserialize)]
struct ExamplesFile {
    #[serde(default)]
    example: Vec<Example>,
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

#[derive(Serialize, Deserialize)]
struct RequestFile {
    id: String,
    name: String,
    method: Method,
    url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    /// Slots whose values are in the OS credential store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    path_vars: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    query: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    headers: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "is_default")]
    auth: Auth,
    #[serde(default, skip_serializing_if = "is_default")]
    body: Body,
    #[serde(default, skip_serializing_if = "is_default")]
    settings: RequestSettings,
}

#[derive(Serialize, Deserialize)]
struct EnvFile {
    format: u32,
    id: String,
    name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    vars: Vec<EnvVarFile>,
}

fn is_true(b: &bool) -> bool {
    *b
}
fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize)]
struct EnvVarFile {
    name: String,
    /// Absent for secret variables: their value is in the OS credential store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    secret: bool,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    enabled: bool,
}

const SECRET_HEADER: &str = "# Values of the fields listed in `secrets` are kept in the OS credential store, not in this file.\n";

// ---- storage ---------------------------------------------------------------

#[derive(Default)]
struct Tracked {
    /// Collection id -> its directory.
    collection_dirs: HashMap<String, PathBuf>,
    /// Collection id -> files this process read or wrote for it.
    collection_files: HashMap<String, HashSet<PathBuf>>,
    /// Collection id -> ids of its folders (for their credential-store entries).
    collection_folders: HashMap<String, HashSet<String>>,
    /// Environment id -> its file.
    env_files: HashMap<String, PathBuf>,
    /// Credential store entries known to exist, with their values.
    secrets: HashMap<String, String>,
}

/// Reads and writes the user's collections and environments under one root directory.
pub struct FileStore {
    root: PathBuf,
    secrets: Arc<dyn SecretStore>,
    tracked: Mutex<Tracked>,
}

impl FileStore {
    pub fn new(root: impl Into<PathBuf>, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            root: root.into(),
            secrets,
            tracked: Mutex::default(),
        }
    }

    pub fn collections_dir(&self) -> PathBuf {
        self.root.join("collections")
    }

    pub fn environments_dir(&self) -> PathBuf {
        self.root.join("environments")
    }

    // ---- collections ----

    /// Loads every collection directory, sorted by name. Unreadable files are
    /// reported and left untouched on disk.
    pub fn load_collections(&self) -> (Vec<Collection>, Vec<Note>) {
        let mut notes = Vec::new();
        let mut out = Vec::new();
        let dir = self.collections_dir();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return (out, notes);
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("collection.toml").is_file())
            .collect();
        dirs.sort();
        let mut ids = HashSet::new();
        for d in dirs {
            if let Some(mut c) = self.load_collection_dir(&d, &mut notes) {
                if !ids.insert(c.id.clone()) {
                    notes.push(note(&d, "duplicate collection id; a new id was assigned"));
                    c.id = new_id();
                    self.tracked
                        .lock()
                        .unwrap()
                        .collection_dirs
                        .insert(c.id.clone(), d.clone());
                }
                out.push(c);
            }
        }
        out.sort_by_key(|a| a.name.to_lowercase());
        (out, notes)
    }

    /// Loads one collection directory (also usable for a directory outside the root).
    pub fn load_collection_dir(&self, dir: &Path, notes: &mut Vec<Note>) -> Option<Collection> {
        let meta_path = dir.join("collection.toml");
        let meta: CollectionFile = match read_toml(&meta_path) {
            Ok(m) => m,
            Err(e) => {
                notes.push(note(&meta_path, e));
                return None;
            }
        };
        if meta.format > FORMAT_VERSION {
            notes.push(note(
                &meta_path,
                format!(
                    "written by a newer Oxide API (format {}); not loaded",
                    meta.format
                ),
            ));
            return None;
        }
        let mut files = HashSet::from([meta_path]);
        let mut seen_ids = HashSet::new();
        let items = self.load_items(dir, &meta.order, &mut files, &mut seen_ids, notes);
        let variables = self.read_vars(
            meta.vars,
            |n| collection_key(&meta.id, n),
            &dir.join("collection.toml"),
            notes,
        );
        let mut auth = meta.auth;
        self.read_auth_secrets(
            &mut auth,
            &meta.secrets,
            COLLECTION_AUTH,
            &meta.id,
            &dir.join("collection.toml"),
            notes,
        );
        {
            let mut t = self.tracked.lock().unwrap();
            t.collection_dirs.insert(meta.id.clone(), dir.to_path_buf());
            t.collection_files.insert(meta.id.clone(), files);
            t.collection_folders
                .insert(meta.id.clone(), folder_ids(&items));
        }
        Some(Collection {
            id: meta.id,
            name: meta.name,
            auth,
            description: meta.description,
            variables,
            items,
        })
    }

    fn load_items(
        &self,
        dir: &Path,
        order: &[String],
        files: &mut HashSet<PathBuf>,
        seen_ids: &mut HashSet<String>,
        notes: &mut Vec<Note>,
    ) -> Vec<Item> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let path = e.path();
                let wanted = (path.is_file() && name.ends_with(REQUEST_SUFFIX))
                    || (path.is_dir() && path.join("folder.toml").is_file());
                wanted.then_some(name)
            })
            .collect();
        names.sort();
        // Listed entries first, in their listed order; the rest by name.
        let mut ordered: Vec<String> = order
            .iter()
            .filter(|o| names.contains(o))
            .cloned()
            .collect();
        ordered.extend(names.into_iter().filter(|n| !order.contains(n)));

        let mut items = Vec::new();
        for name in ordered {
            let path = dir.join(&name);
            if name.ends_with(REQUEST_SUFFIX) {
                match self.load_request(&path, notes) {
                    Ok(mut req) => {
                        if !seen_ids.insert(req.id.clone()) {
                            notes.push(note(&path, "duplicate request id; a new id was assigned"));
                            req.id = new_id();
                        }
                        let examples_path = examples_path(&path);
                        if examples_path.is_file() {
                            match read_toml::<ExamplesFile>(&examples_path) {
                                Ok(f) => req.examples = f.example,
                                Err(e) => notes.push(note(&examples_path, e)),
                            }
                            files.insert(examples_path);
                        }
                        files.insert(path);
                        items.push(Item::Request(req));
                    }
                    Err(e) => notes.push(note(&path, e)),
                }
            } else {
                let meta_path = path.join("folder.toml");
                match read_toml::<FolderFile>(&meta_path) {
                    Ok(meta) => {
                        let id = if meta.id.is_empty() || !seen_ids.insert(meta.id.clone()) {
                            new_id()
                        } else {
                            meta.id
                        };
                        let mut auth = meta.auth;
                        self.read_auth_secrets(
                            &mut auth,
                            &meta.secrets,
                            FOLDER_AUTH,
                            &id,
                            &meta_path,
                            notes,
                        );
                        files.insert(meta_path);
                        let children = self.load_items(&path, &meta.order, files, seen_ids, notes);
                        items.push(Item::Folder(Folder {
                            id,
                            name: meta.name,
                            auth,
                            description: meta.description,
                            items: children,
                        }));
                    }
                    Err(e) => notes.push(note(&meta_path, e)),
                }
            }
        }
        items
    }

    fn load_request(&self, path: &Path, notes: &mut Vec<Note>) -> Result<SavedRequest, String> {
        let file: RequestFile = read_toml(path)?;
        let mut spec = RequestSpec {
            method: file.method,
            description: file.description,
            url: file.url,
            path_vars: file.path_vars,
            query: file.query,
            headers: file.headers,
            auth: file.auth,
            body: file.body,
            settings: file.settings,
        };
        for slot in &file.secrets {
            let key = request_key(&file.id, slot);
            match self.secrets.get(&key) {
                Ok(Some(value)) => {
                    put_secret(&mut spec, slot, value.clone());
                    self.tracked.lock().unwrap().secrets.insert(key, value);
                }
                Ok(None) => notes.push(note(
                    path,
                    format!("secret `{slot}` of \"{}\" is not in this system's credential store; it is empty", file.name),
                )),
                Err(e) => notes.push(note(path, format!("secret `{slot}` of \"{}\" {}", file.name, not_read(&e)))),
            }
        }
        Ok(SavedRequest {
            id: file.id,
            name: file.name,
            spec,
            examples: Vec::new(),
        })
    }

    /// Puts auth secrets of a collection or folder back from the credential store.
    fn read_auth_secrets(
        &self,
        auth: &mut Auth,
        slots: &[String],
        owner: &str,
        id: &str,
        path: &Path,
        notes: &mut Vec<Note>,
    ) {
        for slot in slots {
            let key = auth_key(owner, id, slot);
            match self.secrets.get(&key) {
                Ok(Some(value)) => {
                    put_auth_secret(auth, slot, value.clone());
                    self.tracked.lock().unwrap().secrets.insert(key, value);
                }
                Ok(None) => notes.push(note(
                    path,
                    format!(
                        "secret `{slot}` is not in this system's credential store; it is empty"
                    ),
                )),
                Err(e) => notes.push(note(path, format!("secret `{slot}` {}", not_read(&e)))),
            }
        }
    }

    /// Moves literal auth secrets of a collection or folder to the credential
    /// store; returns the auth without them and the stored slot names.
    fn write_auth_secrets(
        &self,
        auth: &Auth,
        owner: &str,
        id: &str,
        location: &str,
        keep: &mut HashSet<String>,
        notes: &mut Vec<Note>,
    ) -> (Auth, Vec<String>) {
        let mut auth = auth.clone();
        let mut stored = Vec::new();
        for (slot, value) in take_auth_secrets(&mut auth) {
            let key = auth_key(owner, id, &slot);
            if self.store_secret(&key, &value) {
                keep.insert(key);
                stored.push(slot);
            } else {
                notes.push(Note {
                    location: location.to_string(),
                    message: format!(
                        "`{slot}` was not saved: no credential store is available. \
                         It stays in memory until the app closes; use a secret variable instead."
                    ),
                });
            }
        }
        (auth, stored)
    }

    /// Writes a collection. Unchanged files are not touched; files this
    /// process previously wrote or read for it and that are no longer part of
    /// it are removed. Returns notes for secrets that could not be stored.
    pub fn save_collection(&self, c: &Collection) -> Result<Vec<Note>, StorageError> {
        let dir = self.collection_dir_for(c);
        std::fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let mut notes = Vec::new();
        let mut written = HashSet::new();
        let mut secret_keys = HashSet::new();

        let mut folder_keys = HashSet::new();
        let order = self.write_items(
            &dir,
            &c.items,
            &mut written,
            &mut secret_keys,
            &mut folder_keys,
            &mut notes,
        )?;
        let mut auth_keys = HashSet::new();
        let (auth, auth_secrets) = self.write_auth_secrets(
            &c.auth,
            COLLECTION_AUTH,
            &c.id,
            &c.name,
            &mut auth_keys,
            &mut notes,
        );
        let mut var_keys = HashSet::new();
        let vars = self.write_vars(
            &c.variables,
            |n| collection_key(&c.id, n),
            &c.name,
            &mut var_keys,
            &mut notes,
        );
        let header = if c.variables.iter().any(|v| v.secret) || !auth_secrets.is_empty() {
            "# Values of variables marked `secret` and of the fields listed in `secrets` are kept in the OS credential store, not in this file.\n"
        } else {
            ""
        };
        let meta = CollectionFile {
            format: FORMAT_VERSION,
            id: c.id.clone(),
            name: c.name.clone(),
            description: c.description.clone(),
            secrets: auth_secrets,
            order,
            vars,
            auth,
        };
        let meta_path = dir.join("collection.toml");
        write_toml(&meta_path, &meta, header)?;
        written.insert(meta_path);
        self.forget_secrets_except("collection/", &HashSet::from([c.id.clone()]), &var_keys);
        self.forget_secrets_except(
            &format!("{COLLECTION_AUTH}/"),
            &HashSet::from([c.id.clone()]),
            &auth_keys,
        );
        // Remove what belonged to this collection and is gone now.
        let previous = self
            .tracked
            .lock()
            .unwrap()
            .collection_files
            .insert(c.id.clone(), written.clone())
            .unwrap_or_default();
        for stale in previous.difference(&written) {
            remove_file_and_empty_parents(stale, &dir);
        }
        self.forget_secrets_except("request/", &collection_request_ids(c), &secret_keys);
        // Folders that were removed are no longer in the id set; forget all
        // folder secrets except the ones just written.
        let current = folder_ids(&c.items);
        let mut owners = self
            .tracked
            .lock()
            .unwrap()
            .collection_folders
            .insert(c.id.clone(), current.clone())
            .unwrap_or_default();
        owners.extend(current);
        self.forget_secrets_except(&format!("{FOLDER_AUTH}/"), &owners, &folder_keys);
        Ok(notes)
    }

    fn collection_dir_for(&self, c: &Collection) -> PathBuf {
        let mut t = self.tracked.lock().unwrap();
        if let Some(d) = t.collection_dirs.get(&c.id) {
            return d.clone();
        }
        let base = self.collections_dir();
        let mut taken: Vec<String> = std::fs::read_dir(&base)
            .map(|rd| {
                rd.filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default();
        taken.extend(
            t.collection_dirs
                .values()
                .filter_map(|p| p.file_name()?.to_str().map(String::from)),
        );
        let d = base.join(unique(slug(&c.name, "collection"), &mut taken));
        t.collection_dirs.insert(c.id.clone(), d.clone());
        d
    }

    fn write_items(
        &self,
        dir: &Path,
        items: &[Item],
        written: &mut HashSet<PathBuf>,
        secret_keys: &mut HashSet<String>,
        folder_keys: &mut HashSet<String>,
        notes: &mut Vec<Note>,
    ) -> Result<Vec<String>, StorageError> {
        let mut taken = Vec::new();
        let mut order = Vec::new();
        for item in items {
            match item {
                Item::Request(r) => {
                    let stem = unique(slug(&r.name, "request"), &mut taken);
                    let name = format!("{stem}{REQUEST_SUFFIX}");
                    let path = dir.join(&name);
                    self.write_request(&path, r, secret_keys, notes)?;
                    if !r.examples.is_empty() {
                        let ex_path = examples_path(&path);
                        write_toml(
                            &ex_path,
                            &ExamplesFile {
                                example: r
                                    .examples
                                    .iter()
                                    .cloned()
                                    .map(|mut example| {
                                        example.redact_secrets();
                                        example
                                    })
                                    .collect(),
                            },
                            "# Saved example responses (documentation; never sent).\n",
                        )?;
                        written.insert(ex_path);
                    }
                    written.insert(path);
                    order.push(name);
                }
                Item::Folder(f) => {
                    // Folder names share the namespace with request stems so
                    // that `orders` and `orders.request.toml` stay distinct
                    // without surprising suffixes.
                    let name = unique(slug(&f.name, "folder"), &mut taken);
                    let sub = dir.join(&name);
                    std::fs::create_dir_all(&sub).map_err(io_err(&sub))?;
                    let child_order =
                        self.write_items(&sub, &f.items, written, secret_keys, folder_keys, notes)?;
                    let (auth, secrets) = self.write_auth_secrets(
                        &f.auth,
                        FOLDER_AUTH,
                        &f.id,
                        &f.name,
                        folder_keys,
                        notes,
                    );
                    let header = if secrets.is_empty() {
                        ""
                    } else {
                        SECRET_HEADER
                    };
                    let meta_path = sub.join("folder.toml");
                    write_toml(
                        &meta_path,
                        &FolderFile {
                            id: f.id.clone(),
                            name: f.name.clone(),
                            description: f.description.clone(),
                            secrets,
                            order: child_order,
                            auth,
                        },
                        header,
                    )?;
                    written.insert(meta_path);
                    order.push(name);
                }
            }
        }
        Ok(order)
    }

    fn write_request(
        &self,
        path: &Path,
        r: &SavedRequest,
        secret_keys: &mut HashSet<String>,
        notes: &mut Vec<Note>,
    ) -> Result<(), StorageError> {
        let mut spec = r.spec.clone();
        let mut stored = Vec::new();
        for (slot, value) in take_secrets(&mut spec) {
            let key = request_key(&r.id, &slot);
            if self.store_secret(&key, &value) {
                secret_keys.insert(key);
                stored.push(slot);
            } else {
                notes.push(Note {
                    location: r.name.clone(),
                    message: format!(
                        "`{slot}` was not saved: no credential store is available. \
                         It stays in memory until the app closes; use a secret environment variable instead."
                    ),
                });
            }
        }
        let file = RequestFile {
            id: r.id.clone(),
            name: r.name.clone(),
            method: spec.method,
            url: spec.url,
            description: spec.description,
            secrets: stored,
            path_vars: spec.path_vars,
            query: spec.query,
            headers: spec.headers,
            auth: spec.auth,
            body: spec.body,
            settings: spec.settings,
        };
        let header = if file.secrets.is_empty() {
            ""
        } else {
            SECRET_HEADER
        };
        write_toml(path, &file, header)
    }

    /// Stores a secret unless the store already holds that value. False if it could not be stored.
    fn store_secret(&self, key: &str, value: &str) -> bool {
        if self
            .tracked
            .lock()
            .unwrap()
            .secrets
            .get(key)
            .is_some_and(|v| v == value)
        {
            return true;
        }
        match self.secrets.set(key, value) {
            Ok(()) => {
                self.tracked
                    .lock()
                    .unwrap()
                    .secrets
                    .insert(key.into(), value.into());
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "secret not stored");
                false
            }
        }
    }

    /// Deletes known credential-store entries under `prefix` that belong to
    /// one of `owners` (or to an owner that no longer exists in that set's
    /// collection) and are not in `keep`.
    fn forget_secrets_except(
        &self,
        prefix: &str,
        owners: &HashSet<String>,
        keep: &HashSet<String>,
    ) {
        let stale: Vec<String> = {
            let t = self.tracked.lock().unwrap();
            t.secrets
                .keys()
                .filter(|k| k.starts_with(prefix) && !keep.contains(*k))
                .filter(|k| {
                    let owner = k[prefix.len()..].split('/').next().unwrap_or("");
                    owners.contains(owner)
                })
                .cloned()
                .collect()
        };
        for key in stale {
            if self.secrets.delete(&key).is_ok() {
                self.tracked.lock().unwrap().secrets.remove(&key);
            }
        }
    }

    /// Forgets secrets of requests that were deleted from a collection.
    pub fn forget_request_secrets(&self, request_id: &str) {
        let owners = HashSet::from([request_id.to_string()]);
        self.forget_secrets_except("request/", &owners, &HashSet::new());
    }

    /// Deletes the collection's files (only those this process knows), its
    /// directory if it is then empty, and its secrets.
    pub fn delete_collection(&self, c: &Collection) -> Result<(), StorageError> {
        let (dir, files, mut folders) = {
            let mut t = self.tracked.lock().unwrap();
            (
                t.collection_dirs.remove(&c.id),
                t.collection_files.remove(&c.id).unwrap_or_default(),
                t.collection_folders.remove(&c.id).unwrap_or_default(),
            )
        };
        folders.extend(folder_ids(&c.items));
        self.forget_secrets_except(&format!("{FOLDER_AUTH}/"), &folders, &HashSet::new());
        self.forget_secrets_except(
            &format!("{COLLECTION_AUTH}/"),
            &HashSet::from([c.id.clone()]),
            &HashSet::new(),
        );
        if let Some(dir) = dir {
            for f in &files {
                remove_file_and_empty_parents(f, &dir);
            }
            let _ = std::fs::remove_dir(&dir);
        }
        self.forget_secrets_except("request/", &collection_request_ids(c), &HashSet::new());
        self.forget_secrets_except(
            "collection/",
            &HashSet::from([c.id.clone()]),
            &HashSet::new(),
        );
        Ok(())
    }

    /// Variables from a file; secret values come from the credential store.
    fn read_vars(
        &self,
        vars: Vec<EnvVarFile>,
        key: impl Fn(&str) -> String,
        path: &Path,
        notes: &mut Vec<Note>,
    ) -> Vec<EnvVar> {
        vars.into_iter()
            .map(|v| {
                let value = if v.secret {
                    let key = key(&v.name);
                    match self.secrets.get(&key) {
                        Ok(Some(value)) => {
                            self.tracked.lock().unwrap().secrets.insert(key, value.clone());
                            value
                        }
                        Ok(None) => {
                            notes.push(note(
                                path,
                                format!("secret `{}` is not in this system's credential store; it is empty", v.name),
                            ));
                            String::new()
                        }
                        Err(e) => {
                            notes.push(note(path, format!("secret `{}` {}", v.name, not_read(&e))));
                            String::new()
                        }
                    }
                } else {
                    v.value.unwrap_or_default()
                };
                EnvVar {
                    name: v.name,
                    value,
                    secret: v.secret,
                    enabled: v.enabled,
                }
            })
            .collect()
    }

    /// Variables for a file; secret values go to the credential store.
    fn write_vars(
        &self,
        vars: &[EnvVar],
        key: impl Fn(&str) -> String,
        owner: &str,
        keep: &mut HashSet<String>,
        notes: &mut Vec<Note>,
    ) -> Vec<EnvVarFile> {
        vars.iter()
            .map(|v| {
                let value = if v.secret {
                    let key = key(&v.name);
                    if v.value.is_empty() {
                        // nothing to store
                    } else if self.store_secret(&key, &v.value) {
                        keep.insert(key);
                    } else {
                        notes.push(Note {
                            location: format!("{owner} / {}", v.name),
                            message:
                                "secret value was not saved: no credential store is available. \
                                      It stays in memory until the app closes."
                                    .into(),
                        });
                    }
                    None
                } else {
                    Some(v.value.clone())
                };
                EnvVarFile {
                    name: v.name.clone(),
                    value,
                    secret: v.secret,
                    enabled: v.enabled,
                }
            })
            .collect()
    }

    // ---- environments ----

    pub fn load_environments(&self) -> (Vec<Environment>, Vec<Note>) {
        let mut notes = Vec::new();
        let mut out = Vec::new();
        let dir = self.environments_dir();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return (out, notes);
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.to_str().is_some_and(|s| s.ends_with(ENV_SUFFIX)))
            .collect();
        paths.sort();
        let mut ids = HashSet::new();
        for path in paths {
            let file: EnvFile = match read_toml(&path) {
                Ok(f) => f,
                Err(e) => {
                    notes.push(note(&path, e));
                    continue;
                }
            };
            if !ids.insert(file.id.clone()) {
                notes.push(note(&path, "duplicate environment id; skipped"));
                continue;
            }
            let mut env = Environment {
                id: file.id,
                name: file.name,
                vars: Vec::new(),
            };
            env.vars = self.read_vars(file.vars, |n| env_key(&env.id, n), &path, &mut notes);
            self.tracked
                .lock()
                .unwrap()
                .env_files
                .insert(env.id.clone(), path);
            out.push(env);
        }
        out.sort_by_key(|a| a.name.to_lowercase());
        (out, notes)
    }

    pub fn save_environment(&self, env: &Environment) -> Result<Vec<Note>, StorageError> {
        let dir = self.environments_dir();
        std::fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let path = {
            let mut t = self.tracked.lock().unwrap();
            match t.env_files.get(&env.id) {
                Some(p) => p.clone(),
                None => {
                    let mut taken: Vec<String> = std::fs::read_dir(&dir)
                        .map(|rd| {
                            rd.filter_map(|e| {
                                let n = e.ok()?.file_name().into_string().ok()?;
                                n.strip_suffix(ENV_SUFFIX).map(String::from)
                            })
                            .collect()
                        })
                        .unwrap_or_default();
                    let p = dir.join(format!(
                        "{}{ENV_SUFFIX}",
                        unique(slug(&env.name, "environment"), &mut taken)
                    ));
                    t.env_files.insert(env.id.clone(), p.clone());
                    p
                }
            }
        };
        let mut notes = Vec::new();
        let mut keep = HashSet::new();
        let vars = self.write_vars(
            &env.vars,
            |n| env_key(&env.id, n),
            &env.name,
            &mut keep,
            &mut notes,
        );
        let file = EnvFile {
            format: FORMAT_VERSION,
            id: env.id.clone(),
            name: env.name.clone(),
            vars,
        };
        let header = if env.vars.iter().any(|v| v.secret) {
            "# Values of variables marked `secret` are kept in the OS credential store, not in this file.\n"
        } else {
            ""
        };
        write_toml(&path, &file, header)?;
        self.forget_secrets_except("env/", &HashSet::from([env.id.clone()]), &keep);
        Ok(notes)
    }

    pub fn delete_environment(&self, env: &Environment) -> Result<(), StorageError> {
        if let Some(path) = self.tracked.lock().unwrap().env_files.remove(&env.id) {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_err(&path)(e)),
            }
        }
        self.forget_secrets_except("env/", &HashSet::from([env.id.clone()]), &HashSet::new());
        Ok(())
    }
}

fn folder_ids(items: &[Item]) -> HashSet<String> {
    fn walk(items: &[Item], out: &mut HashSet<String>) {
        for item in items {
            if let Item::Folder(f) = item {
                out.insert(f.id.clone());
                walk(&f.items, out);
            }
        }
    }
    let mut out = HashSet::new();
    walk(items, &mut out);
    out
}

fn examples_path(request_path: &Path) -> PathBuf {
    let name = request_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let stem = name.strip_suffix(REQUEST_SUFFIX).unwrap_or(name);
    request_path.with_file_name(format!("{stem}{EXAMPLES_SUFFIX}"))
}

fn collection_request_ids(c: &Collection) -> HashSet<String> {
    let mut ids = HashSet::new();
    c.for_each_request(|_, r| {
        ids.insert(r.id.clone());
    });
    ids
}

/// Why a secret could not be loaded. Without a credential store the reason is
/// the same for every secret and is reported once elsewhere, so keep it short.
fn not_read(e: &SecretError) -> String {
    match e {
        SecretError::Unavailable(_) => "was not loaded: no OS credential store".into(),
        other => format!("could not be read: {other}"),
    }
}

fn note(path: &Path, message: impl ToString) -> Note {
    Note {
        location: path.display().to_string(),
        message: message.to_string(),
    }
}

fn read_toml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text = read_limited(path, MAX_FILE_BYTES).map_err(|e| e.to_string())?;
    toml::from_str(&text).map_err(|e| e.to_string())
}

fn write_toml<T: Serialize>(path: &Path, value: &T, header: &str) -> Result<(), StorageError> {
    let body = toml::to_string_pretty(value)
        .map_err(|e| StorageError::Encode(path.display().to_string(), e.to_string()))?;
    let text = format!("{header}{body}");
    write_if_changed(path, &text).map_err(io_err(path))?;
    Ok(())
}

/// Removes `file`, then each parent directory up to (excluding) `stop` while it is empty.
fn remove_file_and_empty_parents(file: &Path, stop: &Path) {
    if std::fs::remove_file(file).is_err() {
        return;
    }
    let mut dir = file.parent();
    while let Some(d) = dir {
        if d == stop || !d.starts_with(stop) || std::fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}
