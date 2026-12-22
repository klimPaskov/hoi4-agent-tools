# ADR 0095: Source facts kept between calls

Status: proposed. The cache and its tests are written, not yet built or measured. The decision is accepted once the table in "Proof" is filled.

## Context

ADR 0077 keeps one engine process per server so that what it loaded stays loaded. Most tools do not use it that way yet. `idea_inspect`, `localisation_inspect`, `system_inspect`, `unit_inspect`, `asset_inspect`, `mod_index`, `source_lookup`, `compat_check` and the engine check each start a process of their own, read and parse the game and the mod, answer and end. The operations that do run in the resident engine parse everything again on each request too. Only the interface preview keeps what it read.

The base game alone has about 7,700 script and interface files with 117 MB of text, and 2,200 localisation files with 163 MB. A syntax tree takes several times the size of its text, and a coding agent starts one server per chat. Keeping every tree would cost each open chat gigabytes, which is what ADR 0025 was written to prevent.

## Decision

The engine keeps, per file, the facts a tool takes from it, not the tree. `source_cache::get(step, path, weigh, build)` returns the value of a named step for a file. The step is a pure function of the file's bytes. A tree is the value of a step as well, for tools that need trees of a few files.

1. **When a value is valid.** The file's size and modification time are those it had when it was read, and on Unix its change time too. A file changed less than two seconds before it was read is read once more and compared by SHA-256. A file that changes during the read is answered once and not kept.
2. **What a step may use.** The bytes only. The path, the load order, `replace_path` and the settings are applied by the caller on every call, because the same file can take another place when a mod is added. `Definition::file` is such a place: a step stores definitions without it. The step behind `compat_check` also depends on the vocabulary and on which layer is checked, so it is split before it is kept.
3. **Memory.** One budget per engine, 256 MB until it is measured, set with `HOI4_ENGINE_CACHE_MB`. `0` turns the cache off. When it is full, values that the last two requests did not use make room. When the last two requests need more than the budget, the cache keeps what it has, so a large mod still gets part of the gain instead of none. After ten minutes without a request everything is released, and the process stays.
4. **The commands move to the resident engine.** Each one-process command gets an operation in `serve` with the same request and the same answer. The answer travels as the payload, because a header line is limited to 1 MiB. The command-line forms stay for the kit and for other callers.
5. **Stopping a request.** A timeout or a cancelled call ends a one-shot process today. In the resident engine it must stop the work as well, so `serve` accepts a `cancel` frame that sets the flag `OpContext` already has, and the loops over files check it. This lands before the first command moves.

## Order of work

1. The `cancel` frame, then the cache with the resident engine turning it on.
2. `idea_inspect` first, because its loader already reduces each file to facts and `system_inspect` and `unit_inspect` share it. Measure, and stop here if the gain is not there.
3. `localisation_inspect`, `asset_inspect`, `mod_index`, `source_lookup`, then the check behind `compat_check` and `mod_health`.
4. The unmerged probability, decision and event ports. Their draft cache runs every request on one thread, because its trees borrow their text. They use this cache instead.

## Limits

- Tools that still parse in TypeScript gain nothing from this. They have their own caches (ADR 0025) and gain when they move to the engine.
- Every call still lists the folders and reads each file's size and time. If that is what remains slow, the listing is the next step, with its own measurement.
- On Windows, a change that keeps the size and sets the old modification time again is not noticed.

## Proof

- **Same answers.** For each moved tool, the answer from a new process, from a first request and from a repeated request are equal on the base game and on every benchmark mod. Then one file is edited, one added, one deleted and one `replace_path` added, and after each change the kept answer equals the answer of a new process.
- **Cache rules.** The unit tests in `source_cache.rs`: no second read, no stale answer after an edit of equal size, a fresh file, a deleted file, two steps on one file, a working set over the budget, making room, idle release and many threads.
- **Speed.** `npm run bench -- --suite real --corpus chaos_redux` in a quiet slot, before and after, on the same commit of the mod. One row per tool: the repeated call (p95 of five) before and after, and the peak memory of the engine. The two `cold` cases show that a first call does not get slower.

| Tool           | Repeated call before | Repeated call after | Peak memory before | Peak memory after |
| -------------- | -------------------- | ------------------- | ------------------ | ----------------- |
| to be measured |                      |                     |                    |                   |
