//! MCP transport: stdio, Streamable HTTP, authentication, Origin and Host checks, grants, limits,
//! session isolation and the protocol gate (packet P15, ADR 0089 step 8).
//!
//! Ported from `src/hoi4_agent_tools/mcp/transports/`, `src/hoi4_agent_tools/mcp/security/` and
//! the HTTP part of `src/hoi4_agent_tools/core/configuration.ts`; each file names its source in
//! its header and in this crate's `PROVENANCE.md`. `front` is the stdio
//! server of `hoi4-engine mcp`; `node_part` names what still runs in TypeScript. The HTTP
//! transport runs only in this crate's tests.

pub mod arguments;
pub mod auth;
pub mod config;
pub mod error;
pub mod event_store;
pub mod front;
pub mod grants;
pub mod headers;
pub mod http;
pub mod jsonrpc;
pub mod limits;
pub mod node_part;
pub mod progress;
pub mod protocol;
pub mod random;
pub mod refinements;
mod refinements_super;
pub mod resources;
pub mod server_record;
pub mod service;
pub mod session;
pub mod shaping;
pub mod stdio;
pub mod workspace;
pub mod zod;

use hoi4_core::ops::Registry;

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through.
/// The transport is the server itself, not an operation, so it adds none.
pub fn register(registry: &mut Registry) {
    let _ = registry;
}
