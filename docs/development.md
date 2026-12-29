# Development

## Running tests and demo data

```sh
cargo test --workspace                                   # unit + real-PTY/real-DB integration tests (including abort() crash recovery)
cargo run -p termroost-core --example seed -- /some/dir  # populate demo data (combine with TERMINALROOSTER_DATA_DIR)
cargo run -p termroost-core --example remote -- host:~/app   # connects to an SSH host as the app does, and says what happens
```

**Scrolling in the built-in editor:** a benchmark scrolls a 30,000-line Rust file (the app's own sources, over and over) at several speeds and times each stage of a frame, as the app runs them: the wheel, the update, the view, layout, coloring, drawing, and putting the frame on screen (offscreen, read back, which a window doesn't do). It runs only when asked, and only a release build tells anything:

```sh
TR_SCROLL_BENCH=wgpu TR_SCROLL_PRESENT=1 cargo test --release -p termroost-iced --bin terminalrooster -- editor::scroll_bench --nocapture
```

`TR_SCROLL_BENCH=tiny-skia` draws in software instead (no graphics card; leave out `TR_SCROLL_PRESENT`, which is then the software drawing); `TR_SCROLL_CASES` picks among `rs-mini` (minimap on), `rs`, `txt` and `small`; `TR_SCROLL_OUT=<file>` also writes the table there.

## Architecture

The Cargo workspace contains four application crates (plus `xtask` for setup and packaging):

- **`termroost-core`** — Headless core with zero GUI dependencies. Owns application state, SQLite persistence (on a dedicated writer thread), terminals (`alacritty_terminal` over PTY / ConPTY), persistent terminal host processes (`host`), autosave, and agent detection. Front ends interact strictly through a GUI-neutral API (no `iced`, `alacritty`, or `rusqlite` types leak out):
  - `Core::open(Config)` — open or initialize the store
  - `core.state()` — read projects, tabs, panes, and tasks
  - `core.dispatch(Command)` — apply state mutations
  - `core.terminal(pane)` — get a `TerminalHandle` for input, paste, mouse, selection, resize, and `with_content` (resolved RGB cell grid)
  - `core.events()` — `async_channel` event stream passed into `core.apply_event`
  - `mcp` — the MCP server agents start (`terminalrooster mcp`, stdio) and the app's loopback `Listener`, which hands tool calls to the front end as `mcp::Call`s
- **`termroost-iced`** — Desktop GUI built on `iced` 0.14 (`terminalrooster`). Implements the terminal widget, pane grid, sidebars, file/Git views, dialogs, settings, and themes (passing terminal palettes to core via `core.set_palette`). Bundles **JetBrains Mono** and **Noto Sans Symbols 2** (SIL OFL 1.1; licenses in `crates/termroost-iced/fonts/`), and the Tokyo Night and Catppuccin code themes as their projects' `.tmTheme` files (Apache 2.0 and MIT; licenses in `crates/termroost-iced/src/editor/themes/`). The other code themes come with the `two-face` crate, as do the languages code is colored in, but for C# and Java: the crate's grammars for them are from 2019, so newer ones from Sublime Text's packages are in `crates/termroost-iced/src/editor/syntaxes/` (licenses beside them), changed where they say "Changed": C#'s for what `syntect` doesn't have, Java's for what the language has gained since. `build.rs` reads them into the form the app loads.
- **`termroost-tui`** — Terminal front end built on `ratatui` (`terminalrooster-tui`). Renders each terminal grid into the `ratatui` buffer and maps default/ANSI colors back to the outer terminal's palette.
- **`termroost-remote`** — `terminalrooster-remote`, the helper copied to [remote hosts](remote.md). It is a thin `main` around the core's `remote::serve` (and `host::serve` for each terminal there). The app programs can be the helper too (`terminalrooster remote`), which is what gets copied when there is no static build at hand.

### Waiting for the disk

Everything the user does goes through the front end's one thread, so nothing on it may wait for the disk: while something else keeps the disk busy, a look at a folder that is usually instant can take a second, and switching sessions needs dozens. `App::update` and `App::view` use what is in memory; what has to be read is read on a thread, and arrives as a message. (A few dialogs and the settings still look at a folder or two themselves.) By the time it arrives things may have changed, so whoever handles it checks that it is still about the same file, folder or request.

- **Saving** goes to the store's writer thread; `core.dispatch` never waits for it.
- **Starting a terminal** happens on a thread of the terminal's own (`TerminalHandle::start`). `Core` gathers what it knows in a `start::Starter`, which then looks for the folder, a helper that kept it running and the conversation to resume, and starts the program. Until it runs, the terminal counts as running and holds what is typed: the program first gets the line that resumes an agent, if any, then what the user typed, which is meant for that agent and not for the shell. Work for one terminal is done in order (`TerminalHandle::later`), and a start that was overtaken (the terminal was closed, or started again) sees that it isn't wanted. Saved scrollback is read the same way; autosave leaves the terminal alone until it shows.
- **Watching folders** (`folder_watch`), **language servers** and **terminal editors** are looked for and started on threads too.
- **Logs** are written by threads, standard error included.

`tests/busy_disk.rs` in the core holds a file back with a named pipe and checks that sessions still show and take input.

### Remote hosts

A project's `host` names the SSH host its folder is on. The core's `remote` module runs `ssh <host>`, which starts the helper there; the module docs say how it is found and copied. One connection per host carries frames both ways (`remote::wire`): numbered requests and their JSON answers, and channels, each a byte stream to one terminal's own helper on the host (the same `host` helper as for terminals that keep running here, reached over loopback TCP there). A terminal's thread connects again whenever the connection breaks, and the helper there shows it as it is. Agent detection runs on the host and reports back through scans.

Front ends reach a project's files and git through `Core::project_machine` / `tab_machine`, a `Machine` that is this computer or the host. `git::Repo` carries its `Machine`, so its methods run git where the repository is. Requests use the connection the terminals made; they don't connect by themselves.

### The code map

`code_map` in the core (feature `code-map`, which only the app turns on) has tree-sitter read what each file defines and every name in it (`outline`, with each language's node kinds in `language`), and asks the language server of the file where each name is defined (`links`, through the editor's `lsp::client::Hub`). `tauri` joins the two sides of a Tauri app by the names of commands and events, which are only text to a server. `graph` is what came of that at one moment, `whole` all of it as a tree of parts with the uses between them, and which of those beside each other belong together, `scene` what is seen of it from one place, `find` what has some words in its name, and `commits` makes the graph of a commit without checking it out. In the app, `code_map::nest` arranges the whole project (a treemap in columns, what uses others to the left, with gaps between what doesn't belong together) and `code_map::whole` draws it; `code_map::layout` and `code_map::canvas` do so for one part at a time. A new language needs a grammar, its node kinds, and a server in `lsp::client::setup`.

Three tests do nothing unless asked: `code_map::links::tests::a_real_project` maps the project in `TR_MAP_ROOT` with its real servers and prints how it went (`TR_MAP_OUT=<file>` lists every name and what it refers to); `code_map::commits::tests::a_real_commit` compares the map made of commit `TR_MAP_REV` with what the servers say of a copy of its files in `TR_MAP_THEN`; and the app's `code_map::tests::pictures_of_a_real_project` draws the map into `TR_SHOT_DIR`.

## The helper for remote hosts

`cargo xtask remote` builds `terminalrooster-remote` for the computers the app copies it to, into `target/<target>/release/`, where a build of the app finds them:

| For | Target | Runs on |
|---|---|---|
| Linux | `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` | Any 64-bit Linux of that processor: it is static, whatever the C library there |
| macOS | `x86_64-apple-darwin`, `aarch64-apple-darwin` | macOS 11 and newer |
| Windows | `x86_64-pc-windows-gnu` | Windows on Intel and AMD (not built on Windows, where the app's own build makes one) |

```sh
cargo xtask remote --setup    # installs what is missing first
cargo xtask remote            # only builds, and says what is missing
```

They are built with [zig](https://ziglang.org) and [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild), as the bundled SQLite needs a C compiler and linker for each system. `--setup` installs both (zig with winget or Homebrew) and the Rust targets. While the app runs from this repository's `target/`, it runs `cargo xtask remote` itself, once, when a host needs a helper it doesn't have; that ends with code 3 if something is missing. It runs it with `--setup` when you click **Build the helper** for a host, or **Build** in **Settings → Remote hosts**.

A helper says in its file which version of the protocol it speaks (`VERSION` in the core's `remote/wire.rs`), and the app passes over those that speak another. Raise it when a message changes, and also for a fix in the helper itself: otherwise a helper built before the fix stays in use.

- **On Linux**, install zig yourself: not every distribution packages it. Without it, only the helper for Linux on this processor is built, with `musl-tools` or clang (xtask then uses this system's headers). The packages bring only that one.
- **For macOS** zig has no frameworks. `xtask/macos-stubs` names the functions the helper uses of three of them, which is all the linker needs. If a new dependency uses another, the link fails with `undefined symbol: _Name`: add the name there. On a Mac, Apple's own are used.

Without it, the app copies itself (or the `terminalrooster-remote` next to it), which needs a C library at least as new as this computer's: fine for hosts like it, not for older ones. It can only be copied to computers with this one's system, so others need the helpers built as above. `TERMINALROOSTER_REMOTE_BINARY` picks the file to copy, and `TERMINALROOSTER_SSH` the `ssh` to run. The packages bring the static helper in `/usr/lib/terminalrooster`.

For a Windows host the helper is `terminalrooster-remote.exe`: a build on Windows puts it next to the app (`cargo build` builds both), where the app finds it, and the installer brings it. `cargo xtask package windows` builds the installer's by itself, with the C runtime linked in (into `target/remote-static/`), so a host needs nothing installed for it; the one a plain `cargo build` makes needs the Visual C++ runtime there. The app itself is not copied there (a release build has no console). A helper built for another system is found by its name next to the app, `terminalrooster-remote-<linux|windows>-<processor>` (`.exe` for Windows), or in that target's folder under `target/`.

What `ssh` is given to run on a host is run by the login shell there, whichever it is, so it is asked in one of two ways (`remote::bootstrap`): through `sh`, which every POSIX shell can start, or as `powershell -EncodedCommand …`, which cmd and PowerShell both take as it is. A host is asked the first way, and the second if its shell failed on that; once connected it has said which system it runs, and is asked the way that fits.

What a host does for the app lives in the core, where its helper has it too: `files` (listings, reading and writing, `files::moves`), `search`, and `git`. A request may open a channel for what comes as it happens (a terminal's output, a search's matches). The helper also passes two things the other way: what git and ssh ask there (`askpass`), and the tool calls of agents there (`mcp`). `remote::wire::VERSION` changes with the messages, and helper files carry it as a mark: one built for another version is passed over, so build the helpers again after changing it.

`tests/remote.rs` runs the protocol end to end without SSH (the core's `remote::Transport::Command` starts the helper directly). `crates/termroost-remote/tests/ssh.rs` starts the helper program itself the way a host does: it stands in for `ssh`, and runs what it is given with this computer's shells (`sh`; on Windows cmd, PowerShell, and Git's `sh` when there is one), in a home folder of its own. Neither meets a real SSH server. For SSH itself, an `sshd` of your own on a spare port, with a `~/.ssh/config`-style file passed by a small `TERMINALROOSTER_SSH` wrapper (`exec ssh -F that-file "$@"`), works with the `remote` example.

## Packaging (Linux)

`.deb` and `.rpm` packages install the `terminalrooster` binary, the static helper for remote hosts, desktop entry, icons, and AppStream metadata.

**Local builds:**

```sh
cargo install --locked cargo-deb cargo-generate-rpm   # first time only
rustup target add x86_64-unknown-linux-musl          # once, for the helper for remote hosts (see above)
cargo xtask package                                   # or: cargo xtask package deb / rpm
```

Packages are written to `dist/`. Locally built binaries require a glibc version at least as new as the build host—use CI builds for distribution.

**GitHub Releases:** Push a version tag matching `Cargo.toml` (e.g., `git tag v0.2.0 && git push origin v0.2.0`). The *Release packages* workflow builds on Ubuntu 22.04 for broad compatibility and attaches packages to the release (also runnable manually from the Actions tab).

**Cutting a new release:**

1. Bump `version` in `Cargo.toml`.
2. Add a `<release>` entry to `packaging/linux/io.github.Davenport_Physics.TerminalRooster.metainfo.xml` (verified during packaging).

**Icons:** Stored in `packaging/icons/`. `terminalrooster-<size>.png` are hicolor package icons (`terminalrooster-64.png` is also the window icon), and `terminalrooster.ico` is embedded in the Windows executable.

## Packaging (Windows)

The Windows installer is built with [NSIS](https://nsis.sourceforge.io) from `packaging/windows/terminalrooster.nsi`. It installs `terminalrooster.exe`, the helpers for remote hosts (Windows, Linux, and macOS), license files, Start menu and desktop shortcuts, and an **Apps** uninstaller entry.

```powershell
winget install NSIS.NSIS    # first time only (or point MAKENSIS to makensis.exe)
cargo xtask remote --setup  # first time only, for the helpers for remote hosts (see above)
cargo xtask package windows
```

Output lands at `dist/TerminalRooster-<version>-x64-setup.exe`. Running `cargo xtask package` without arguments builds the Windows installer on Windows and `.deb`/`.rpm` packages on Linux. Because the installer is unsigned, Windows SmartScreen will show a warning on first run.
