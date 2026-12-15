use std::io;
use std::path::Path;

/// File-name stem for a display name: lowercase ASCII letters, digits and
/// dashes, never empty and never a reserved Windows device name.
pub fn slug(name: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut dash = false;
    for c in name.chars() {
        let c = match c {
            'ä' | 'Ä' => Some("ae"),
            'ö' | 'Ö' => Some("oe"),
            'ü' | 'Ü' => Some("ue"),
            'ß' => Some("ss"),
            _ => None,
        }
        .map(str::to_string)
        .unwrap_or_else(|| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase().to_string()
            } else {
                String::new()
            }
        });
        if c.is_empty() {
            dash = !out.is_empty();
        } else {
            if dash {
                out.push('-');
                dash = false;
            }
            out.push_str(&c);
        }
        if out.len() >= 60 {
            break;
        }
    }
    if out.is_empty() {
        out = fallback.to_string();
    }
    const RESERVED: &[&str] = &[
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
        "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    if RESERVED.contains(&out.as_str()) {
        out.push_str("-1");
    }
    out
}

/// Returns `base` or `base-2`, `base-3`, ... whichever `taken` does not contain.
pub fn unique(base: String, taken: &mut Vec<String>) -> String {
    let mut candidate = base.clone();
    let mut n = 2;
    while taken.iter().any(|t| t.eq_ignore_ascii_case(&candidate)) {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    taken.push(candidate.clone());
    candidate
}

/// Writes `content` unless the file already holds exactly that, via a
/// temporary file and rename so a crash never leaves a half-written file.
pub fn write_if_changed(path: &Path, content: &str) -> io::Result<bool> {
    if let Ok(existing) = std::fs::read(path)
        && existing == content.as_bytes()
    {
        return Ok(false);
    }
    let tmp = path.with_extension("tmp~");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

/// Refuses files above `limit` bytes before reading them.
pub fn read_limited(path: &Path, limit: u64) -> io::Result<String> {
    let len = std::fs::metadata(path)?.len();
    if len > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file is {len} bytes, more than the {limit} byte limit"),
        ));
    }
    std::fs::read_to_string(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slug("List orders", "x"), "list-orders");
        assert_eq!(slug("  Größe / Übersicht ", "x"), "groesse-uebersicht");
        assert_eq!(slug("GET /v1/{id}", "x"), "get-v1-id");
        assert_eq!(slug("///", "request"), "request");
        assert_eq!(slug("CON", "x"), "con-1");
        let mut taken = vec![];
        assert_eq!(unique("a".into(), &mut taken), "a");
        assert_eq!(unique("a".into(), &mut taken), "a-2");
        assert_eq!(unique("A".into(), &mut taken), "A-3");
    }
}
