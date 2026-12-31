<p align="center">
  <img src="packaging/icons/terminalrooster-256.png" alt="Terminal Rooster icon: a rooster's head in a terminal window" width="128">
</p>

# Terminal Rooster

A project-based terminal manager for running coding agents (Claude Code, Codex, Grok, Antigravity, Mistral Vibe, and others) side by side.

*Also called TR, TermRoost, or Rooster.*

## Highlights

- **Projects and sessions:** Organize split terminals into named sessions under each project folder.
- **Crash and restart recovery:** Restores scrollback, working directories, and exact agent conversations. Individual terminals can also keep running after you quit.
- **Smart notifications:** Alerts you when an agent finishes, needs input, or a command fails in an unfocused terminal; a bell keeps the ones you missed, and the taskbar icon shows how many.
- **Built-in side panel:** Browse, search, and edit files (built-in editor, image viewer, or Neovim with LSPs), track tasks, keep notes, run commands and VS Code launch configurations (Flutter hot reloads on save), see the project as a live map of what calls what, and manage Git (log, staging, commits, branches, and worktrees).
- **[Music and video](docs/features.md#music-and-video)** play in file tabs with a timeline, live audio levels, and a clickable waveform for music.
- **Dictation:** Speak into any terminal, to an agent or a shell; Whisper turns it into text on your own computer.
- **Agents can drive it:** An optional MCP server lets agents list and close sessions, remove a worktree they merged along with its sessions, open a file at a line to show you where something is, and add tasks to a project's list.
- **Projects on other computers:** A project can live on a server you reach with SSH. Its terminals, agents, files, search, and Git run there, and its terminals keep running when the connection drops.
- **Themes:** Built-in light and dark themes that follow your OS, plus a live custom theme editor.
- **Terminal UI:** Run `terminalrooster-tui` inside an existing terminal or over SSH against the same projects and sessions.

## Quick start

**Linux:**

```sh
cargo xtask setup    # first time only: build tools for dictation
cargo run --release -p termroost-iced
```

**Windows (Windows 10 1809+):**

Run `TerminalRooster-<version>-x64-setup.exe`, or build from source with `cargo xtask setup` (first time only) and `cargo build --release`.

**macOS:**

With the Xcode Command Line Tools and CMake (`brew install cmake`) installed:

```sh
cargo run --release -p termroost-iced
```

See [Installing and running](docs/installing.md) for build prerequisites, Bash on Windows, data locations, and logs.

## Documentation

- [Installing and running](docs/installing.md) — building, installers, Bash on Windows, data, and logs
- [Features](docs/features.md) — projects, sessions, files, editors, tasks, notes, running commands, dictation, and Git
- [Restoring](docs/restoring.md) — restart recovery, persistent terminals, and exact agent resume
- [Projects on other computers](docs/remote.md) — projects on SSH hosts: terminals, agents, files, and Git there
- [Notifications](docs/notifications.md) — alerts, agent detection, and shell integration
- [Agents (MCP)](docs/mcp.md) — the optional MCP server: listing and closing sessions, removing worktrees, showing files, adding tasks
- [Themes](docs/themes.md) — light/dark modes, terminal palettes, and custom themes
- [Keyboard shortcuts](docs/shortcuts.md) — default bindings and customization
- [In a terminal](docs/terminal-ui.md) — using `terminalrooster-tui`
- [Development](docs/development.md) — workspace architecture, tests, and packaging

## License

Released under the [MIT License](LICENSE).

Bundled fonts (**JetBrains Mono** and **Noto Sans Symbols 2**) remain under the SIL Open Font License 1.1; see `crates/termroost-iced/fonts/`. Bundled code themes (**Tokyo Night**, Apache License 2.0, and **Catppuccin**, MIT) remain under their licenses; see `crates/termroost-iced/src/editor/themes/`.
