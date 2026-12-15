//! Prints what importing a Postman collection carries over, and checks that
//! exporting it again and re-importing gives the same requests. Never prints
//! values (collections often hold credentials).
//!
//! ```bash
//! cargo run -p oxide-core --example postman_report -- path/to/collection.json
//! ```

use std::collections::BTreeMap;

use oxide_core::Auth;
use oxide_core::collection::Collection;
use oxide_core::postman::{export_collection, import_collection};
use oxide_core::secrets::take_secrets;

fn main() {
    for path in std::env::args().skip(1) {
        let text = std::fs::read_to_string(&path).expect("readable file");
        let started = std::time::Instant::now();
        let imp = match import_collection(&text) {
            Ok(i) => i,
            Err(e) => {
                println!("{path}: {e}");
                continue;
            }
        };
        let took = started.elapsed();
        let c = &imp.collection;
        let mut auth: BTreeMap<&str, usize> = BTreeMap::new();
        let (mut examples, mut docs) = (0, 0);
        c.for_each_request(|_, r| {
            *auth.entry(r.spec.auth.label()).or_default() += 1;
            examples += r.examples.len();
            docs += usize::from(!r.spec.description.is_empty());
        });
        println!("== {} ({} bytes, imported in {took:?})", c.name, text.len());
        println!(
            "requests: {}, collection auth: {}, request auth: {auth:?}",
            c.request_count(),
            c.auth.label()
        );
        println!("documented requests: {docs}, saved examples: {examples}");
        let secret_vars: Vec<&str> = c
            .variables
            .iter()
            .filter(|v| v.secret)
            .map(|v| v.name.as_str())
            .collect();
        println!("variables: {}, secret: {secret_vars:?}", c.variables.len());
        println!("report ({} notes):", imp.notes.len());
        let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for n in &imp.notes {
            grouped
                .entry(n.message.clone())
                .or_default()
                .push(n.location.clone());
        }
        for (msg, locs) in grouped {
            println!("  {}× {msg}", locs.len());
        }

        let export = export_collection(c);
        let back = import_collection(&export.json)
            .expect("export re-imports")
            .collection;
        let same = requests(&back) == requests(c)
            && back.auth == strip_auth(&c.auth)
            && back.description == c.description;
        for (a, b) in requests(c).iter().zip(requests(&back).iter()) {
            if a != b {
                let fields = [
                    ("name", a.0 != b.0),
                    ("url", a.1.url != b.1.url),
                    ("query", a.1.query != b.1.query),
                    ("headers", a.1.headers != b.1.headers),
                    ("body", a.1.body != b.1.body),
                    ("auth", a.1.auth != b.1.auth),
                    ("path_vars", a.1.path_vars != b.1.path_vars),
                    ("description", a.1.description != b.1.description),
                    ("examples", a.2 != b.2),
                ];
                let diff: Vec<&str> = fields.iter().filter(|f| f.1).map(|f| f.0).collect();
                println!("  differs: {} in {diff:?}", a.0);
                if a.2 != b.2 {
                    for (x, y) in a.2.iter().zip(b.2.iter()) {
                        if x != y {
                            let r = |e: &oxide_core::collection::Example| {
                                e.request.as_ref().map(|r| {
                                    (
                                        r.url.clone(),
                                        r.query.len(),
                                        r.headers.len(),
                                        r.path_vars.len(),
                                    )
                                })
                            };
                            println!(
                                "    example {:?}: status {} headers {} body {} request {:?} vs {:?}",
                                x.name,
                                x.status != y.status,
                                x.headers != y.headers,
                                x.body != y.body,
                                r(x).map(|t| (t.1, t.2, t.3)),
                                r(y).map(|t| (t.1, t.2, t.3))
                            );
                            break;
                        }
                    }
                }
            }
        }
        println!(
            "export: {} bytes, {} notes; re-import identical (secrets aside): {same}",
            export.json.len(),
            export.notes.len()
        );
    }
}

fn strip_auth(a: &Auth) -> Auth {
    let mut a = a.clone();
    oxide_core::secrets::take_auth_secrets(&mut a);
    a
}

type Flat = Vec<(
    String,
    oxide_core::RequestSpec,
    Vec<oxide_core::collection::Example>,
)>;

fn requests(c: &Collection) -> Flat {
    let mut out = Vec::new();
    c.for_each_request(|p, r| {
        let mut spec = r.spec.clone();
        take_secrets(&mut spec);
        out.push((
            format!("{}/{}", p.join("/"), r.name),
            spec,
            r.examples.clone(),
        ));
    });
    out
}
