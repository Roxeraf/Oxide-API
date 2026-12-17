//! Oxide API core: the request model, `{{variable}}` resolution and response
//! formatting. No I/O and no UI dependencies, so the desktop app, a future
//! CLI and a future MCP server can all share it.

pub mod collection;
pub mod curl;
pub mod format;
pub mod json_tree;
pub mod model;
pub mod openapi;
pub mod postman;
pub mod resolve;
pub mod secrets;
pub mod text_index;
pub mod vars;
pub mod workflow;

pub use model::{
    ApiKeyLocation, Auth, Body, ClientAuthentication, FormField, KeyValue, Method, OAuth2,
    OAuth2Grant, RequestSettings, RequestSpec, TokenPlacement,
};
pub use resolve::{
    ResolveError, ResolvedBody, ResolvedHeader, ResolvedOAuth2, ResolvedPart, ResolvedRequest,
    resolve, resolve_oauth2, resolve_with_token,
};
pub use vars::{UnresolvedVariables, Variables};
