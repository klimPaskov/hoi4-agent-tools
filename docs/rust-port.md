# Rust port: how the groups work together

The goal is ADR 0089: every tool answered by the Rust engine, then the server itself in Rust. This page is for whoever works on a port branch. It is deleted when the port is merged into main.

## Start from what exists

Most of the Rust code is already written. It was saved on 17 December without being built, and each group branch below starts with the code of its tools. Never write a module again before you have looked for it in `engine/crates/`.

The work on a branch, in this order:

1. Make it build. Commit `engine/Cargo.lock` with the dependencies the crate names.
2. Bring it up to date. The code follows main of 10 December. `git log b55a8aad..origin/main -- <TypeScript paths of your tools>` shows what changed since, and every one of those changes belongs in the Rust version.
3. Prove equal output, tool by tool (see below).
4. Wire the tool to the engine and delete its TypeScript in the same commit.

## Who owns what

| Branch                     | Tools                                                                                                                                                                                                                              | Rust                                           | TypeScript                                                                                                                                                                                       |
| -------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `rust/probability-jobs`    | probability_analyze, probability_inspect, job_inspect, job_cancel                                                                                                                                                                  | `probability`, `jobs`                          | `probability/`, `core/job-*`                                                                                                                                                                     |
| `rust/reference-tests`     | reference_search, reference_read, reference_context, source_lookup, mod_index, skill, localisation_inspect, idea_inspect, system_inspect, unit_inspect, asset_inspect, impact_inspect, mechanic_test, scenario_test, package_check | `reference`, `impact`                          | `reference/` without the files of `rust/health`, `system/`, `impact/`, `mechanic/`, `scenario-suite/`, `package-check/`, `core/impact-*`                                                         |
| `rust/health`              | script_validate, mod_health, script_guard, error_log, explain_error                                                                                                                                                                | `health`                                       | `script-validation`, `mod-health`, `script-guard`, `error-log`, `error-explain`, `known-mistakes`, `idea-keys`, `closure`, `event-popups`, `player-text` in `reference/`, `core/engine-check.ts` |
| `rust/focus`               | focus_inspect, focus_render, focus_rewrite                                                                                                                                                                                         | `focus-write`, `focus`                         | `focus/`                                                                                                                                                                                         |
| `rust/gui`                 | gui_inspect, gui_render, gui_rewrite, tech_render, event_render                                                                                                                                                                    | `gui`, `preview`, `texture`                    | `gui/`, `technology/render.ts`, `event/render.ts`, `event/layout.ts`, `event/window*`                                                                                                            |
| `rust/map`                 | map_inspect, map_rewrite with every operation                                                                                                                                                                                      | `map`                                          | `map/`                                                                                                                                                                                           |
| `rust/events-localisation` | event_inspect, decision_inspect (start code in `rust/event-inspect`)                                                                                                                                                               | `event`, `decision`, `conditions`              | `event/`, `decision/`                                                                                                                                                                            |
| `rust/writers`             | the apply side of every `*_write` tool; the plans are in Rust already                                                                                                                                                              | `script-write`, `txn`                          | `*/write-*`, `ideas/`, `characters/`, `country/`, `oob/`, `common-write/`, `localisation/`, `script-write/`                                                                                      |
| `rust/compat-assets`       | compat_check, tech_inspect                                                                                                                                                                                                         | `reference/src/compat.rs`, `tech`              | `reference/compat*`, `technology/` without render                                                                                                                                                |
| `rust/server`              | the MCP server: stdio and HTTP, schemas, workspaces, result shaping, prompts, resources                                                                                                                                            | `server`, `cli`, `core`, `engine/src/snapshot` | `mcp/`, `schemas/`, the rest of `core/`                                                                                                                                                          |

Rows that start after the tool groups:

| Part                                         | Owner           | Waits for                                               |
| -------------------------------------------- | --------------- | ------------------------------------------------------- |
| Background tasks and jobs in the Rust server | `rust/server`   | the job store of `rust/probability-jobs`                |
| Skill resources                              | `rust/server`   | `skill` of `rust/reference-tests`                       |
| `src/bin/setup.ts`                           | `rust/server`   | nothing, last                                           |
| Plugins                                      | stay JavaScript | the server starts Node only when a plugin is configured |

The next release has the Rust server in front: each finished tool is answered in Rust, the rest by TypeScript behind it. The server without Node comes later and is not rushed.

The order of value is the time agents lose today: `script_validate` first (issue 430), then `gui_inspect` and `gui_render` (issue 429), then `compat_check`, then the rest.

A file outside your row is read only. When you need a change there, make the smallest one in its own commit and name it in the pull request text.

Shared parts, already on `rust/port`: the condition model (`hoi4-conditions`), canonical JSON, diagnostics and the operation registry (`hoi4-core`), the artifact store (`hoi4-artifacts`), the journaled writer (`hoi4-txn`). Use them, do not copy them.

## The pattern

- One MCP tool is one engine operation `tool.<name>`: `hoi4.focus_inspect` is `tool.focus_inspect`. The request is `hoi4_core::tool::ToolRequest` (checked arguments, resolved workspace). The answer is the operation result before MCP shaping: `status`, `code`, `workspaceId`, the lists, `validation`, `blockers`, `data`.
- Each tool has its own file in its crate, for example `engine/crates/focus-write/src/tool/focus_inspect.rs`, with `pub fn register(registry: &mut Registry)`. The `register` of the crate calls these, one line each, sorted by name. `crates/cli/src/serve.rs` calls every crate already and stays untouched, so two groups never edit the same line.
- The engine publishes artifacts through `hoi4-artifacts` and applies edits through `hoi4-txn`. A writer still writes everything or refuses.
- On the TypeScript side the tool calls its operation with `callEngineOperation` (`core/engine-operation.ts`), without a fallback. A missing engine is `ENGINE_UNAVAILABLE`.
- Refusal codes, messages, suggestions, limits, order of lists and diagnostics are part of the answer and stay the same. The job metadata key is `io.github.hoopsmc/hoi4-agent-tools/job`, older Rust code has the former owner name.
- A known fault that has an open pull request (render faults, map faults) is not copied. Note it, and take the repaired TypeScript as the reference once it is merged.

## Done means

1. Same input, same output. The group's parity script in `scripts/*-parity.ts` compares the TypeScript answer with the engine answer for every mode and option on the fixtures, with at least one refused call for each refusal code. It reports the full number of differences, and that number is 0. Ignore only times, absolute paths and the version. A picture is equal when its decoded pixels are. A difference that stays needs a reason in the pull request text.
2. The existing tests of the tool pass unchanged in what they expect. Unit tests of a deleted TypeScript module move to Rust in the same commit.
3. It is clearly faster. The port exists for speed, so a tool that is equal but slower, or only as fast, is not done.
   - Measured against the released TypeScript version on two sizes: the small fixtures, and a mod with about 40,000 files (`npm run bench -- --compare --filler 40000`, generated). The first call, and the repeated call after one changed file. Wall time and memory.
   - Every call that takes more than two seconds today is at least three times faster. No call is slower beyond measuring noise, the tiny ones included: start, handshake, tool list.
   - When it is not, find the cause (a folder walked again, a file read twice, large JSON between Node and Rust, a lost cache), repair it and measure again. A missing gain is not explained away.
   - Until every tool is ported, the Rust server passes calls on to the TypeScript part. That way in between must not slow those tools down, and it is measured too.
   - The table goes into the release notes, with the numbers as they are.
   - Real mods are measured only on a private machine and never named here.
4. The TypeScript path and everything only it used are deleted, the parity script too once its last tool is merged. The tool descriptions, `docs/tools.md` and a `changelog.d/` line are up to date.
5. The quick check is green.

A tool that is not done stays on TypeScript. Never merge half a tool, and never raise a limit or loosen a test to get there.

## The quick check

Every push to `rust/<group>` runs `.github/workflows/rust-port.yml` on Linux: format, clippy with warnings denied, the Rust tests of the changed crates, types and lint, and the test files in `.github/rust-port/tests/<group>.txt` (one path per line, yours to edit) plus every test file you changed. The full matrix runs only for `rust/port`.

A commit whose message contains `[night]` starts the long run instead: every step in one job, none stops another, with the comparison, the benchmark on both sizes, the machine's own repairs as a patch, and the result as a comment on the pull request.

Each run of the quick check keeps the resolved `Cargo.lock` as its artifact `cargo-lock`. Without Cargo on your machine, take it from there: `gh run download <run> -n cargo-lock -D engine`.

The account runs at most 20 jobs at a time and shares them with other projects, so a check can wait in the queue for an hour. On a machine that can build, run the same things there, push every finished step, and do not wait for the check:

```sh
cd engine && cargo fmt --all && cargo clippy --release -p <crate> --all-targets -- -D warnings && cargo test --release -p <crate>
npx vitest run $(cat .github/rust-port/tests/<group>.txt)
```

## Branch and pull request

- Formatting needs no build: `rustup run 1.97.1 rustfmt --edition 2024 --config-path engine/rustfmt.toml engine/crates/<crate>/src/lib.rs` before every commit.
- Fetch `rust/<group>` and work on it. Do not merge the older `at5-*` and `claude/port-*` branches, their content is already in the group branches as clean commits.
- Merge `origin/rust/port` into your branch at least before each hand-over. When `Cargo.lock` conflicts, take the one of `rust/port` and let Cargo add yours. Never force push.
- The draft pull request into `rust/port` exists already, its text is your brief. Keep the section State true: tools done with the proof, the tool in work and its next step, what is open, faults found. Somebody else must be able to go on from it alone.
- As soon as one tool is done, comment "ready: <tool>" on the pull request. Finished tools are merged one after the other, so keep every commit about one tool.
- Commit messages are plain text about the change, without credit lines for tools, and without names or paths of private projects.
