# ADR 0095: The Rust server answers the client, and the TypeScript server is a part behind it

Status: accepted (Rust port, step 8 of [ADR 0089](0089-agent-tools-5-all-rust.md))

## Context

ADR 0089 puts the MCP transport last, because the TypeScript transport calls the moved pieces. The groups of the port now finish their tools side by side, and each tool that leaves TypeScript would otherwise be proven once behind the TypeScript server and a second time behind the Rust one. Users must notice nothing: their client's configuration names `hoi4-agent-tools` or `dist/bin/stdio.js`, on Windows, macOS and Linux.

## Decision

**`hoi4-engine mcp` is the server.** It is a command of the engine binary the package already ships and checks, not a second program: the package stays its size, and the release and container builds stay as they are. The npm command starts it with the client's own pipes. Where no engine binary runs (no bundled platform, an older binary in `HOI4_ENGINE`), the TypeScript server answers alone, as before.

**Rust answers what it can prove, TypeScript the rest.** Rust answers the handshake, the tool list with its schemas, the prompts, resource templates, stored artifacts, the server status, pings, unknown methods and tools, and calls with wrong arguments. The TypeScript server runs as a child process (`dist/bin/node-part.js`) for everything else: the tools not yet ported, calls with a request key, background tasks, the skill resources of a mod and sessions of the 2026 protocol. It starts with the first message that needs it, gets the client's handshake replayed, and its messages go to the client unchanged. So progress, cancellation, tasks and requests to the client are its own. A configuration with plugins gives it the whole session, because a plugin is a TypeScript module.

**One place names what is left.** `engine/crates/server/src/node_part.rs` holds the list of tools the TypeScript part answers. A tool leaves the list in the commit that proves its `tool.<name>` operation equal. A test fails when a tool has neither.

**The surface is recorded, not retyped.** `scripts/export-node-surface.ts` writes the tool list, texts and input schemas of the TypeScript server into a fixture the Rust server embeds, with every refinement named. A test compares the recording with the TypeScript server, and another runs about ten thousand argument cases against both. The configuration file is checked with the same recorded schema.

## Consequences

- Until the list is empty, a session that calls a tool runs both processes. A session that never calls one runs only the Rust server and the small starter.
- Two things need a decision before the TypeScript part can go: what replaces plugins written in JavaScript, and the HTTP server. `hoi4-engine http` runs the Rust transport, but a tool that is still in TypeScript cannot answer behind it, and OAuth needs a signature library. The npm command stays on TypeScript until then.
