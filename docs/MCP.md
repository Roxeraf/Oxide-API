# CLI and MCP server

`oxide` is the command-line client and the MCP server of Oxide API. It works on
the same data as the desktop app: collections, environments, the credentials in
the OS credential store, history and the environment selected in the app.

```bash
cargo install --path crates/oxide-cli     # installs the `oxide` binary
```

## CLI

```bash
oxide collections                          # list collections (alias: ls)
oxide requests "Shop" -f orders            # requests of a collection, filtered
oxide show "Shop" "List orders"            # a saved request, secrets as ‹redacted›
oxide envs                                 # environments and variables
oxide run "Shop" "List orders" -e Dev -i   # send a saved request
oxide run "Shop" "Create order" -d @order.json --fail
oxide send GET '{{base}}/health' -c Shop   # ad-hoc request with a collection's variables and auth
oxide curl "Shop" "List orders"            # print as cURL
oxide history -l 20
oxide import a.postman_collection.json prod.postman_environment.json
oxide export "Shop" --folder Orders -o orders.json
```

Requests are found by id, full path (`Orders/List orders`), exact name, prefix or
part of the name; if several match, they are listed. `run` and `send` accept
`--var`, `--path`, `-q`, `-H`, `-d`, `--body-type`, `-X`, `--url`, `--timeout-ms`.
`--json` prints the whole result as JSON, `--fail` exits with 22 on status ≥ 400.
Output never contains secret values unless `--show-secrets` is given.
`--data-dir` (or `OXIDE_DATA_DIR`) selects another data directory.

## MCP server

`oxide mcp` speaks the [Model Context Protocol](https://modelcontextprotocol.io)
(versions 2025-11-25, 2025-06-18, 2025-03-26 and 2024-11-05) over stdio, or over
Streamable HTTP with `--http`.

### Set up from Oxide

Open **MCP** in the Oxide toolbar. Oxide checks the bundled local server. Choose
**Connect** next to Claude Desktop or Claude Code, then restart that client. The
Claude Code entry applies to your user profile across projects. The connection
uses the same saved workspace as Oxide and allows GET, HEAD and OPTIONS.
**Disconnect** removes the matching entry. Oxide keeps other client settings
and leaves existing, different Oxide entries available for review.

The client starts Oxide's server locally when it needs it. Reconnect in the
client after changes to saved collections or environments so its server
reloads the workspace from disk.

### Available tools

| Tool | What it does |
|------|--------------|
| `list_collections` | Collections with request counts and documentation summary |
| `list_requests` | Requests of a collection (path, method, URL), optional filter |
| `get_request` | Full request: URL, params, headers, body, auth type and where it is inherited from, documentation, examples (secrets hidden) |
| `get_example` | A saved example response |
| `list_environments` | Environments and variables (secret values hidden), which one is selected |
| `send_request` | Send a saved request, with optional overrides (variables, path/query params, headers, body, method, URL, timeout) |
| `send_http` | Send an ad-hoc request, optionally with a collection's variables and auth |
| `recent_history` | Recently sent requests |
| `save_request` | Create or change a saved request (only with `--allow-edits`) |

### Manual setup for Claude Code

`--read-only` allows GET, HEAD and OPTIONS. The client can inspect the
library and send those requests with Oxide's saved authentication.

```bash
claude mcp add --transport stdio oxide -- oxide mcp --read-only
```

With the Windows installer that includes the CLI, register its full path from
PowerShell. If you did not use the default install directory, adjust the path.

```powershell
$oxide = Join-Path $env:LOCALAPPDATA 'Programs\Oxide API\oxide.exe'
claude mcp add --transport stdio oxide -- $oxide mcp --read-only
claude mcp list
```

### Manual setup for Claude Desktop

In `claude_desktop_config.json` (Settings → Developer → Edit Config):

```json
{
  "mcpServers": {
    "oxide": { "command": "/full/path/to/oxide", "args": ["mcp", "--read-only"] }
  }
}
```

Other local MCP clients (Cursor, VS Code, …) are configured the same way: command
`oxide`, argument `mcp`.

### ChatGPT (and other remote connectors, e.g. claude.ai on the web)

ChatGPT connects from OpenAI's servers, so the server must be reachable over
public HTTPS:

```bash
oxide mcp --http 127.0.0.1:8765          # prints the URL and a random token on stderr
```

```bash
cloudflared tunnel --url http://127.0.0.1:8765   # or ngrok, Tailscale Funnel, …
```

In ChatGPT: Settings → Apps & Connectors → Advanced settings → Developer mode on,
then create a connector with the URL `https://<tunnel-host>/mcp/<token>` and
authentication "No authentication" (the token in the path is the secret).
Clients that can send headers can use `https://<tunnel-host>/mcp` with
`Authorization: Bearer <token>` instead. Set a fixed token with `--token` or
`OXIDE_MCP_TOKEN`, otherwise a new one is generated on each start.

Keep the token secret: whoever has it can send the saved requests with your
credentials (within the limits below). Stop the server when it is not needed.

### Options

| Flag | Effect |
|------|--------|
| `--http ADDR` | Streamable HTTP instead of stdio |
| `--token T` / `OXIDE_MCP_TOKEN` | Fixed token (Bearer header or `/mcp/<token>`) |
| `--no-token` | No token; only allowed on a loopback address |
| `--allow-origin O` | Allow a browser origin besides localhost (repeatable) |
| `--read-only` | Only GET, HEAD and OPTIONS |
| `--allow-production-writes` | Allow data-changing requests against production |
| `--allow-edits` | Enable `save_request` |

## Security model

- **Agents never see secrets.** Secret variables, credentials stored with the
  collection or folder auth, OAuth 2.0 tokens and sensitive headers are replaced
  by `‹redacted›` in everything returned: request details, environments, the
  response (headers and body) and error messages. Oxide fills them in only when
  the request is sent.
- **Credentials stay with their hosts.** A request that carries credentials (auth,
  secret variables, literal secrets) is only sent to hosts the saved collections
  already use (as loaded at start), hosts in URL-valued variables and OAuth token
  URLs. An agent cannot send your token to a host of its choosing.
- **Production is protected.** Requests other than GET, HEAD and OPTIONS against an
  environment or collection whose name contains `prod`, `prd` or `live` are
  refused, unless the user started the server (or CLI) with
  `--allow-production-writes`. `--read-only` refuses all writes.
- **No files.** Agents cannot attach local files to requests (file bodies of saved
  requests are sent as saved).
- The HTTP transport checks the token in constant time and refuses browser
  requests from foreign origins (DNS rebinding).
- Pre-request and test scripts are never run.

## Limits

- After `save_request`, restart the desktop app (or reopen the collection): the app
  does not watch the files and could overwrite the change when it saves the same
  collection.
- Secrets typed literally into a URL or a raw body (rather than in a variable or
  auth) are not recognised as secrets.
- There is no interactive confirmation (MCP elicitation) yet: what is refused is
  refused until the user restarts the server with the matching flag.
- Only `initialize`, `ping`, `tools/list` and `tools/call` are implemented
  (resources and prompts lists are empty); the HTTP transport answers with JSON,
  not SSE streams.
