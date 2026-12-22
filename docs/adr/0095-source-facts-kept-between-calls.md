# ADR 0095: Source facts kept between calls

Status: proposed. The store and its tests are written, not yet built or measured. The decision is accepted once the table in "Proof" is filled.

## Context

`idea_inspect`, `localisation_inspect`, `system_inspect`, `unit_inspect`, `asset_inspect`, `mod_index`, `source_lookup`, `compat_check` and the engine check each start an engine process, read and parse the game and the mod, answer and end. The operations that run in the resident engine (ADR 0077) parse everything again on each request too. Only the interface preview keeps what it read.

The base game alone has about 6,000 script and interface files with 117 MB of text, and 2,200 localisation files with 163 MB. A coding agent starts one server per chat, and many chats run at once on one machine.

ADR 0045 measured an earlier store on disk, for the TypeScript parser. It kept whole parsed documents, 140 MB for one large mod, and saved nothing: reading and decoding them cost as much as parsing. It concluded that a later process gets faster only when the facts of every file survive.

## The two places to keep facts

|                          | In the memory of each engine                 | One store on disk                        |
| ------------------------ | -------------------------------------------- | ---------------------------------------- |
| Memory for twenty chats  | twenty times the budget, 5 GB at 256 MB each | none between calls                       |
| First call of a new chat | parses everything                            | reads the store                          |
| After a restart          | empty                                        | still there                              |
| Repeated call            | fastest, nothing to decode                   | reads and decodes the store              |
| Damage                   | cannot happen                                | noticed by a checksum, then built again  |
| Two engines at once      | nothing shared                               | each reads a whole old or whole new file |

## Decision

The store is on disk, in the server's state folder, and nothing is kept in memory between calls. `FactStore::facts(step, root, files, build)` returns the facts of a named step for each file. A step is a pure function of the file's bytes.

1. **Facts, not trees.** A step is worth keeping only when its facts are much smaller than its files. Localisation texts are not: for them the store keeps keys and places, and a text is read from its file when an answer shows it. A step whose pack is larger than a fifth of its files, or whose kept call is not at least twice as fast, does not use the store.
2. **One pack per step and source root.** One file per source would mean opening thousands of small files, which is slow on Windows. The base game has its own packs, so every mod shares them, and an edit in a mod rewrites only the mod's pack.
3. **When facts are valid.** Finding a file by the hash of its content would mean reading every file on every call. So an entry holds the size and the modification time as well, and on Unix the change time. Only a file whose values moved is read, and its SHA-256 then decides whether it is parsed. A file changed less than two seconds before it was read is compared by content the next time too.
4. **What a step may use.** The bytes only. The path, the load order, `replace_path` and the settings are applied on every call, because the same file can take another place when a mod is added. `Definition::file` is such a place: a step stores definitions without it. The step behind `compat_check` also depends on the vocabulary and on which layer is checked, so it is split first.
5. **No locks.** A pack is written to a new file and renamed over the old one. When two engines write at once the later one wins, and the lost entries are built again. When Windows refuses the rename because another program holds the pack, the old pack stays. A pack starts with the SHA-256 of its body. A pack that is cut short, changed or unreadable is ignored and built again.
6. **Versions.** The name of a pack includes the engine's version and build, so two releases on one machine never read each other's facts. Packs not written for 30 days are removed.

The one-shot commands can use the store as they are, so this step needs no change to how the server starts the engine. Moving those commands into the resident engine saves only the start of a process and is a later, separate step.

## Order of work

1. `idea_inspect` first, because its loader already reduces each file to facts and `system_inspect` and `unit_inspect` share it. Measure, and stop here if the gain is not there.
2. `mod_index` and `source_lookup`, then `asset_inspect`, `localisation_inspect`, and the check behind `compat_check` and `mod_health`.
3. The unmerged probability, decision and event ports use the store in place of their draft cache in memory.

## Limits

- Tools that still parse in TypeScript gain nothing from this until they move to the engine.
- Every call still lists the folders and reads each file's size and time.
- On Windows, a change that keeps the size and sets the old modification time again is not noticed.

## Proof

- **Same answers.** For each tool, the answer without a store, with an empty store and with a filled store are equal on the base game and on every benchmark mod. Then one file is edited, one added, one deleted and one `replace_path` added, and after each change the answer with the store equals the answer without it.
- **Store rules.** The unit tests in `fact_store.rs`: no second read, an edit of equal size, a fresh file, a touched file, a deleted file, a damaged pack, two steps and two roots, a store that cannot be written, eight engines at once, and cleaning.
- **Speed.** `npm run bench -- --suite real --corpus chaos_redux` in a quiet slot, before and after, on the same commit of the mod: the repeated call (p95 of five), and the first call of a new server with a filled store. The size of each pack is recorded beside them.

| Tool           | Repeated call before | Repeated call after | New server, filled store | Pack size |
| -------------- | -------------------- | ------------------- | ------------------------ | --------- |
| to be measured |                      |                     |                          |           |
