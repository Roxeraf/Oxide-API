# Request workflows

Open **Workspace → Run workflow…** to edit or open a JSON workflow. Oxide uses
the environment shown in the dialog and resolves each named saved request
with its collection and folder authentication. Use **Save JSON…** to share
the same workflow with the CLI.

```json
{
  "steps": [
    {
      "collection": "Shop API",
      "request": "Orders/Create order",
      "status": 201,
      "capture": { "order_id": "/id" }
    },
    {
      "collection": "Shop API",
      "request": "Orders/Get order",
      "status": 200,
      "equals": { "/status": "created" }
    }
  ]
}
```

The example assumes the second saved request uses `{{order_id}}`, for example
as a path parameter value. Steps can refer to a request by exact name, full
folder path, or ID. `status` defaults to any 2xx outcome. `equals` and `capture`
use JSON Pointer. A failed request or assertion stops the workflow. Captured
values exist in memory for that run and are omitted from its report.

```sh
oxide workflow workflow.json --env Staging
```

In CI, the command returns a nonzero exit code when a step fails.

## Imported specifications and browser auth

The desktop and CLI import OpenAPI 3 JSON or YAML. The desktop import preview
shows import notes before writing a collection. JSON response shape checks use
the schema for the returned status, a matching status class, or the default
schema. The checks cover object fields, required fields, types, arrays, enums
and allOf. Local references are resolved during import. Recursive and external
references are reported in the preview.

For OAuth 2.0 browser login, register a loopback redirect with the provider.
The example default is `http://127.0.0.1:8789/oauth/callback`. In the Oxide Auth
tab, choose **OAuth 2.0 → Browser login**, enter the authorization and token
endpoints, client ID and redirect URL, then choose **Sign in with browser**.
Oxide uses an S256 challenge and keeps issued tokens in the desktop session.
The CLI and MCP run in separate processes with their own in-memory token cache.

## Open tabs and compare requests

**Tabs** shows all open requests with their collections and status. Search by
request name, collection or HTTP method. **Ctrl+Shift+K** opens the same
list (**⌘⇧K** on macOS). Pinned tabs stay at the start of the strip while the
rest scroll independently.

Use the **Request / Compare** switch in the toolbar. **Add request** lets you
select up to four open tabs. **Ctrl+Enter** on a workspace search result also
adds it to the comparison. **Send all** runs the selected requests concurrently
in the active environment.

Each comparison panel has a full-width URL field. Hover over the field to see
long URLs. **Open request** or clicking a tab switches to the single-request view.
Switch back to **Compare** to resume the same selection and responses. Removing a
panel keeps its request tab open.

For a response diff, right-click an entry in **History** and choose **Use
response as reference**. Open a tab with a new response and choose
**Workspace → Response diff…**. Text and JSON snapshots up to 256 KiB are retained
in the current app session. The history database stores the response metadata.
