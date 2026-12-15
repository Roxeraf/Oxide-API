//! Checks whether the OS credential store works on this machine:
//! writes, reads and deletes one test entry.
//!
//! `cargo run -p oxide-storage --example credential_store`

use oxide_storage::{KeyringStore, SecretStore};

fn main() {
    let started = std::time::Instant::now();
    let store = match KeyringStore::open() {
        Ok(s) => s,
        Err(e) => {
            println!("unavailable after {:?}: {e}", started.elapsed());
            return;
        }
    };
    let key = "self-test/probe";
    let result = store
        .set(key, "probe-value")
        .and_then(|()| store.get(key))
        .and_then(|v| store.delete(key).map(|()| v));
    println!("result after {:?}: {result:?}", started.elapsed());
}
