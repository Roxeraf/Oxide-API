//! Imports Postman collections, saves them as Oxide files and measures how
//! long loading them takes (what the app does at startup).
//!
//! ```bash
//! cargo run --release -p oxide-storage --example load_bench -- a.postman_collection.json ...
//! ```
//!
//! With `OXIDE_BENCH_KEEP=<dir>` the files are written there and kept (a data
//! directory for `OXIDE_DATA_DIR`). Secrets are not kept.

use std::sync::Arc;
use std::time::Instant;

use oxide_storage::{FileStore, MemoryStore};

fn main() {
    let keep = std::env::var_os("OXIDE_BENCH_KEEP").map(std::path::PathBuf::from);
    let dir = keep.clone().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("oxide-load-bench-{}", std::process::id()))
    });
    let store = FileStore::new(&dir, Arc::new(MemoryStore::default()));
    let mut bytes = 0;
    for path in std::env::args().skip(1) {
        let text = std::fs::read_to_string(&path).expect("readable file");
        bytes += text.len();
        let c = oxide_core::postman::import_collection(&text)
            .expect("a Postman collection")
            .collection;
        let t = Instant::now();
        store.save_collection(&c).expect("saved");
        println!("saved {:?} in {:?}", c.name, t.elapsed());
    }
    for run in 0..3 {
        let t = Instant::now();
        let fresh = FileStore::new(&dir, Arc::new(MemoryStore::default()));
        let (cols, notes) = fresh.load_collections();
        let requests: usize = cols.iter().map(|c| c.request_count()).sum();
        println!(
            "load {run}: {} collections, {requests} requests, {} notes in {:?} ({} MB of Postman JSON)",
            cols.len(),
            notes.len(),
            t.elapsed(),
            bytes / 1_000_000
        );
    }
    let disk: u64 = walk(&dir.join("collections"));
    println!("on disk: {} MB", disk / 1_000_000);
    if keep.is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn walk(p: &std::path::Path) -> u64 {
    std::fs::read_dir(p)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| {
                    let p = e.path();
                    if p.is_dir() {
                        walk(&p)
                    } else {
                        p.metadata().map(|m| m.len()).unwrap_or(0)
                    }
                })
                .sum()
        })
        .unwrap_or(0)
}
