//! The tool layer of the focus tools: what `tool.focus_inspect`, `tool.focus_render` and
//! `tool.focus_rewrite` answer.
//!
//! No operation is registered yet. The layer reads the workspace scan through
//! [`sources::FocusSources`]; the scan snapshot that implements it (`hoi4_engine::snapshot`) is
//! written on `rust/server`, and a tool is wired only once it is complete.

pub mod focus_inspect;
pub mod presentation;
pub mod sources;
pub mod support;
