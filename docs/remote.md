# Projects on other computers

A project can live on another computer that you reach with SSH, such as a server or a cloud machine. Its terminals, coding agents, files, search, and Git all run there, and the project shows in the list like any other.

## Connections

The button left of **+** in the Projects header opens **SSH connections**: the computers you make projects on.

- **Adding one:** Type the host the way `ssh` takes it: a name from `~/.ssh/config` (such as `droplet`) or `user@address`. A name of your own is optional. The hosts in your `~/.ssh/config` are listed below, to add with a click. Terminal Rooster connects right away, and says why if it can't.
- **Changing or removing one:** Use the buttons beside it. A connection that projects use can't be removed.

## Making a project there

Click **New project** beside the connection, and pick the folder from that computer's own folders. You can type a path too: `~/app`, or `/srv/app` (on Windows `C:\Users\me\app`). The project gets the folder's name unless you give it another.

**+** makes one too: choose the connection in **Computer**, or **Add connection…** for a new one, then **Browse…**.

- **In the projects list:** The folder shows after the host, as `scp` writes it (`droplet:~/app`). **Copy path** copies it in that form too.
- **In the terminal UI:** Type `droplet:~/app` when it asks for a folder (**p**), or start it with that: `terminalrooster-tui droplet:~/app`.
- **Moving:** A project stays on the computer it was made on. To move it, make a new one.

## What it needs

- **SSH to that computer.** Terminal Rooster runs your own `ssh` with your `~/.ssh/config`, so the users, ports, keys, and jump hosts set there apply.
- **A Linux, macOS, or Windows computer.** Terminal Rooster copies a small helper program to `~/.terminalrooster/bin` there the first time; the sidebar says *copying Terminal Rooster's helper there…* while it does. Nothing needs installing, and no port needs opening: everything goes through the one SSH connection, encrypted as SSH does it.
- **On a Mac, Remote Login:** Turn it on in **System Settings → General → Sharing**. The helper needs macOS 11 or newer.
- **On Windows, its OpenSSH server.** The shell SSH starts there may be cmd (as it comes), PowerShell, or Git Bash. Terminals there start PowerShell unless the project names another shell.

### Logging in

When SSH needs something from you to log in, Terminal Rooster asks in the same small prompt it uses for [Git's logins](features.md#git): a key's passphrase, a password, or whether to trust a computer whose key it hasn't seen before.

- **When it asks:** On the first connection after Terminal Rooster starts, when a connection that worked has dropped, and when you ask for one (below). A passphrase is asked for once per connection, also when the helper has to be copied first.
- **When it doesn't:** Attempts it makes again by itself after one failed don't ask: you may not be there. The project then says **can't connect** in the sidebar. Hover it for why, and click it to try again and be asked.
- **Never asked:** Keys in `ssh-agent`, and keys without a passphrase.
- **In the terminal UI:** `terminalrooster-tui` shows no prompts, so it needs a login that asks nothing: a key in `ssh-agent` or one without a passphrase, and a host whose key SSH already knows (connect once with `ssh <host>`).

### The helper

The helper Terminal Rooster copies comes with it, one per system:

- **The Windows installer** brings those for Linux and macOS (each for Intel or AMD and for ARM processors) and for Windows (Intel or AMD).
- **The Linux packages** bring the one for Linux on the processor they are for.

If you built Terminal Rooster yourself, it may have only the one for its own system, and after an update those it built before may be too old. When a host needs one, Terminal Rooster builds it, copies it there and connects. The sidebar says *building a helper…* meanwhile: click it to see the build in a terminal, where you can scroll back, copy, or stop it with `Ctrl+C`. It goes on when you close the dialog, not when you quit Terminal Rooster.

If something has to be installed for that, or the build failed, the sidebar says *needs a helper*, and nothing happens until you click **Build the helper**. **Settings → Remote hosts** shows which helpers are missing, and builds them too. See [Development](development.md#the-helper-for-remote-hosts) for what it installs.

Where there is no helper for a computer and none can be built, put `terminalrooster-remote` on that computer's `PATH` (from a package for its system, or built there with `cargo build --release -p termroost-remote`), and it is started from there. If a computer can't run what it gets, the sidebar says so.

## While you work

- **Terminals keep running when the connection drops**, such as when the laptop sleeps or changes networks. Each runs under a helper of its own on that computer. The terminal says *lost the connection; reconnecting*, connects again by itself, and shows the program as it is now. What you typed meanwhile is sent once it is back.
- **Quitting Terminal Rooster** ends the remote terminals too, unless they are set to **Keep running when Terminal Rooster quits** (⚙ in the terminal's title bar). Such terminals are shown again, as they are, the next time; agents in the others resume their conversation, as for [terminals on this computer](restoring.md).
- **Agents** are found on that computer the same way as here. Their status marks, notifications, and exact resume work as for local ones. **Start agent** looks on that computer for the agent, and offers to install it there if it is missing.
- **Files:** The **Files** tab lists that computer's folders with their [marks for uncommitted changes](features.md#files), and reads them again every few seconds rather than watching them. New files and folders, renaming, and moving by dragging happen there. Files dropped from another app are sent over the connection, a folder with everything in it; a file larger than 24 MB is left out and named (send it with `scp`).
- **Deleting:** There is no Trash for another computer's files: **Delete…** says so and deletes for good once you confirm.
- **Search and replace** run on that computer, and list matches as they are found.
- **The editor:** Files open in the built-in editor with their changed lines marked, pictures in the viewer. With **Edit files with: Neovim or Vim**, files open in Neovim (or Vim) on that computer, over SSH, at the line asked for.
- **Git:** The **Git** tab, **Branches**, and **Worktrees** work as for a local project: the log, staging and committing, pull and push, the stash, checking out branches and commits, reverting, ignored changes, and the marks beside each session. When git there needs a login (an HTTPS password for a push, say), the prompt says which computer asked.
- **CPU and memory use:** With [the setting on](features.md#projects-and-sessions), the bar above the terminals shows that computer's, not this one's.
- **The sidebar** says when a host is connecting, can't be reached (hover for why, click to try again), or has lost its connection.

### Not there yet

- **Language servers:** The built-in editor's go to definition, docs, rename, formatting, and problems only work for files on this computer. For a file on another one, asking says so, and clicking a name shades the same word rather than the same symbol.
- **Terminal Rooster's Neovim setup:** Neovim on the other computer runs with the configuration it has there.
- **Opening outside Terminal Rooster:** A remote file can't be opened in an editor app, and a remote file or a terminal's folder can't be shown in your file manager.
- **A terminal in a window of its own** (Windows).

## Agents and the MCP server

Agents running on the other computer can use [Terminal Rooster's tools](mcp.md) too, once the MCP server is on in **Settings → Integrations**. Add it to the agent there once, with the script Terminal Rooster keeps on that computer:

- **Claude Code:** `claude mcp add --scope user terminalrooster -- ~/.terminalrooster/terminalrooster-mcp`
- **Codex:** `codex mcp add terminalrooster -- ~/.terminalrooster/terminalrooster-mcp`
- **Antigravity:** `agy mcp add terminalrooster -- ~/.terminalrooster/terminalrooster-mcp`
- **Mistral Vibe:** `vibe mcp add terminalrooster --transport stdio --command ~/.terminalrooster/terminalrooster-mcp`

On a Windows computer it is a program rather than a script, started with `mcp`:

- **Claude Code:** `claude mcp add --scope user terminalrooster -- "%USERPROFILE%\.terminalrooster\mcp\terminalrooster-mcp.exe" mcp`
- **Codex:** `codex mcp add terminalrooster -- "%USERPROFILE%\.terminalrooster\mcp\terminalrooster-mcp.exe" mcp`
- **Antigravity:** `agy mcp add terminalrooster -- "%USERPROFILE%\.terminalrooster\mcp\terminalrooster-mcp.exe" mcp`
- **Mistral Vibe:** `vibe mcp add terminalrooster --transport stdio --command "%USERPROFILE%\.terminalrooster\mcp\terminalrooster-mcp.exe" --arg mcp`

(In PowerShell, write `$env:USERPROFILE` for `%USERPROFILE%`.)

It works for agents started in one of Terminal Rooster's terminals on that computer, while Terminal Rooster is connected. Paths the agent gives are that computer's: `remove_worktree` removes a worktree there, and `open_file` shows a file in a session of that computer.

## On the remote computer

Terminal Rooster keeps everything under `~/.terminalrooster` (on Windows, `.terminalrooster` in your user folder):

| Folder or file | What it holds |
|---|---|
| `bin/` | The helper, one file per build. The four used last are kept. |
| `clients/<id>/<host>/` | The terminals of one Terminal Rooster, for one host name: how to reach their helpers, shell integration, each terminal's command history. |
| `terminalrooster-mcp` | The script agents there start as their MCP server. It runs the helper in use now. |
| `mcp/` | On Windows, in place of that script: `terminalrooster-mcp.exe`, a copy of the helper in use now. |

Deleting the folder removes it all; the next connection copies the helper again.

## Troubleshooting

- **Logs:** What the helper says ends up in Terminal Rooster's own log (see [Logs](installing.md#logs)), marked with the host.
- **"Permission denied (publickey)"**, **"Could not resolve hostname"**, and other SSH errors show as SSH reported them. Click **can't connect** to try again, or check with `ssh <host>` in a terminal.
- **"built for a newer Linux":** The helper copied there needs a newer C library than that computer has. Build the static one with `cargo xtask remote`, or use a release package.
- **A different SSH program:** Set `TERMINALROOSTER_SSH` to its path.
