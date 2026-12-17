//! Reading files referenced by a request body (binary bodies and multipart
//! file fields) right before the request is sent.

use std::path::{Path, PathBuf};

use oxide_core::{ResolvedBody, ResolvedPart};

use crate::error::{FailureKind, HttpError, Phase};

/// Files larger than this are not sent (they would be held in memory).
pub const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;

/// A body ready for reqwest: every file read.
#[derive(Clone, Debug)]
pub(crate) enum SendBody {
    None,
    Bytes {
        content: Vec<u8>,
        content_type: Option<&'static str>,
    },
    Multipart(Vec<SendPart>),
}

#[derive(Clone, Debug)]
pub(crate) enum SendPart {
    Text {
        name: String,
        value: String,
        content_type: String,
    },
    File {
        name: String,
        file_name: String,
        content: Vec<u8>,
        content_type: String,
    },
}

/// Reads the files a body refers to.
pub(crate) async fn prepare(body: &ResolvedBody) -> Result<SendBody, HttpError> {
    Ok(match body {
        ResolvedBody::None => SendBody::None,
        ResolvedBody::Bytes {
            content,
            content_type,
        } => SendBody::Bytes {
            content: content.clone(),
            content_type: *content_type,
        },
        ResolvedBody::File { path, content_type } => SendBody::Bytes {
            content: read(path).await?,
            // The generic default is replaced by a type matching the file.
            content_type: content_type.map(|ct| {
                if ct == "application/octet-stream" {
                    mime_for(path)
                } else {
                    ct
                }
            }),
        },
        ResolvedBody::Multipart(parts) => {
            let mut out = Vec::with_capacity(parts.len());
            for p in parts {
                out.push(match p {
                    ResolvedPart::Text {
                        name,
                        value,
                        content_type,
                    } => SendPart::Text {
                        content_type: content_type.clone(),
                        name: name.clone(),
                        value: value.clone(),
                    },
                    ResolvedPart::File {
                        name,
                        path,
                        content_type,
                    } => SendPart::File {
                        name: name.clone(),
                        file_name: path
                            .file_name()
                            .map(|f| f.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "file".into()),
                        content: read(path).await?,
                        content_type: if content_type.is_empty() {
                            mime_for(path).into()
                        } else {
                            content_type.clone()
                        },
                    },
                });
            }
            SendBody::Multipart(out)
        }
    })
}

/// Postman on Windows writes paths like `/C:/Users/...`; turn them into `C:/Users/...`.
fn native_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    let b = s.as_bytes();
    if cfg!(windows) && b.len() > 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        return PathBuf::from(&s[1..]);
    }
    path.to_path_buf()
}

async fn read(path: &Path) -> Result<Vec<u8>, HttpError> {
    let path = native_path(path);
    let unreadable = |title: &str, detail: String| {
        let mut e =
            HttpError::new(FailureKind::FileUnreadable, Phase::Prepare, title).explain(format!(
                "The request body needs the file {}. No network connection was attempted.",
                path.display()
            ));
        e.chain.push(detail);
        e
    };
    let meta = tokio::fs::metadata(&path).await.map_err(|e| {
        let title = if e.kind() == std::io::ErrorKind::NotFound {
            "File not found"
        } else {
            "File not readable"
        };
        unreadable(title, e.to_string())
            .hint("Choose the file again in the Body tab. Paths from another computer (e.g. a Postman export from Windows) do not exist here.")
    })?;
    if !meta.is_file() {
        return Err(unreadable(
            "Not a file",
            format!("{} is a directory", path.display()),
        ));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(unreadable(
            "File too large",
            format!(
                "{} bytes; at most {} MB can be sent",
                meta.len(),
                MAX_FILE_BYTES / 1024 / 1024
            ),
        ));
    }
    tokio::fs::read(&path)
        .await
        .map_err(|e| unreadable("File not readable", e.to_string()))
}

/// A content type from the file extension; `application/octet-stream` if unknown.
pub(crate) fn mime_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "json" => "application/json",
        "xml" => "application/xml",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_types() {
        assert_eq!(mime_for(Path::new("/x/A.JPG")), "image/jpeg");
        assert_eq!(mime_for(Path::new("data")), "application/octet-stream");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn missing_file_is_reported_before_sending() {
        let body = ResolvedBody::File {
            path: "/definitely/not/here.bin".into(),
            content_type: Some("application/octet-stream"),
        };
        let err = prepare(&body).await.unwrap_err();
        assert_eq!(err.kind, FailureKind::FileUnreadable);
        assert_eq!(err.phase, Phase::Prepare);
        assert_eq!(err.title, "File not found");
    }
}
