<p align="center">
  <img src="https://raw.githubusercontent.com/hoopsmc/hoi4-agent-tools/main/docs/images/logo.png" width="96" height="96" alt="HOI4 Agent Tools">
</p>

<h1 align="center">HOI4 Agent Tools</h1>

<p align="center">
  An <a href="https://modelcontextprotocol.io/">MCP</a> server that helps coding agents build and edit <em>Hearts of Iron IV</em> mods.
</p>

<p align="center">
  <a href="https://hoi4factory.app"><img alt="Website" src="https://img.shields.io/badge/Website-hoi4factory.app-1f6feb"></a>
  <a href="https://www.npmjs.com/package/hoi4-agent-tools"><img alt="npm" src="https://img.shields.io/npm/v/hoi4-agent-tools"></a>
  <a href="https://nodejs.org/"><img alt="Node.js" src="https://img.shields.io/node/v/hoi4-agent-tools"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/npm/l/hoi4-agent-tools"></a>
  <a href="https://github.com/hoopsmc/hoi4-agent-tools/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/hoopsmc/hoi4-agent-tools?label=Release&logo=github&color=2ea44f"></a>
  <a href="https://discord.gg/rAXesGcT2t"><img alt="Discord" src="https://img.shields.io/badge/Discord-Join%20Community-7289da?logo=discord&logoColor=white"></a>
  <a href="https://www.youtube.com/@ChaosRedux"><img alt="YouTube" src="https://img.shields.io/badge/YouTube-Chaos%20Redux-ff0000?logo=youtube&logoColor=white"></a>
  <a href="https://ko-fi.com/hoopsmccann"><img alt="Ko-fi" src="https://img.shields.io/badge/Ko--fi-Support%20the%20Project-ff5e5b?logo=kofi&logoColor=white"></a>
  <a href="https://github.com/hoopsmc/hoi4-agent-tools/issues"><img alt="Issues" src="https://img.shields.io/badge/Bugs%20%26%20Ideas-Issues-24292f?logo=github&logoColor=white"></a>
</p>

<p align="center">
  <a href="https://hoi4factory.app">Website</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="https://www.npmjs.com/package/hoi4-agent-tools">npm</a> ·
  <a href="CHANGELOG.md">Changelog</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="SECURITY.md">Security</a>
</p>

<p align="center">
  <a href="https://www.youtube.com/watch?v=Dd36E_NK4rQ"><img src="https://raw.githubusercontent.com/hoopsmc/hoi4-agent-tools/main/docs/images/agent-tools-demo-thumbnail.png" alt="Watch the HOI4 Agent Tools demo"></a>
</p>

Make focus trees, events and decisions. Edit maps and generate a new world. Preview windows, trees and maps, find the right rule in the docs, fix broken script and balance AI choices.

## What it does

Your agent can build and edit focus trees, events, decisions and maps, and generate a new world from a reference image ([map guide](docs/map.md)).
It previews focus trees, technology folders, windows and maps, finds the right rule in the game's documentation, fixes broken script and tunes AI choices.
You describe what you want; the agent picks the right tools.

**Website:** [hoi4factory.app](https://hoi4factory.app) has the downloads, the [docs](https://docs.hoi4factory.app) and every other HOI4 Factory tool.

## Quick start

### Recommended: HOI4 Agentic Setup

1. Download **[HOI4 Agentic Setup](https://hoi4factory.app)** from the website (Windows, macOS and Linux), or open it [in your browser](https://hoi4factory.app/setup/).
2. Create a mod or import an existing one, and pick your coding client. Setup installs Agent Tools, registers it with the client and keeps it updated, together with the rest of the kit.
3. Open the mod in your coding client and describe what you want to build or fix.

### Manual install

Agent Tools is an MCP server: a program your AI coding agent starts and calls for its HOI4 tools. The agent app that does this is the MCP client. Any client that supports MCP servers works, for example Claude Code, Claude Desktop, Cursor or Codex.

1. Install [Node.js](https://nodejs.org/) 22 (22.19 or later) or 24, and keep Hearts of Iron IV installed for vanilla files, artwork and fonts.
   The package ships its analysis engine for Windows x64, Linux x64 and arm64, and macOS on Apple silicon and Intel. On another platform, such as Windows on Arm, the tools that need the engine say so and how to build it; set `HOI4_ENGINE` to that build.
2. Install the server:

   ```bash
   npm install --global hoi4-agent-tools
   ```

3. Print the client configuration:

   ```bash
   hoi4-agent-tools-setup --print-client-config
   ```

   Paste the `globalInstall` block into a JSON client such as Claude Code, Claude Desktop or Cursor, or the `codexTomlGlobal` block into Codex's `config.toml`.

   As printed, the entry lists the 13 core tools (documentation, script checks, localisation and skills). Add only the profile your work needs, because every listed tool costs context on every turn. For the world map, add `"env": { "HOI4_AGENT_TOOLS_PROFILES": "core,map" }` to the JSON server entry, or `HOI4_AGENT_TOOLS_PROFILES = "core,map"` inside the Codex `env` table. For the focus, event, GUI, technology and decision editors, use `core,advanced`. Use `all` only in a client that loads tool definitions on demand, such as Claude Code with tool search, because `all` lists the definition of every tool ([tool profiles](docs/setup.md#choose-tool-profiles)).

4. Open your mod folder as the agent's workspace.
5. Check that it works: ask the agent to run `hoi4.mod_health` on your mod. It checks the whole mod in up to a minute and lists the problems that matter most, each with its fix. If the tool is missing, restart the client so it reads the new configuration.
6. Tell the agent what you want to build or fix.

The [setup guide](docs/setup.md) covers several mods, explicit game paths, local wiki snapshots and troubleshooting with `--discover` and `--diagnose`.

[Watch the Agent Tools demo](https://www.youtube.com/watch?v=Dd36E_NK4rQ). Downloads and docs for all HOI4 Factory tools are on [hoi4factory.app](https://hoi4factory.app).
Part of the HOI4 modding toolkit with [Agentic HOI4 Modding](https://github.com/hoopsmc/Agentic-HOI4-Modding) (skills and instructions for your agent) and [HOI4 Live Tools](https://github.com/hoopsmc/HOI4-Live-Tools) (testing in the running game, on Windows and macOS).

## Examples

[![A large focus tree rendered from mod source](docs/images/comparisons/holy-realm-mcp.png)](docs/images/comparisons/holy-realm-mcp.png)

Each pair shows a capture from the game next to the server's preview of the same source. Focus trees are drawn in the game's own look: its sprites, textures, bitmap font and focus screen.

| In game                                                                                                                                | Server preview                                                                                                                   |
| -------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| [![Focus tree in game](docs/images/comparisons/fury-ingame.png)](docs/images/comparisons/fury-ingame.png)                              | [![Focus tree preview](docs/images/comparisons/fury-mcp.png)](docs/images/comparisons/fury-mcp.png)                              |
| [![Infantry technology folder in game](docs/images/comparisons/infantry-ingame.png)](docs/images/comparisons/infantry-ingame.png)      | [![Infantry technology folder preview](docs/images/comparisons/infantry-mcp.png)](docs/images/comparisons/infantry-mcp.png)      |
| [![Video options in game](docs/images/comparisons/gui/options-video-ingame.png)](docs/images/comparisons/gui/options-video-ingame.png) | [![Video options preview](docs/images/comparisons/gui/options-video-mcp.png)](docs/images/comparisons/gui/options-video-mcp.png) |

See more in the [examples gallery](docs/examples.md).

## Tools

The server gives your agent previews, documentation, script analysis and editing tools.
The agent combines them with its file editor to build events and decisions, repair scripts and adjust AI weights.
The [tool reference](docs/tools.md) lists exact names, arguments and results for integrations.

A session lists the core tools by default: documentation search, source lookup, script validation, the error log, the mod health check and localisation. They fit in about 8,000 tokens of the agent's context. Set `HOI4_AGENT_TOOLS_PROFILES` to `core,map`, `core,advanced` or `all` in the client's server entry for the world map tools or the focus, GUI, event, technology and probability editors ([tool profiles](docs/setup.md#choose-tool-profiles)).

## FAQ

**Where do edits go?** Changes are written to your mod folder; use Git to review or undo them.

**Does it run the game?** No. Previews come from mod source; test gameplay in HOI4 to see live clicks, AI choices and timing.

## Configuration

Started inside a mod folder, the server needs no configuration file.
`hoi4-agent-tools-setup --init` writes one when you work on several mods or the game is not found automatically.
For remote or shared use, `hoi4-agent-tools-http` serves the same tools over HTTP with tokens or OAuth.
See the [configuration reference](docs/configuration.md) and the [HTTP guide](docs/http.md).

## Part of the Agentic HOI4 Modding workflow

Agent Tools comes with [HOI4 Agentic Setup](https://github.com/hoopsmc/HOI4-Mod-Setup) and the [Agentic HOI4 Modding](https://github.com/hoopsmc/Agentic-HOI4-Modding) kit. Two newer tools work beside it:

<table>
  <tr>
    <td width="50%" valign="top">
      <h3><a href="https://github.com/hoopsmc/hoi4-script-extender">HOI4 Script Extender</a></h3>
      Lets mods react to battles, close borders and change the ground with ordinary script. Windows, open beta 1.20.3.
    </td>
    <td width="50%" valign="top">
      <h3><a href="https://github.com/hoopsmc/hoi4-blender-tools">HOI4 Blender Tools</a></h3>
      Open, edit, check and export the game's models and animations in Blender.
    </td>
  </tr>
</table>

## Documentation

- [Setup](docs/setup.md) and [configuration](docs/configuration.md)
- [Examples](docs/examples.md) and [tool reference](docs/tools.md)
- Guides: [local references](docs/reference.md), [focus trees](docs/focus.md), [scripted GUIs](docs/gui.md), [maps](docs/map.md), [events](docs/events.md), [technology](docs/technology.md), [AI weights and timing](docs/probability.md), [decisions and impact](docs/analysis.md), [mechanic and package tests](docs/mechanics.md)
- [Background jobs](docs/jobs.md) and [HTTP](docs/http.md)
- [Development](docs/development.md), [changelog](CHANGELOG.md) and [security policy](SECURITY.md)
- [Documentation index](docs/README.md)
- [docs.hoi4factory.app](https://docs.hoi4factory.app): docs for all HOI4 Factory tools

## Development

```bash
npm ci
npm run check
```

See the [contributing guide](https://github.com/hoopsmc/hoi4-agent-tools/blob/main/CONTRIBUTING.md) and the [development guide](docs/development.md).

## License

Apache-2.0; see [LICENSE](LICENSE) and the [third-party notices](docs/third-party-notices.md).
Hearts of Iron IV artwork belongs to Paradox Interactive; this project is unaffiliated with Paradox Interactive.
The in-game captures were supplied for these comparisons.
