# Collection authentication, paths and attachments

## Collection authentication

Click the collection name in the sidebar. Its arrow expands or collapses the
request tree. **Authentication**, **Variables** and **Documentation** have
one shared Save action. Choose **OAuth 2.0 → Password** for a provider using
the password grant and put its access-token endpoint in **Token endpoint**.
Auth fields can reference collection and environment variables, such as
`{{baseUrl}}/mgmt/auth/v1/login/` or `{{username}}`. The **Advanced settings**
section contains the client credentials placement and access-token placement.
**Fetch token** tests the token exchange. Requests set to **Inherit** use the
nearest folder or collection authentication.

## Path variables

For a request URL such as `{{baseUrl}}/orders/:orderId` or
`{{baseUrl}}/orders/{orderId}`, open **Params → Path variables**, or use the
**Path** button beside the URL. Enter `1042` for `orderId` to send a request to
`/orders/1042`. A path value can reference a separate collection or environment
variable, for example `{{sampleOrder}}`. The **Resolved URL** uses the same
substitution and encoding as Send, with sensitive values hidden.

## Attachments

- Use **Body → Multipart → Add files…** when the endpoint accepts
  `multipart/form-data`. Give each file row the field name specified by the
  API, for example `document`. To send several files with the same field name,
  use that name on each row. **Add field** adds text alongside the files.
  Use **Content-Type** on a row when the API expects a specific MIME type for
  that part, such as `application/json` for JSON metadata. The request supplies
  the multipart boundary automatically.
- Use **Body → File → Choose…** when the whole request body should be the
  bytes of a single file.

Requests store file paths. Oxide reads the named files at send time. For an
imported Postman request with paths from another machine, reselect the files
in Oxide.


## Cookie sessions

The desktop app remembers cookies in memory for the request's origin (scheme,
host and port). Cookie path, expiry and Secure attributes still apply.
Cookies can be used after redirects on the same origin and in other tabs.
Use **Workspace → Clear session cookies** to start a new session. Quitting the
app also ends the session. The CLI and MCP server do not reuse desktop cookies.

## Postman migration

Importing a collection or environment with an existing name creates a numbered
copy. The import preview lists the new name and which missing variables a
pending environment can supply. Select that environment after import.
GraphQL is converted to a JSON body with the query and its original variable
templates. Multipart keeps the Content-Type assigned to each part.

Postman variables with recognized credential names, such as `password` and
`clientSecret`, are treated as secrets on import. Recognized credential fields
in JSON examples and sensitive response headers are redacted before examples
are saved or exported. Review example bodies for secrets in arbitrary text or
under custom field names before sharing.
