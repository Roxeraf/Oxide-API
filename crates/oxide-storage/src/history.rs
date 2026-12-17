//! Request history in SQLite.
//!
//! Each entry stores the request *as edited* (with `{{variables}}` unresolved),
//! so values coming from environments, secret or not, never reach the
//! database. Literal secrets typed into the request (auth fields, sensitive
//! headers and query parameters) are removed before writing and listed in
//! `redacted`. Response bodies are not stored.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oxide_core::model::{Body, RequestSpec};
use oxide_core::secrets::take_secrets;
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryLimits {
    pub max_entries: u32,
    pub max_age: Duration,
    /// Request bodies above this size are dropped from the entry.
    pub max_body_bytes: usize,
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self {
            max_entries: 1000,
            max_age: Duration::from_secs(30 * 24 * 3600),
            max_body_bytes: 256 * 1024,
        }
    }
}

/// What happened when a request was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Response {
        status: u16,
        duration: Duration,
        size: u64,
    },
    Failed {
        error: String,
        duration: Duration,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: i64,
    /// Milliseconds since the Unix epoch.
    pub at_ms: i64,
    pub environment: Option<String>,
    pub collection_request_id: Option<String>,
    pub spec: RequestSpec,
    pub outcome: Outcome,
    /// Slots whose literal values were removed, plus `body` if the body was dropped.
    pub redacted: Vec<String>,
}

/// Search metadata from the sanitized history record.
pub struct HistorySummary {
    pub id: i64,
    pub at_ms: i64,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub environment: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("history database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("history entry could not be encoded: {0}")]
    Encode(#[from] serde_json::Error),
}

pub struct History {
    conn: Mutex<Connection>,
    limits: HistoryLimits,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS history (
    id INTEGER PRIMARY KEY,
    at_ms INTEGER NOT NULL,
    environment TEXT,
    request_id TEXT,
    method TEXT NOT NULL,
    url TEXT NOT NULL,
    status INTEGER,
    error TEXT,
    duration_ms INTEGER NOT NULL,
    response_bytes INTEGER,
    spec TEXT NOT NULL,
    redacted TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS history_at ON history(at_ms);
";

impl History {
    pub fn open(path: &Path, limits: HistoryLimits) -> Result<Self, HistoryError> {
        Self::init(Connection::open(path)?, limits)
    }

    pub fn open_in_memory(limits: HistoryLimits) -> Result<Self, HistoryError> {
        Self::init(Connection::open_in_memory()?, limits)
    }

    fn init(conn: Connection, limits: HistoryLimits) -> Result<Self, HistoryError> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        conn.pragma_update(None, "user_version", 1)?;
        let h = Self {
            conn: Mutex::new(conn),
            limits,
        };
        h.prune(now_ms())?;
        Ok(h)
    }

    /// Records a sent request. Returns the stored entry as it was written.
    pub fn record(
        &self,
        spec: &RequestSpec,
        environment: Option<&str>,
        request_id: Option<&str>,
        outcome: Outcome,
    ) -> Result<HistoryEntry, HistoryError> {
        self.record_at(now_ms(), spec, environment, request_id, outcome)
    }

    fn record_at(
        &self,
        at_ms: i64,
        spec: &RequestSpec,
        environment: Option<&str>,
        request_id: Option<&str>,
        outcome: Outcome,
    ) -> Result<HistoryEntry, HistoryError> {
        let (spec, redacted) = self.sanitize(spec);
        let json = serde_json::to_string(&spec)?;
        let (status, error, duration, size) = match &outcome {
            Outcome::Response {
                status,
                duration,
                size,
            } => (Some(*status), None, *duration, Some(*size)),
            Outcome::Failed { error, duration } => (None, Some(error.as_str()), *duration, None),
        };
        let id = {
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO history (at_ms, environment, request_id, method, url, status, error, duration_ms, response_bytes, spec, redacted)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    at_ms,
                    environment,
                    request_id,
                    spec.method.as_str(),
                    spec.url,
                    status,
                    error,
                    duration.as_millis() as i64,
                    size.map(|s| s as i64),
                    json,
                    redacted.join(","),
                ],
            )?;
            conn.last_insert_rowid()
        };
        self.prune(now_ms().max(at_ms))?;
        Ok(HistoryEntry {
            id,
            at_ms,
            environment: environment.map(String::from),
            collection_request_id: request_id.map(String::from),
            spec,
            outcome,
            redacted,
        })
    }

    fn sanitize(&self, spec: &RequestSpec) -> (RequestSpec, Vec<String>) {
        let mut spec = spec.clone();
        let mut redacted: Vec<String> = take_secrets(&mut spec)
            .into_iter()
            .map(|(slot, _)| slot)
            .collect();
        // Documentation is not part of what was sent.
        spec.description.clear();
        let body_len = match &spec.body {
            Body::None => 0,
            Body::Json(s) | Body::Xml(s) | Body::Text(s) | Body::Binary(s) => s.len(),
            Body::FormUrlEncoded(kv) => kv.iter().map(|k| k.name.len() + k.value.len()).sum(),
            Body::Multipart(fields) => fields.iter().map(|f| f.name.len() + f.value.len()).sum(),
        };
        if body_len > self.limits.max_body_bytes {
            spec.body = Body::None;
            redacted.push("body".into());
        }
        (spec, redacted)
    }

    /// Newest first. `query` filters on URL and method (case-insensitive substring).
    pub fn list(&self, limit: u32, query: Option<&str>) -> Result<Vec<HistoryEntry>, HistoryError> {
        let conn = self.conn.lock().unwrap();
        let pattern = query.map(|q| {
            format!(
                "%{}%",
                q.replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            )
        });
        let mut stmt = conn.prepare(&format!(
            "{SELECT} WHERE ?1 IS NULL OR url LIKE ?1 ESCAPE '\\' OR method LIKE ?1 ESCAPE '\\'
             ORDER BY at_ms DESC, id DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![pattern, limit], decode_row)?;
        let mut out = Vec::new();
        for row in rows {
            if let Some(entry) = finish(row?) {
                out.push(entry);
            }
        }
        Ok(out)
    }

    /// Returns metadata for all retained entries without loading request bodies.
    pub fn summaries(&self) -> Result<Vec<HistorySummary>, HistoryError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, at_ms, method, url, status, environment FROM history ORDER BY at_ms DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(HistorySummary {
                id: row.get(0)?,
                at_ms: row.get(1)?,
                method: row.get(2)?,
                url: row.get(3)?,
                status: row.get(4)?,
                environment: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn get(&self, id: i64) -> Result<Option<HistoryEntry>, HistoryError> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(&format!("{SELECT} WHERE id = ?1"), [id], decode_row)
            .optional()?;
        Ok(row.and_then(finish))
    }

    pub fn delete(&self, id: i64) -> Result<(), HistoryError> {
        self.conn
            .lock()
            .unwrap()
            .execute("DELETE FROM history WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), HistoryError> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM history", [])?;
        // Make deleted rows unrecoverable from the file's free pages.
        conn.execute_batch("VACUUM")?;
        Ok(())
    }

    pub fn len(&self) -> Result<u64, HistoryError> {
        let n: i64 =
            self.conn
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))?;
        Ok(n as u64)
    }

    pub fn is_empty(&self) -> Result<bool, HistoryError> {
        Ok(self.len()? == 0)
    }

    fn prune(&self, now_ms: i64) -> Result<(), HistoryError> {
        let conn = self.conn.lock().unwrap();
        let cutoff = now_ms - self.limits.max_age.as_millis() as i64;
        conn.execute("DELETE FROM history WHERE at_ms < ?1", [cutoff])?;
        conn.execute(
            "DELETE FROM history WHERE id NOT IN (SELECT id FROM history ORDER BY at_ms DESC, id DESC LIMIT ?1)",
            [self.limits.max_entries],
        )?;
        Ok(())
    }
}

const SELECT: &str = "SELECT id, at_ms, environment, request_id, status, error, duration_ms, response_bytes, spec, redacted FROM history";

fn decode_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(HistoryEntry, String)> {
    let status: Option<u16> = row.get(4)?;
    let error: Option<String> = row.get(5)?;
    let duration = Duration::from_millis(row.get::<_, i64>(6)?.max(0) as u64);
    let size: Option<i64> = row.get(7)?;
    let spec_json: String = row.get(8)?;
    let redacted: String = row.get(9)?;
    Ok((
        HistoryEntry {
            id: row.get(0)?,
            at_ms: row.get(1)?,
            environment: row.get(2)?,
            collection_request_id: row.get(3)?,
            spec: RequestSpec::new(oxide_core::Method::Get, String::new()),
            outcome: match status {
                Some(status) => Outcome::Response {
                    status,
                    duration,
                    size: size.unwrap_or(0).max(0) as u64,
                },
                None => Outcome::Failed {
                    error: error.unwrap_or_default(),
                    duration,
                },
            },
            redacted: redacted
                .split(',')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
        },
        spec_json,
    ))
}

/// Decodes the stored request; entries that no longer decode are skipped.
fn finish((mut entry, json): (HistoryEntry, String)) -> Option<HistoryEntry> {
    match serde_json::from_str(&json) {
        Ok(spec) => {
            entry.spec = spec;
            Some(entry)
        }
        Err(e) => {
            tracing::warn!(id = entry.id, error = %e, "unreadable history entry skipped");
            None
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxide_core::model::{Auth, KeyValue, Method};

    fn ok(status: u16) -> Outcome {
        Outcome::Response {
            status,
            duration: Duration::from_millis(12),
            size: 34,
        }
    }

    #[test]
    fn records_without_secrets() {
        let h = History::open_in_memory(HistoryLimits::default()).unwrap();
        let mut spec = RequestSpec::new(Method::Post, "{{base_url}}/orders");
        spec.auth = Auth::Bearer {
            token: "literal-token".into(),
        };
        spec.headers = vec![
            KeyValue::new("X-Api-Key", "{{key}}"),
            KeyValue::new("Cookie", "sid=abc"),
        ];
        spec.body = Body::Json("{\"a\":1}".into());
        let e = h.record(&spec, Some("Staging"), None, ok(201)).unwrap();
        assert_eq!(e.redacted, vec!["auth.token", "header.cookie"]);

        let list = h.list(10, None).unwrap();
        assert_eq!(list.len(), 1);
        let got = &list[0];
        assert_eq!(got.environment.as_deref(), Some("Staging"));
        assert_eq!(
            got.spec.auth,
            Auth::Bearer {
                token: String::new()
            }
        );
        assert_eq!(got.spec.headers[0].value, "{{key}}");
        assert_eq!(got.spec.headers[1].value, "");
        assert_eq!(got.spec.body, Body::Json("{\"a\":1}".into()));
        assert_eq!(got.outcome, ok(201));

        let summaries = h.summaries().unwrap();
        assert_eq!(summaries.len(), 1);
        let summary = &summaries[0];
        assert_eq!(summary.id, e.id);
        assert_eq!(summary.at_ms, e.at_ms);
        assert_eq!(summary.method, "POST");
        assert_eq!(summary.url, e.spec.url);
        assert_eq!(summary.status, Some(201));
        assert_eq!(summary.environment.as_deref(), Some("Staging"));

        // Nothing secret anywhere in the database file contents.
        let conn = h.conn.lock().unwrap();
        let all: String = conn
            .query_row(
                "SELECT group_concat(spec || url || redacted) FROM history",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            !all.contains("literal-token") && !all.contains("sid=abc"),
            "{all}"
        );
    }

    #[test]
    fn limits_and_search() {
        let limits = HistoryLimits {
            max_entries: 3,
            max_age: Duration::from_secs(3600),
            max_body_bytes: 8,
        };
        let h = History::open_in_memory(limits).unwrap();
        let now = now_ms();
        let mut big = RequestSpec::new(Method::Put, "https://a.test/big");
        big.body = Body::Text("0123456789".into());
        h.record_at(
            now - 7_200_000,
            &RequestSpec::new(Method::Get, "https://a.test/old"),
            None,
            None,
            ok(200),
        )
        .unwrap();
        assert_eq!(h.len().unwrap(), 0, "older than max_age");
        for i in 0..4 {
            h.record_at(
                now + i,
                &RequestSpec::new(Method::Get, format!("https://a.test/{i}")),
                None,
                None,
                ok(200),
            )
            .unwrap();
        }
        let e = h.record_at(
            now + 10,
            &big,
            None,
            Some("req-1"),
            Outcome::Failed {
                error: "Connection refused".into(),
                duration: Duration::from_millis(3),
            },
        );
        let e = e.unwrap();
        assert_eq!(e.redacted, vec!["body"]);
        assert_eq!(h.len().unwrap(), 3);
        let summaries = h.summaries().unwrap();
        assert_eq!(summaries[0].id, e.id);
        assert_eq!(summaries[0].status, None);
        assert_eq!(
            summaries
                .iter()
                .map(|row| row.url.as_str())
                .collect::<Vec<_>>(),
            ["https://a.test/big", "https://a.test/3", "https://a.test/2"]
        );
        let list = h.list(10, None).unwrap();
        let urls: Vec<&str> = list.iter().map(|e| e.spec.url.as_str()).collect();
        assert_eq!(
            urls,
            ["https://a.test/big", "https://a.test/3", "https://a.test/2"]
        );
        assert_eq!(list[0].spec.body, Body::None);
        assert_eq!(list[0].collection_request_id.as_deref(), Some("req-1"));
        assert!(matches!(list[0].outcome, Outcome::Failed { .. }));

        assert_eq!(h.list(10, Some("PUT")).unwrap().len(), 1);
        assert_eq!(h.list(10, Some("/3")).unwrap().len(), 1);
        assert_eq!(
            h.list(10, Some("%")).unwrap().len(),
            0,
            "wildcards are literal"
        );
        assert_eq!(
            h.get(list[1].id).unwrap().unwrap().spec.url,
            "https://a.test/3"
        );
        h.delete(list[1].id).unwrap();
        assert_eq!(h.len().unwrap(), 2);
        h.clear().unwrap();
        assert!(h.is_empty().unwrap());
    }

    #[test]
    fn reopens_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        {
            let h = History::open(&path, HistoryLimits::default()).unwrap();
            h.record(
                &RequestSpec::new(Method::Get, "https://a.test"),
                None,
                None,
                ok(204),
            )
            .unwrap();
        }
        let h = History::open(&path, HistoryLimits::default()).unwrap();
        assert_eq!(h.list(5, None).unwrap()[0].outcome, ok(204));
    }
}
