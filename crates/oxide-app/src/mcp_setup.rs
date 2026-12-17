//! Local MCP setup for the CLI shipped next to the desktop executable.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt as _, process::Command, time::timeout};

const SERVER_NAME: &str = "oxide";
const CONFIG_LIMIT: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Client {
    Desktop,
    Code,
}

impl Client {
    pub fn title(self) -> &'static str {
        match self {
            Self::Desktop => "Claude Desktop",
            Self::Code => "Claude Code",
        }
    }

    pub fn config_path(self) -> Option<PathBuf> {
        match self {
            Self::Desktop if cfg!(any(windows, target_os = "macos")) => {
                dirs::config_dir().map(|dir| dir.join("Claude/claude_desktop_config.json"))
            }
            Self::Desktop => None,
            Self::Code => std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(dirs::home_dir)
                .map(|dir| dir.join(".claude.json")),
        }
    }
}

#[derive(Clone)]
pub struct Launch {
    program: String,
    args: [String; 4],
}

impl Launch {
    pub fn discover(data_dir: Option<&Path>) -> Result<Self, String> {
        let directory = data_dir.ok_or("Oxide could not find its workspace data folder.")?;
        let directory = std::path::absolute(directory)
            .map_err(|error| format!("Could not locate the workspace data folder. {error}"))?;
        let exe = if cfg!(windows) { "oxide.exe" } else { "oxide" };
        let cli = std::env::current_exe()
            .map_err(|error| format!("Could not locate the Oxide installation. {error}"))?
            .with_file_name(exe);
        if !cli.is_file() {
            return Err(format!(
                "Install the Oxide API package that includes {exe}."
            ));
        }
        let text = |path: PathBuf| {
            path.into_os_string().into_string().map_err(|_| {
                "Oxide's installation and data paths must be representable in JSON.".to_owned()
            })
        };
        Ok(Self {
            program: text(cli)?,
            args: [
                "--data-dir".into(),
                text(directory)?,
                "mcp".into(),
                "--read-only".into(),
            ],
        })
    }

    fn entry(&self, client: Client) -> Value {
        let mut entry = json!({"command": self.program, "args": self.args});
        if client == Client::Code {
            entry["type"] = json!("stdio");
        }
        entry
    }

    pub async fn test(&self) -> Result<(), String> {
        timeout(Duration::from_secs(8), self.handshake())
            .await
            .map_err(|_| "The local server did not respond within eight seconds.".to_owned())?
    }

    async fn handshake(&self) -> Result<(), String> {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let mut child = command
            .spawn()
            .map_err(|error| format!("Could not start Oxide MCP. {error}"))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or("Could not open the MCP input pipe.")?;
        stdin
            .write_all(concat!(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"Oxide API","version":"1"}}}"#,
                "\n",
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                "\n",
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
                "\n",
            ).as_bytes())
            .await
            .map_err(|error| format!("Could not send the MCP handshake. {error}"))?;
        drop(stdin);
        let output = child
            .wait_with_output()
            .await
            .map_err(|error| format!("Could not read the MCP reply. {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "The local MCP server exited with {}.",
                output.status
            ));
        }

        let mut initialized = false;
        let mut tools_ready = false;
        for line in output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let reply: Value = serde_json::from_slice(line)
                .map_err(|_| "Oxide received an invalid MCP response.")?;
            match reply["id"].as_u64() {
                Some(1) => {
                    initialized = reply["result"]["serverInfo"]["name"] == "oxide-api";
                }
                Some(2) => {
                    if let Some(tools) = reply["result"]["tools"].as_array() {
                        tools_ready = tools.iter().any(|tool| tool["name"] == "list_collections")
                            && !tools.iter().any(|tool| tool["name"] == "save_request");
                    }
                }
                _ => {}
            }
        }
        if !initialized || !tools_ready {
            return Err("The local server did not offer Oxide's read-only MCP tools.".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Registration {
    Missing,
    Configured,
    Existing,
}

pub fn inspect(client: Client, path: &Path, launch: &Launch) -> io::Result<Registration> {
    let (_, config) = read_config(path)?;
    Ok(registration(&config, &launch.entry(client)))
}

pub fn configure(client: Client, path: &Path, launch: &Launch, connect: bool) -> io::Result<()> {
    let (original, mut config) = read_config(path)?;
    let entry = launch.entry(client);
    match (connect, registration(&config, &entry)) {
        (true, Registration::Configured) | (false, Registration::Missing) => return Ok(()),
        (_, Registration::Existing) => {
            return Err(io::Error::other(
                "This client already has a different Oxide entry.",
            ));
        }
        (true, Registration::Missing) => {
            if config.get("mcpServers").is_none() {
                config["mcpServers"] = json!({});
            }
            config["mcpServers"][SERVER_NAME] = entry;
        }
        (false, Registration::Configured) => {
            config["mcpServers"]
                .as_object_mut()
                .expect("validated MCP map")
                .remove(SERVER_NAME);
        }
    }

    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing config folder"))?;
    fs::create_dir_all(dir)?;
    let mut pending = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(pending.as_file_mut(), &config)?;
    pending.write_all(b"\n")?;
    pending.as_file().sync_all()?;
    if let Some(original) = original {
        if read_config(path)?.0.as_ref() != Some(&original) {
            return Err(io::Error::other(
                "The client changed its configuration. Please try again.",
            ));
        }
        pending.persist(path)?;
    } else {
        pending.persist_noclobber(path)?;
    }
    Ok(())
}

fn registration(config: &Value, entry: &Value) -> Registration {
    match config["mcpServers"].get(SERVER_NAME) {
        None => Registration::Missing,
        Some(existing) if existing == entry => Registration::Configured,
        Some(_) => Registration::Existing,
    }
}

fn read_config(path: &Path) -> io::Result<(Option<String>, Value)> {
    match fs::symlink_metadata(path) {
        Ok(info) if !info.is_file() => {
            return Err(io::Error::other(
                "The client configuration must be a regular file.",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((None, json!({}))),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let mut text = String::new();
    File::open(path)?
        .take(CONFIG_LIMIT + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > CONFIG_LIMIT {
        return Err(io::Error::other(
            "The client configuration is too large to edit.",
        ));
    }
    let config: Value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text))
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid JSON at line {}.", error.line()),
            )
        })?;
    if !config.is_object()
        || config
            .get("mcpServers")
            .is_some_and(|servers| !servers.is_object())
    {
        return Err(io::Error::other(
            "The client configuration has an invalid MCP server list.",
        ));
    }
    Ok((Some(text), config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn launch() -> Launch {
        Launch {
            program: "C:\\Programs\\Oxide API\\oxide.exe".into(),
            args: [
                "--data-dir",
                "C:\\User data\\Oxide API",
                "mcp",
                "--read-only",
            ]
            .map(String::from),
        }
    }

    #[test]
    fn config_round_trip_preserves_other_client_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude.json");
        let before = json!({
            "theme": "light",
            "mcpServers": {"other": {"command": "other"}}
        });
        fs::write(&path, before.to_string()).unwrap();
        let launch = launch();
        assert_eq!(
            inspect(Client::Code, &path, &launch).unwrap(),
            Registration::Missing
        );
        configure(Client::Code, &path, &launch, true).unwrap();
        assert_eq!(
            inspect(Client::Code, &path, &launch).unwrap(),
            Registration::Configured
        );
        assert_eq!(
            read_config(&path).unwrap().1["mcpServers"]["oxide"]["type"],
            "stdio"
        );
        configure(Client::Code, &path, &launch, false).unwrap();
        assert_eq!(read_config(&path).unwrap().1, before);
    }

    #[test]
    fn invalid_config_and_existing_entry_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claude_desktop_config.json");
        for text in [
            "{ invalid",
            r#"{"mcpServers":{"oxide":{"command":"other"}}}"#,
        ] {
            fs::write(&path, text).unwrap();
            assert!(configure(Client::Desktop, &path, &launch(), true).is_err());
            assert!(configure(Client::Desktop, &path, &launch(), false).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }
}
