//! Oxide API core: the request model, `{{variable}}` resolution and response
//! formatting. No I/O and no UI dependencies, so the desktop app, a future
//! CLI and a future MCP server can all share it.

pub mod collection;
pub mod curl;
pub mod format;
pub mod json_tree;
pub mod model;
pub mod postman;
pub mod resolve;
pub mod secrets;
pub mod text_index;
pub mod vars;

pub use model::{ApiKeyLocation, Auth, Body, KeyValue, Method, RequestSettings, RequestSpec};
pub use resolve::{ResolveError, ResolvedBody, ResolvedHeader, ResolvedRequest, resolve};
pub use vars::{UnresolvedVariables, Variables};
