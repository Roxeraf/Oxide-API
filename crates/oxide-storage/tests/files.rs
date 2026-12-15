use std::path::Path;
use std::sync::Arc;

use oxide_core::collection::{Collection, EnvVar, Environment, Folder, Item, SavedRequest, new_id};
use oxide_core::model::{Auth, Body, KeyValue, Method, RequestSpec};
use oxide_storage::{FileStore, MemoryStore, SecretStore, UnavailableStore};

fn request(name: &str, spec: RequestSpec) -> Item {
    Item::Request(SavedRequest {
        id: new_id(),
        name: name.into(),
        spec,
    })
}

fn sample() -> Collection {
    let mut list = RequestSpec::new(Method::Get, "{{base_url}}/orders");
    list.query = vec![KeyValue::new("page", "1")];
    list.headers = vec![KeyValue::new("Authorization", "Bearer {{token}}")];
    let mut create = RequestSpec::new(Method::Post, "{{base_url}}/orders");
    create.auth = Auth::Bearer {
        token: "very-secret-token".into(),
    };
    create.headers = vec![KeyValue::new("Cookie", "sid=cookie-secret")];
    create.body = Body::Json("{\n  \"qty\": 1\n}".into());
    let mut c = Collection::new("Shop API");
    c.variables = vec![
        EnvVar::new("page_size", "20"),
        EnvVar::secret("partner_key", "collection-secret"),
    ];
    c.items = vec![
        Item::Folder(Folder {
            name: "Orders".into(),
            items: vec![
                request("List orders", list),
                request("Create order", create),
            ],
        }),
        request(
            "Health",
            RequestSpec::new(Method::Get, "https://shop.test/health"),
        ),
    ];
    c
}

fn files_under(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.push(
                    p.strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn all_text(dir: &Path) -> String {
    files_under(dir)
        .iter()
        .map(|f| std::fs::read_to_string(dir.join(f)).unwrap())
        .collect()
}

#[test]
fn round_trip_keeps_secrets_out_of_files() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemoryStore::default());
    let store = FileStore::new(dir.path(), secrets.clone());
    let c = sample();
    let notes = store.save_collection(&c).unwrap();
    assert!(notes.is_empty(), "{notes:?}");

    let root = store.collections_dir();
    assert_eq!(
        files_under(&root),
        [
            "shop-api/collection.toml",
            "shop-api/health.request.toml",
            "shop-api/orders/create-order.request.toml",
            "shop-api/orders/folder.toml",
            "shop-api/orders/list-orders.request.toml",
        ]
    );
    let text = all_text(&root);
    assert!(!text.contains("very-secret-token"), "{text}");
    assert!(!text.contains("cookie-secret"), "{text}");
    assert!(
        text.contains("Bearer {{token}}"),
        "variable references stay in the file"
    );

    let create =
        std::fs::read_to_string(root.join("shop-api/orders/create-order.request.toml")).unwrap();
    assert!(
        create.starts_with("# Values of the fields listed in `secrets`"),
        "{create}"
    );
    assert!(
        create.contains("secrets = [\n    \"auth.token\",\n    \"header.cookie\",\n]"),
        "{create}"
    );

    // A fresh store (new process) with the same credential store reads it back identically.
    let again = FileStore::new(dir.path(), secrets.clone());
    let (loaded, notes) = again.load_collections();
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(loaded, vec![c.clone()]);

    // Saving unchanged data rewrites nothing.
    let before: Vec<_> = files_under(&root)
        .iter()
        .map(|f| std::fs::metadata(root.join(f)).unwrap().modified().unwrap())
        .collect();
    again.save_collection(&loaded[0]).unwrap();
    let after: Vec<_> = files_under(&root)
        .iter()
        .map(|f| std::fs::metadata(root.join(f)).unwrap().modified().unwrap())
        .collect();
    assert_eq!(before, after);
}

#[test]
fn rename_move_and_delete_clean_up_only_own_files() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemoryStore::default());
    let store = FileStore::new(dir.path(), secrets.clone());
    let mut c = sample();
    store.save_collection(&c).unwrap();
    let root = store.collections_dir().join("shop-api");
    std::fs::write(root.join("orders/NOTES.md"), "mine").unwrap();
    std::fs::write(root.join("broken.request.toml"), "this is = = not toml").unwrap();

    // Move "Create order" out of the folder and rename it; delete "List orders".
    let Item::Folder(orders) = &mut c.items[0] else {
        panic!()
    };
    let Item::Request(mut create) = orders.items.remove(1) else {
        panic!()
    };
    let Item::Request(list) = orders.items.remove(0) else {
        panic!()
    };
    create.name = "Place order".into();
    let create_id = create.id.clone();
    c.items.insert(0, Item::Request(create));
    store.save_collection(&c).unwrap();
    store.forget_request_secrets(&list.id);

    assert_eq!(
        files_under(&root),
        [
            "broken.request.toml",
            "collection.toml",
            "health.request.toml",
            "orders/NOTES.md",
            "orders/folder.toml",
            "place-order.request.toml",
        ]
    );
    assert_eq!(
        secrets
            .get(&format!("request/{create_id}/auth.token"))
            .unwrap()
            .as_deref(),
        Some("very-secret-token")
    );

    // Unreadable files are reported, kept, and do not stop the rest from loading.
    let fresh = FileStore::new(dir.path(), secrets.clone());
    let (loaded, notes) = fresh.load_collections();
    assert_eq!(loaded[0].items.len(), 3);
    assert_eq!(
        loaded[0].items[0].name(),
        "Place order",
        "saved order is kept"
    );
    assert_eq!(notes.len(), 1);
    assert!(notes[0].location.ends_with("broken.request.toml"));

    // Removing the secret from the request deletes it from the credential store.
    let mut c2 = loaded[0].clone();
    let Item::Request(r) = &mut c2.items[0] else {
        panic!()
    };
    r.spec.auth = Auth::Bearer {
        token: "{{token}}".into(),
    };
    fresh.save_collection(&c2).unwrap();
    assert_eq!(
        secrets
            .get(&format!("request/{create_id}/auth.token"))
            .unwrap(),
        None
    );

    fresh.delete_collection(&c2).unwrap();
    assert_eq!(
        files_under(&root),
        ["broken.request.toml", "orders/NOTES.md"]
    );
}

#[test]
fn without_credential_store_secrets_are_reported_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(
        dir.path(),
        Arc::new(UnavailableStore("no Secret Service".into())),
    );
    let c = sample();
    let notes = store.save_collection(&c).unwrap();
    let locations: Vec<&str> = notes.iter().map(|n| n.location.as_str()).collect();
    assert_eq!(
        locations,
        ["Create order", "Create order", "Shop API / partner_key"],
        "{notes:?}"
    );
    let text = all_text(&store.collections_dir());
    assert!(!text.contains("very-secret-token") && !text.contains("cookie-secret"));
    assert!(
        !text.contains("secrets ="),
        "nothing claims to be in the store"
    );
}

#[test]
fn environments_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemoryStore::default());
    let store = FileStore::new(dir.path(), secrets.clone());
    let mut env = Environment::new("Staging");
    env.vars = vec![
        EnvVar::new("base_url", "https://staging.shop.test"),
        EnvVar::secret("token", "env-secret"),
        EnvVar {
            enabled: false,
            ..EnvVar::new("debug", "1")
        },
    ];
    let mut prod = Environment::new("Production");
    prod.vars = vec![EnvVar::new("base_url", "https://shop.test")];
    assert!(store.save_environment(&env).unwrap().is_empty());
    store.save_environment(&prod).unwrap();

    let text = std::fs::read_to_string(store.environments_dir().join("staging.env.toml")).unwrap();
    assert!(!text.contains("env-secret"), "{text}");
    assert!(text.contains("secret = true"), "{text}");

    let (loaded, notes) = FileStore::new(dir.path(), secrets.clone()).load_environments();
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(loaded, vec![prod.clone(), env.clone()]);

    // Another machine without the secret: loads, reports, value empty.
    let (loaded, notes) =
        FileStore::new(dir.path(), Arc::new(MemoryStore::default())).load_environments();
    assert_eq!(loaded[1].vars[1].value, "");
    assert_eq!(notes.len(), 1);

    store.delete_environment(&env).unwrap();
    assert_eq!(secrets.get(&format!("env/{}/token", env.id)).unwrap(), None);
    assert_eq!(
        files_under(&store.environments_dir()),
        ["production.env.toml"]
    );
}

#[test]
fn postman_import_survives_save_and_load() {
    let json = r#"{"info": {"name": "Imported", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "item": [{"name": "Same", "request": {"method": "GET", "url": "https://a.test/1"}},
               {"name": "Same", "request": {"method": "DELETE", "url": "https://a.test/2",
                 "auth": {"type": "basic", "basic": [{"key": "username", "value": "u"}, {"key": "password", "value": "pw"}]}}}]}"#;
    let import = oxide_core::postman::import_collection(json).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemoryStore::default());
    let store = FileStore::new(dir.path(), secrets.clone());
    store.save_collection(&import.collection).unwrap();
    assert_eq!(
        files_under(&store.collections_dir()),
        [
            "imported/collection.toml",
            "imported/same-2.request.toml",
            "imported/same.request.toml"
        ]
    );
    let (loaded, _) = FileStore::new(dir.path(), secrets).load_collections();
    assert_eq!(loaded, vec![import.collection]);
}
