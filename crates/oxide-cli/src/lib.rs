//! Oxide API on the command line and as an MCP server: the shared pieces.
//! The `oxide` binary (`main.rs`) is the command line around them.

pub mod guard;
pub mod library;
pub mod mcp;
pub mod send;
pub mod tools;
