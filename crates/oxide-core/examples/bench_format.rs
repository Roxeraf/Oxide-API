//! Response-processing benchmark: JSON validation, pretty printing, line
//! indexing and JSON tree building at 1, 10 and 100 MB.
//!
//! cargo run --release -p oxide-core --example bench_format

use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::format::{pretty_json, validate_json};
use oxide_core::json_tree::{JsonNode, JsonTree};
use oxide_core::text_index::IndexedText;

fn sample_json(target_bytes: usize) -> Vec<u8> {
    let mut s = String::with_capacity(target_bytes + 256);
    s.push('[');
    let mut i = 0usize;
    while s.len() < target_bytes {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            r#"{{"id":{i},"name":"item-{i}","price":{}.{:02},"active":{},"tags":["a","b"],"nested":{{"x":{i},"y":null}},"note":"escaped \"quote\" and \\ backslash"}}"#,
            i % 1000,
            i % 100,
            i.is_multiple_of(2)
        ));
        i += 1;
    }
    s.push(']');
    s.into_bytes()
}

fn best_of<T>(runs: usize, mut f: impl FnMut() -> T) -> (Duration, T) {
    let mut best = Duration::MAX;
    let mut out = None;
    for _ in 0..runs {
        let t = Instant::now();
        let v = f();
        best = best.min(t.elapsed());
        out = Some(v);
    }
    (best, out.unwrap())
}

fn mb_per_s(bytes: usize, d: Duration) -> f64 {
    bytes as f64 / 1_048_576.0 / d.as_secs_f64()
}

fn main() {
    println!(
        "| Input | validate | pretty | index (pretty) | 10k random line lookups | pretty size | lines | tree build | tree nodes | tree index |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|");
    for mb in [1usize, 10, 100] {
        let runs = if mb == 100 { 3 } else { 5 };
        let json = sample_json(mb * 1024 * 1024);
        let (t_validate, ok) = best_of(runs, || validate_json(&json));
        ok.expect("sample must be valid JSON");
        let (t_pretty, pretty) = best_of(runs, || pretty_json(&json));
        let pretty: Arc<str> = pretty.into();
        let (t_index, index) = best_of(runs, || IndexedText::new(pretty.clone()));
        let lines = index.line_count();
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let (t_lookup, total) = best_of(runs, || {
            let mut total = 0usize;
            for _ in 0..10_000 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                total += index.line((seed % lines as u64) as usize).len();
            }
            total
        });
        assert!(total > 0);
        let text: Arc<str> = std::str::from_utf8(&json).expect("utf-8").into();
        let (t_tree, tree) = best_of(runs, || JsonTree::parse(text.clone()));
        let tree = tree.expect("sample must parse");
        let tree_mb = (tree.len() * std::mem::size_of::<JsonNode>()) as f64 / 1_048_576.0;
        println!(
            "| {mb} MB | {:.1} ms ({:.0} MB/s) | {:.1} ms ({:.0} MB/s) | {:.1} ms | {:.2} ms | {:.1} MB | {} | {:.1} ms | {} | {:.1} MB |",
            t_validate.as_secs_f64() * 1e3,
            mb_per_s(json.len(), t_validate),
            t_pretty.as_secs_f64() * 1e3,
            mb_per_s(json.len(), t_pretty),
            t_index.as_secs_f64() * 1e3,
            t_lookup.as_secs_f64() * 1e3,
            pretty.len() as f64 / 1_048_576.0,
            lines,
            t_tree.as_secs_f64() * 1e3,
            tree.len(),
            tree_mb
        );
    }
}
