//! MCP server for Bugcrowd's Hacker API and Customer API.
//!
//! Tools are not written by hand. `catalog/*.json` is generated from Bugcrowd's
//! OpenAPI specs by `examples/gen_catalog.rs`, and every entry becomes one tool.

pub mod catalog;
pub mod client;
pub mod server;
