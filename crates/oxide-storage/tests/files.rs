use std::path::Path;
use std::sync::Arc;

use oxide_core::collection::{
    Collection, EnvVar, Environment, Example, Folder, Item, SavedRequest,
};
use oxide_core::model::{
    Auth, Body, FormField, KeyValue, Method, OAuth2, OAuth2Grant, RequestSpec,
};
use oxide_storage::{FileStore, MemoryStore, SecretStore, UnavailableStore};

fn request(name: &str, spec: RequestSpec) -> Item {
    Item::Request(SavedRequest::new(name, spec))
}

fn folder(name: &str, items: Vec<Item>) -> Item {
    let mut f = Folder::new(name);
    f.items = items;
    Item::Folder(f)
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
        folder(
            "Orders",
            vec![
                request("List orders", list),
                request("Create order", create),
            ],
        ),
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

#[test]
fn auth_inheritance_docs_examples_and_files_round_trip() {
    let mut c = Collection::new("ERP");
    c.description = "# ERP\nInterface documentation.".into();
    c.auth = Auth::OAuth2(OAuth2 {
        grant: OAuth2Grant::Password,
        token_url: "{{baseUrl}}/auth/login/".into(),
        client_id: "interface.app".into(),
        username: "{{username}}".into(),
        password: "collection-oauth-password".into(),
        ..OAuth2::default()
    });
    let mut login = RequestSpec::new(Method::Post, "{{baseUrl}}/auth/login/");
    login.description = "Returns a token.".into();
    login.body = Body::FormUrlEncoded(vec![
        KeyValue::new("username", "{{username}}"),
        KeyValue::new("password", "form-body-password"),
    ]);
    let mut get = RequestSpec::new(Method::Get, "{{baseUrl}}/items/:item");
    get.auth = Auth::Inherit;
    let mut upload = RequestSpec::new(Method::Post, "{{baseUrl}}/items/:item/image");
    upload.auth = Auth::Inherit;
    upload.body = Body::Multipart(vec![
        FormField::text("note", "x"),
        FormField::file("image", "/home/me/a.jpg"),
    ]);
    let mut get_saved = SavedRequest::new("Get item", get);
    get_saved.examples = vec![Example {
        name: "Found".into(),
        status: 200,
        status_text: "OK".into(),
        headers: vec![KeyValue::new("Content-Type", "application/json")],
        body: "{\n  \"item\": 1\n}".into(),
        request: Some(RequestSpec::new(Method::Get, "{{baseUrl}}/items/1")),
    }];
    let mut items = Folder::new("Items");
    items.description = "Item master data".into();
    items.auth = Auth::Bearer {
        token: "folder-literal-token".into(),
    };
    items.items = vec![Item::Request(get_saved), request("Upload", upload)];
    let mut inherit_folder = Folder::new("Inherits");
    inherit_folder.items = vec![request("Login", login)];
    c.items = vec![Item::Folder(items), Item::Folder(inherit_folder)];

    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemoryStore::default());
    let store = FileStore::new(dir.path(), secrets.clone());
    assert!(store.save_collection(&c).unwrap().is_empty());
    let text = all_text(&store.collections_dir());
    for secret in [
        "collection-oauth-password",
        "form-body-password",
        "folder-literal-token",
    ] {
        assert!(!text.contains(secret), "{secret} written to a file");
    }
    assert_eq!(
        files_under(&store.collections_dir()),
        [
            "erp/collection.toml",
            "erp/inherits/folder.toml",
            "erp/inherits/login.request.toml",
            "erp/items/folder.toml",
            "erp/items/get-item.examples.toml",
            "erp/items/get-item.request.toml",
            "erp/items/upload.request.toml",
        ]
    );
    let (loaded, notes) = FileStore::new(dir.path(), secrets.clone()).load_collections();
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(loaded, vec![c.clone()]);

    // Removing the folder forgets its credential-store entry.
    let before = secrets_count(&secrets, &c);
    c.items.remove(0);
    store.save_collection(&c).unwrap();
    assert!(secrets_count(&secrets, &c) < before);
    assert!(!dir.path().join("collections/erp/items").exists());
    store.delete_collection(&c).unwrap();
    assert_eq!(secrets_count(&secrets, &c), 0);
}

/// Entries left in the store that belong to `c` (by probing the values the test stored).
fn secrets_count(store: &MemoryStore, _c: &Collection) -> usize {
    [
        "collection-oauth-password",
        "form-body-password",
        "folder-literal-token",
    ]
    .iter()
    .filter(|v| store.contains_value(v))
    .count()
}

#[test]
fn files_from_before_folder_auth_still_load() {
    let dir = tempfile::tempdir().unwrap();
    let c = dir.path().join("collections/old");
    std::fs::create_dir_all(c.join("orders")).unwrap();
    std::fs::write(
        c.join("collection.toml"),
        "format = 1\nid = \"c1\"\nname = \"Old\"\n",
    )
    .unwrap();
    std::fs::write(c.join("orders/folder.toml"), "name = \"Orders\"\n").unwrap();
    std::fs::write(
        c.join("orders/list.request.toml"),
        "id = \"r1\"\nname = \"List\"\nmethod = \"GET\"\nurl = \"https://a.test\"\n\n[body]\ntype = \"multipart\"\ncontent = [{ name = \"a\", value = \"1\" }]\n",
    )
    .unwrap();
    let store = FileStore::new(dir.path(), Arc::new(MemoryStore::default()));
    let (loaded, notes) = store.load_collections();
    assert!(notes.is_empty(), "{notes:?}");
    let Item::Folder(f) = &loaded[0].items[0] else {
        panic!()
    };
    assert_eq!(f.auth, Auth::Inherit);
    assert!(!f.id.is_empty());
    let Item::Request(r) = &f.items[0] else {
        panic!()
    };
    assert_eq!(r.spec.auth, Auth::None);
    assert_eq!(
        r.spec.body,
        Body::Multipart(vec![FormField::text("a", "1")])
    );
    assert_eq!(loaded[0].auth, Auth::None);
}
