//! `oxide`: Oxide API on the command line, and as an MCP server for AI agents.
//!
//! Works on the same data directory as the desktop app (collections,
//! environments, history; secrets in the OS credential store).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use oxide_core::format::{human_duration, human_size};
use oxide_core::postman::{ExportOptions, PostmanError};

use oxide_cli::guard::{self, Policy};
use oxide_cli::library::Library;
use oxide_cli::send::{Ctx, Overrides, SendResult};
use oxide_cli::{mcp, tools};

#[derive(Parser)]
#[command(
    name = "oxide",
    version,
    about = "Oxide API from the command line and as an MCP server for AI agents"
)]
struct Cli {
    /// Data directory (default: the desktop app's, or OXIDE_DATA_DIR).
    #[arg(long, global = true, env = "OXIDE_DATA_DIR")]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List collections.
    #[command(alias = "ls")]
    Collections,
    /// List the requests of a collection.
    Requests {
        collection: String,
        /// Only requests whose path, method or URL contains this text.
        #[arg(long, short)]
        filter: Option<String>,
    },
    /// Show a saved request (secret values hidden).
    Show {
        collection: String,
        request: String,
        #[arg(long)]
        json: bool,
    },
    /// List environments and their variables (secret values hidden).
    Envs,
    /// Send a saved request.
    Run {
        collection: String,
        request: String,
        #[command(flatten)]
        send: SendArgs,
    },
    /// Send an ad-hoc request, e.g. `oxide send GET '{{base}}/health' -c Shop`.
    Send {
        method: String,
        url: String,
        /// Collection whose variables are used.
        #[arg(long, short)]
        collection: Option<String>,
        #[command(flatten)]
        send: SendArgs,
    },
    /// Print a saved request as a cURL command ({{variables}} are not resolved).
    Curl { collection: String, request: String },
    /// Recently sent requests.
    History {
        filter: Option<String>,
        #[arg(long, short, default_value_t = 20)]
        limit: u32,
    },
    /// Execute a declarative saved-request workflow.
    Workflow {
        file: PathBuf,
        #[arg(long, short)]
        env: Option<String>,
        #[arg(long)]
        allow_production_writes: bool,
    },
    /// Import Postman collections and environments (JSON) or OpenAPI 3.
    Import {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Export a collection (or a folder of it) in Postman format, without credentials.
    Export {
        collection: String,
        /// Only this folder ("Orders/Returns").
        #[arg(long)]
        folder: Option<String>,
        /// Output file (default: stdout).
        #[arg(long, short)]
        output: Option<PathBuf>,
        /// Leave out saved example responses.
        #[arg(long)]
        no_examples: bool,
    },
    /// Run the MCP server for AI agents (Claude, ChatGPT, …). stdio by default.
    Mcp(McpArgs),
}

#[derive(Args)]
struct SendArgs {
    /// Environment name or id ("none" for none). Default: the one selected in the app.
    #[arg(long, short)]
    env: Option<String>,
    /// Set a {{variable}}: name=value (repeatable).
    #[arg(long = "var", value_name = "NAME=VALUE")]
    vars: Vec<String>,
    /// Path variable value: name=value (repeatable).
    #[arg(long = "path", value_name = "NAME=VALUE")]
    path_vars: Vec<String>,
    /// Query parameter: name=value (repeatable, replaces a saved one).
    #[arg(long = "query", short = 'q', value_name = "NAME=VALUE")]
    query: Vec<String>,
    /// Header: "Name: value" (repeatable, replaces a saved one).
    #[arg(long = "header", short = 'H', value_name = "NAME: VALUE")]
    headers: Vec<String>,
    /// Body text, or @file to read it from a file.
    #[arg(long, short = 'd')]
    body: Option<String>,
    /// Body type: json, text, xml, form or none (default: the request's, or detected).
    #[arg(long)]
    body_type: Option<String>,
    /// Override the method.
    #[arg(long = "method", short = 'X', id = "method_override")]
    method: Option<String>,
    /// Override the URL.
    #[arg(long = "url", id = "url_override")]
    url: Option<String>,
    #[arg(long)]
    timeout_ms: Option<u64>,
    /// Print status line and headers (to stderr) before the body.
    #[arg(long, short = 'i')]
    include: bool,
    /// Print the whole result as JSON.
    #[arg(long)]
    json: bool,
    /// Exit with 22 when the status is 400 or higher.
    #[arg(long)]
    fail: bool,
    /// Show secret values in the output instead of ‹redacted›.
    #[arg(long)]
    show_secrets: bool,
    /// Allow requests that change data against production environments.
    #[arg(long)]
    allow_production_writes: bool,
    /// Maximum characters of the body printed.
    #[arg(long, default_value_t = 2_000_000)]
    max_chars: usize,
}

#[derive(Args)]
struct McpArgs {
    /// Serve Streamable HTTP on this address (e.g. 127.0.0.1:8765) instead of stdio.
    #[arg(long, value_name = "ADDR")]
    http: Option<SocketAddr>,
    /// Token clients must send (Bearer or as /mcp/<token>). Default: a random one.
    #[arg(long, env = "OXIDE_MCP_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// No token (only allowed on a loopback address).
    #[arg(long, conflicts_with = "token")]
    no_token: bool,
    /// Browser origins allowed to call the HTTP server besides localhost (repeatable).
    #[arg(long = "allow-origin")]
    allow_origins: Vec<String>,
    /// Let agents create and change saved requests (save_request tool).
    #[arg(long)]
    allow_edits: bool,
    /// Only GET, HEAD and OPTIONS requests.
    #[arg(long)]
    read_only: bool,
    /// Let agents send requests that change data to production environments.
    #[arg(long)]
    allow_production_writes: bool,
}

fn split_pair(s: &str, sep: char) -> Result<(String, String), String> {
    s.split_once(sep)
        .map(|(k, v)| (k.trim().to_string(), v.trim_start().to_string()))
        .filter(|(k, _)| !k.is_empty())
        .ok_or_else(|| format!("\"{s}\" is not NAME{sep}VALUE"))
}

fn pairs(list: &[String], sep: char) -> Result<BTreeMap<String, String>, String> {
    list.iter().map(|s| split_pair(s, sep)).collect()
}

impl SendArgs {
    fn overrides(&self) -> Result<Overrides, String> {
        let body = match &self.body {
            None => None,
            Some(b) => Some(match b.strip_prefix('@') {
                Some(path) => std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?,
                None => b.clone(),
            }),
        };
        Ok(Overrides {
            method: self.method.clone(),
            url: self.url.clone(),
            variables: pairs(&self.vars, '=')?,
            path_variables: pairs(&self.path_vars, '=')?,
            query: pairs(&self.query, '=')?,
            headers: pairs(&self.headers, ':')?,
            body: body.map(serde_json::Value::String),
            body_type: self.body_type.clone(),
            timeout_ms: self.timeout_ms,
        })
    }
}

fn data_dir(cli: &Cli) -> Result<PathBuf, String> {
    cli.data_dir
        .clone()
        .or_else(oxide_storage::default_data_dir)
        .ok_or_else(|| "No data directory; pass --data-dir.".into())
}

fn ctx(lib: Arc<Library>, policy: Policy, redact: bool) -> Ctx {
    Ctx {
        lib,
        engine: Arc::new(oxide_http::HttpEngine::new(
            oxide_http::EngineConfig::default(),
        )),
        tokens: Arc::new(oxide_http::TokenCache::new()),
        policy,
        redact,
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let default_level = if matches!(cli.command, Command::Mcp(_)) {
        "info"
    } else {
        "warn"
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("OXIDE_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_level)),
        )
        .init();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    match runtime.block_on(run(cli)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<ExitCode, String> {
    let dir = data_dir(&cli)?;
    let lib = Arc::new(Library::open(&dir));
    let quiet_notes = matches!(cli.command, Command::Mcp(_));
    if !quiet_notes {
        for n in &lib.notes {
            tracing::warn!("{n}");
        }
    }
    let mut out = std::io::stdout().lock();
    match cli.command {
        Command::Collections => {
            let cols = lib.collections();
            if cols.is_empty() {
                eprintln!(
                    "No collections in {}. Import some with `oxide import <file.json>`.",
                    dir.display()
                );
            }
            for c in cols {
                let auth = match &c.auth {
                    oxide_core::Auth::None | oxide_core::Auth::Inherit => String::new(),
                    a => format!("  [{}]", a.label()),
                };
                let _ = writeln!(
                    out,
                    "{:<40} {:>4} requests{auth}",
                    c.name,
                    c.request_count()
                );
            }
        }
        Command::Requests { collection, filter } => {
            let c = lib.collection(&collection)?;
            let f = filter.map(|f| f.to_lowercase());
            for (path, r) in Library::requests(&c) {
                let line = format!("{:<7} {path}    {}", r.spec.method.as_str(), r.spec.url);
                if f.as_ref().is_none_or(|f| line.to_lowercase().contains(f)) {
                    let _ = writeln!(out, "{line}");
                }
            }
        }
        Command::Show {
            collection,
            request,
            json,
        } => {
            let found = lib.request(&collection, &request)?;
            let mut v = tools::describe(&found);
            let env = lib.environment(None).ok().flatten();
            let vars = Library::variables(Some(&found.collection), env.as_ref());
            guard::Redactor::new(&vars, Some(&found.collection), Vec::new()).json_strings(&mut v);
            if json {
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&v).unwrap_or_default()
                );
            } else {
                print_request(&mut out, &v);
            }
        }
        Command::Envs => {
            if lib.environments.is_empty() {
                eprintln!("No environments.");
            }
            for e in &lib.environments {
                let selected = if lib.default_environment.as_deref() == Some(e.id.as_str()) {
                    "  (selected in the app)"
                } else {
                    ""
                };
                let _ = writeln!(out, "{}{selected}", e.name);
                for v in &e.vars {
                    let value = if v.secret {
                        guard::REDACTED
                    } else {
                        v.value.as_str()
                    };
                    let off = if v.enabled { "" } else { "  (off)" };
                    let _ = writeln!(out, "  {} = {value}{off}", v.name);
                }
            }
        }
        Command::Run {
            collection,
            request,
            send,
        } => {
            let c = ctx(lib, cli_policy(&send), !send.show_secrets);
            let p = c.prepare_saved(
                &collection,
                &request,
                send.env.as_deref(),
                &send.overrides()?,
            )?;
            let r = c.send(p, send.max_chars).await?;
            return Ok(print_result(&mut out, &r, &send));
        }
        Command::Send {
            method,
            url,
            collection,
            send,
        } => {
            let c = ctx(lib, cli_policy(&send), !send.show_secrets);
            let p = c.prepare_adhoc(
                &method,
                &url,
                collection.as_deref(),
                send.env.as_deref(),
                &send.overrides()?,
            )?;
            let r = c.send(p, send.max_chars).await?;
            return Ok(print_result(&mut out, &r, &send));
        }
        Command::Curl {
            collection,
            request,
        } => {
            let found = lib.request(&collection, &request)?;
            let mut spec = found.request.spec.clone();
            spec.auth = found.effective_auth();
            let _ = writeln!(out, "{}", oxide_core::curl::export(&spec));
        }
        Command::History { filter, limit } => {
            let h = lib.history.as_ref().ok_or("History is not available.")?;
            for e in h
                .list(limit, filter.as_deref())
                .map_err(|e| e.to_string())?
            {
                let outcome = match &e.outcome {
                    oxide_storage::Outcome::Response {
                        status, duration, ..
                    } => {
                        // History keeps whole milliseconds.
                        let t = if duration.as_millis() == 0 {
                            "<1 ms".to_string()
                        } else {
                            human_duration(*duration)
                        };
                        format!("{status}  {t}")
                    }
                    oxide_storage::Outcome::Failed { error, .. } => format!("failed: {error}"),
                };
                let _ = writeln!(
                    out,
                    "{:<7} {}  →  {outcome}",
                    e.spec.method.as_str(),
                    e.spec.url
                );
            }
        }
        Command::Workflow {
            file,
            env,
            allow_production_writes,
        } => {
            let source = std::fs::read_to_string(&file).map_err(|error| error.to_string())?;
            let workflow = oxide_core::workflow::Workflow::parse(&source)?;
            let environment = lib.environment(env.as_deref())?;
            let collections = lib.collections();
            let plan = workflow.prepare(&collections, environment.as_ref())?;
            let trusted = guard::trusted_hosts(&collections, environment.as_ref());
            let policy = Policy {
                read_only: false,
                allow_production_writes,
            };
            let context = ctx(lib, policy.clone(), true);
            let result = oxide_http::workflow::run(
                plan,
                &context.engine,
                &context.tokens,
                oxide_http::CancellationToken::new(),
                |step, vars| {
                    let collection = collections.iter().find(|c| c.id == step.collection_id);
                    policy.check_write(&step.spec, collection, environment.as_ref())?;
                    guard::check_destination(&step.spec, vars, &trusted)
                },
            )
            .await;
            for step in result.steps {
                let status = step
                    .status
                    .map_or_else(|| "—".into(), |status| status.to_string());
                let _ = writeln!(
                    out,
                    "{} / {} · {} · {}",
                    step.collection, step.request, status, step.detail
                );
            }
            return Ok(if result.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Command::Import { files } => {
            let mut failed = false;
            for f in files {
                match import_one(&lib, &f) {
                    Ok(lines) => lines.iter().for_each(|l| {
                        let _ = writeln!(out, "{l}");
                    }),
                    Err(e) => {
                        failed = true;
                        eprintln!("{}: {e}", f.display());
                    }
                }
            }
            if failed {
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::Export {
            collection,
            folder,
            output,
            no_examples,
        } => {
            let c = lib.collection(&collection)?;
            let options = ExportOptions {
                include_examples: !no_examples,
            };
            let export = match folder {
                None => oxide_core::postman::export_collection_with(&c, options),
                Some(f) => {
                    let path = folder_path(&c, &f)?;
                    oxide_core::postman::export_folder(&c, &path, options)
                        .ok_or_else(|| format!("No folder \"{f}\" in \"{}\"", c.name))?
                }
            };
            match output {
                Some(path) => {
                    std::fs::write(&path, &export.json)
                        .map_err(|e| format!("{}: {e}", path.display()))?;
                    eprintln!("Exported to {} (credentials left empty).", path.display());
                }
                None => {
                    let _ = writeln!(out, "{}", export.json);
                }
            }
            for n in export.notes {
                match n.location.as_str() {
                    "" => eprintln!("note: {}", n.message),
                    at => eprintln!("note: {at}: {}", n.message),
                }
            }
        }
        Command::Mcp(args) => {
            drop(out);
            return serve_mcp(lib, args).await.map(|()| ExitCode::SUCCESS);
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cli_policy(send: &SendArgs) -> Policy {
    Policy {
        read_only: false,
        allow_production_writes: send.allow_production_writes,
    }
}

/// Index path of a folder given as "A/B".
fn folder_path(c: &oxide_core::collection::Collection, path: &str) -> Result<Vec<usize>, String> {
    let mut items = &c.items;
    let mut out = Vec::new();
    for name in path.split('/').map(str::trim).filter(|n| !n.is_empty()) {
        let ix = items
            .iter()
            .position(|i| matches!(i, oxide_core::collection::Item::Folder(f) if f.name.eq_ignore_ascii_case(name)))
            .ok_or_else(|| format!("No folder \"{name}\" in \"{}\"", c.name))?;
        out.push(ix);
        let oxide_core::collection::Item::Folder(f) = &items[ix] else {
            unreachable!()
        };
        items = &f.items;
    }
    Ok(out)
}

fn import_one(lib: &Library, path: &std::path::Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    let openapi = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"))
        || serde_json::from_str::<serde_json::Value>(&text)
            .is_ok_and(|value| value.get("openapi").is_some());
    let imported = if openapi {
        Ok(oxide_core::openapi::import(&text)?)
    } else {
        oxide_core::postman::import_collection(&text)
    };
    match imported {
        Ok(mut imp) => {
            let name = oxide_core::postman::import_copy_name(
                &imp.collection.name,
                lib.collections().iter().map(|c| c.name.as_str()),
            );
            if name != imp.collection.name {
                lines.push(format!(
                    "  {} already exists. Importing as {name}.",
                    imp.collection.name
                ));
                imp.collection.name.clone_from(&name);
            }
            let count = imp.collection.request_count();
            for n in lib.save_collection(imp.collection)? {
                lines.push(format!("  note: {n}"));
            }
            lines.insert(
                0,
                format!("Imported collection \"{name}\" ({count} requests). Scripts are not run."),
            );
            lines.extend(imp.notes.iter().map(|n| match n.location.as_str() {
                "" => format!("  {}", n.message),
                at => format!("  {at}: {}", n.message),
            }));
        }
        Err(PostmanError::NotACollection) => {
            let mut env = oxide_core::postman::import_environment(&text).map_err(|_| {
                "neither a Postman collection nor a Postman environment".to_string()
            })?;
            let name = oxide_core::postman::import_copy_name(
                &env.name,
                lib.files
                    .load_environments()
                    .0
                    .iter()
                    .map(|e| e.name.as_str()),
            );
            if name != env.name {
                lines.push(format!(
                    "  {} already exists. Importing as {name}.",
                    env.name
                ));
                env.name = name;
            }
            let notes = lib
                .files
                .save_environment(&env)
                .map_err(|e| e.to_string())?;
            lines.push(format!(
                "Imported environment \"{}\" ({} variables).",
                env.name,
                env.vars.len()
            ));
            lines.extend(notes.iter().map(|n| format!("  note: {}", n.message)));
        }
        Err(e) => return Err(e.to_string()),
    }
    Ok(lines)
}

fn print_request(out: &mut impl std::io::Write, v: &serde_json::Value) {
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let _ = writeln!(out, "{}  ({})", s("path"), s("id"));
    let _ = writeln!(out, "{} {}", s("method"), s("url"));
    for (title, key) in [
        ("Path variables", "path_variables"),
        ("Query", "query"),
        ("Headers", "headers"),
    ] {
        let list = v[key].as_array().cloned().unwrap_or_default();
        if !list.is_empty() {
            let _ = writeln!(out, "{title}:");
            for kv in list {
                let off = if kv["enabled"] == false {
                    "  (off)"
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "  {} = {}{off}",
                    kv["name"].as_str().unwrap_or_default(),
                    kv["value"].as_str().unwrap_or_default()
                );
            }
        }
    }
    let _ = writeln!(
        out,
        "Auth: {} (from {})",
        v["auth"]["type"].as_str().unwrap_or_default(),
        v["auth"]["from"].as_str().unwrap_or_default()
    );
    if !v["body"].is_null() {
        let _ = writeln!(
            out,
            "Body ({}):",
            v["body"]["type"].as_str().unwrap_or_default()
        );
        match v["body"].get("content").and_then(|c| c.as_str()) {
            Some(c) => {
                let _ = writeln!(out, "{c}");
            }
            None => {
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&v["body"]).unwrap_or_default()
                );
            }
        }
    }
    let docs = s("documentation");
    if !docs.is_empty() {
        let _ = writeln!(out, "\n{docs}");
    }
    if let Some(ex) = v["examples"].as_array().filter(|e| !e.is_empty()) {
        let _ = writeln!(out, "\nExamples:");
        for e in ex {
            let _ = writeln!(
                out,
                "  {}. {} ({})",
                e["number"],
                e["name"].as_str().unwrap_or_default(),
                e["status"]
            );
        }
    }
}

fn print_result(out: &mut impl std::io::Write, r: &SendResult, args: &SendArgs) -> ExitCode {
    if args.json {
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(r).unwrap_or_default()
        );
    }
    match r {
        SendResult::Response(resp) => {
            if !args.json {
                if args.include {
                    eprintln!(
                        "{} {}  ·  {}  ·  {}  ·  {}",
                        resp.status,
                        resp.reason.as_deref().unwrap_or_default(),
                        human_duration(std::time::Duration::from_secs_f64(resp.time_ms / 1000.0)),
                        human_size(resp.size_bytes as u64),
                        resp.http_version
                    );
                    for (k, v) in &resp.headers {
                        eprintln!("{k}: {v}");
                    }
                    eprintln!();
                }
                let _ = writeln!(out, "{}", resp.body);
                for n in &resp.notes {
                    eprintln!("note: {n}");
                }
            }
            if args.fail && resp.status >= 400 {
                if !args.include && !args.json {
                    eprintln!(
                        "{} {}",
                        resp.status,
                        resp.reason.as_deref().unwrap_or_default()
                    );
                }
                return ExitCode::from(22);
            }
            ExitCode::SUCCESS
        }
        SendResult::Failed(f) => {
            if !args.json {
                eprintln!("{} failed: {}", f.failed_in, f.error);
                if !f.explanation.is_empty() {
                    eprintln!("{}", f.explanation);
                }
                for h in &f.hints {
                    eprintln!("  - {h}");
                }
            }
            ExitCode::FAILURE
        }
    }
}

async fn serve_mcp(lib: Arc<Library>, args: McpArgs) -> Result<(), String> {
    for n in &lib.notes {
        tracing::warn!("{n}");
    }
    let policy = Policy {
        read_only: args.read_only,
        allow_production_writes: args.allow_production_writes,
    };
    let server = Arc::new(mcp::Server {
        tools: tools::Tools {
            ctx: Arc::new(ctx(lib.clone(), policy, true)),
            allow_edits: args.allow_edits && !args.read_only,
        },
    });
    tracing::info!(
        collections = lib.collections().len(),
        environments = lib.environments.len(),
        edits = args.allow_edits,
        read_only = args.read_only,
        production_writes = args.allow_production_writes,
        "Oxide API MCP server ready"
    );
    match args.http {
        None => mcp::serve_stdio(server).await.map_err(|e| e.to_string()),
        Some(addr) => {
            if args.no_token && !addr.ip().is_loopback() {
                return Err(
                    "--no-token is only allowed on a loopback address (127.0.0.1 / ::1).".into(),
                );
            }
            let token = if args.no_token {
                None
            } else {
                Some(args.token.unwrap_or_else(|| {
                    format!(
                        "{}{}",
                        uuid::Uuid::new_v4().simple(),
                        uuid::Uuid::new_v4().simple()
                    )
                }))
            };
            mcp::serve_http(server, addr, token, args.allow_origins)
                .await
                .map_err(|e| e.to_string())
        }
    }
}
