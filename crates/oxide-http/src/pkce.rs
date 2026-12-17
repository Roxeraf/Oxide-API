//! Browser authorization using a loopback callback, state, and an S256 challenge.

use std::{io, net::Ipv4Addr, time::Duration};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use oxide_core::ResolvedOAuth2;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

pub struct BrowserLogin {
    listener: std::net::TcpListener,
    redirect: Url,
    authorization: Url,
    state: String,
    verifier: String,
}

fn nonce() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

impl BrowserLogin {
    pub fn bind(config: &ResolvedOAuth2) -> Result<Self, String> {
        let mut authorization = config
            .authorization_url
            .clone()
            .ok_or("Missing authorization URL.")?;
        let redirect = config.redirect_url.clone().ok_or("Missing callback URL.")?;
        let port = redirect
            .port()
            .ok_or("Enter an explicit loopback callback port.")?;
        if redirect.host_str() != Some("127.0.0.1") {
            return Err("The callback must use 127.0.0.1.".into());
        }
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .map_err(|error| format!("Could not open callback port {port}. {error}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| error.to_string())?;
        let verifier = nonce();
        let state = nonce();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let reserved = [
            "response_type",
            "client_id",
            "redirect_uri",
            "state",
            "code_challenge",
            "code_challenge_method",
            "scope",
        ];
        let extra: Vec<_> = authorization
            .query_pairs()
            .into_owned()
            .filter(|(name, _)| !reserved.contains(&name.as_str()))
            .collect();
        authorization.set_query(None);
        let mut query = authorization.query_pairs_mut();
        query.extend_pairs(extra);
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &config.client_id)
            .append_pair("redirect_uri", redirect.as_str())
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        if !config.scope.trim().is_empty() {
            query.append_pair("scope", &config.scope);
        }
        drop(query);
        Ok(Self {
            listener,
            redirect,
            authorization,
            state,
            verifier,
        })
    }

    pub fn browser_url(&self) -> &Url {
        &self.authorization
    }

    pub async fn completion(self, cancel: CancellationToken) -> Result<(String, String), String> {
        let listener = TcpListener::from_std(self.listener).map_err(|error| error.to_string())?;
        let callback = async {
            loop {
                let (mut stream, _) = listener.accept().await.map_err(|error| error.to_string())?;
                let result = tokio::time::timeout(
                    Duration::from_secs(3),
                    read_callback(&mut stream, &self.redirect, &self.state),
                )
                .await;
                let accepted = matches!(result, Ok(Ok(Some(_))));
                let message = if accepted {
                    "Oxide received the authorization response. Return to the app."
                } else {
                    "This callback did not match the pending Oxide login."
                };
                let response = format!(
                    "HTTP/1.1 {}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{message}",
                    if accepted {
                        "200 OK"
                    } else {
                        "400 Bad Request"
                    },
                    message.len()
                );
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    stream.write_all(response.as_bytes()),
                )
                .await;
                if let Ok(Ok(Some(result))) = result {
                    return result.map(|code| (code, self.verifier));
                }
            }
        };
        tokio::select! {
            _ = cancel.cancelled() => Err("Browser login cancelled.".into()),
            result = tokio::time::timeout(Duration::from_secs(180), callback) =>
                result.map_err(|_| "Browser login expired.".to_owned())?,
        }
    }
}

async fn read_callback(
    stream: &mut TcpStream,
    redirect: &Url,
    state: &str,
) -> io::Result<Option<Result<String, String>>> {
    let mut buffer = [0; 8192];
    let mut length = 0;
    while length < buffer.len() {
        let n = stream.read(&mut buffer[length..]).await?;
        if n == 0 {
            break;
        }
        length += n;
        if buffer[..length].contains(&b'\n') {
            break;
        }
    }
    let Ok(line) = std::str::from_utf8(&buffer[..length]) else {
        return Ok(None);
    };
    let mut fields = line.lines().next().unwrap_or("").split_ascii_whitespace();
    if fields.next() != Some("GET") {
        return Ok(None);
    }
    let Some(target) = fields
        .next()
        .filter(|target| target.starts_with('/') && !target.starts_with("//"))
    else {
        return Ok(None);
    };
    let Ok(url) = redirect.join(target) else {
        return Ok(None);
    };
    if url.path() != redirect.path() || url.origin() != redirect.origin() {
        return Ok(None);
    }
    let params: Vec<_> = url.query_pairs().collect();
    let states: Vec<_> = params.iter().filter(|(key, _)| key == "state").collect();
    if states.len() != 1 || states[0].1 != state {
        return Ok(None);
    }
    if params.iter().any(|(key, _)| key == "error") {
        return Ok(Some(Err("The provider declined the browser login.".into())));
    }
    let codes: Vec<_> = params
        .iter()
        .filter(|(key, value)| key == "code" && !value.is_empty())
        .collect();
    Ok((codes.len() == 1).then(|| Ok(codes[0].1.to_string())))
}
