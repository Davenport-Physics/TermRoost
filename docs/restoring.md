# Restoring after a restart or crash

When Terminal Rooster closes or crashes, running programs exit unless their terminal is set to [keep running](#terminals-that-keep-running). On relaunch, each terminal restores:

- **Saved scrollback (with colors):** Saved every 5 seconds and on close for terminals you interacted with, displayed above the fresh shell prompt. Skipped for terminals resuming a coding agent, since the agent reprints its own conversation.
- **Working directory:** Starts a fresh shell in its last reported directory (via [shell integration](notifications.md#shell-integration)), falling back to the session's folder if it is unknown, deleted, or on a network share the session isn't on.
- **Resume command:** Automatically runs the detected agent's resume command.

Restored sessions start lazily when you first open them, preventing dozens of shells and agents from launching all at once.

## What closing a terminal ends

Closing a terminal, deleting its session, restarting it or quitting ends its shell and the programs that ran in it. On Windows that includes what those programs started on consoles nobody sees, which closing a terminal tells nothing: coding agents run their commands, language servers and builds that way. They get a moment to exit by themselves once their agent is gone, and are ended if they don't. The log names what was ended.

What left the terminal on purpose keeps running, as it does on Linux when a terminal hangs up:

- A program with a window, such as an editor opened from the terminal.
- A program that detached itself and has no console: a build tool's daemon (Gradle's, `adb`) or Codex's background server, which other terminals may be using.
- Everything those started.

Such programs are listed as *left by closed terminals* in [`resources.log`](installing.md#what-takes-up-the-computer). If Terminal Rooster itself is killed or crashes, the shells and what ran on their consoles end with it, but nothing ends the programs on hidden consoles.

## Terminals that keep running

Open a terminal's settings (`⚙` in its title bar) and enable **Keep running when Terminal Rooster quits** to run it under a dedicated helper process:

- Dev servers, builds, and agents survive app restarts or crashes.
- On relaunch, the terminal reattaches with any output printed while you were away.
- Persistent terminals show an `∞` badge and do not trigger the quit-confirmation prompt.
- Toggling this setting restarts the terminal.
- **Windows:** Click **Open in its own window** in the title bar to detach the terminal into a standalone console window that stays open after quitting. Closing that window reattaches it.

## Exact agent resume

Flags like `--continue` or `resume --last` simply grab the latest conversation in a directory, which breaks when multiple agents work in the same project. Instead, Terminal Rooster inspects each terminal's process tree every 5 seconds (and on shutdown) to capture the exact session ID from each agent's own state:

| Agent | Session ID source | Restore command |
| --- | --- | --- |
| Claude Code | `~/.claude/sessions/<pid>.json` (updated on `/clear`) | `claude --resume <id>` |
| Grok | `~/.grok/active_sessions.json` (`pid` → `session_id`) | `grok --resume <id>` |
| Codex | `~/.codex/state_*.sqlite` (newest user thread in the working directory started after the process, or the ID in `codex resume <id>`) | `codex resume <id>` |
| Antigravity | Open lock/DB file on Linux (`~/.gemini/antigravity-cli/presence/<id>.lock`, `conversations/<id>.db`), `~/.gemini/antigravity-cli/conversation_summaries.db`, or the ID in `agy --resume <id>` / `--conversation <id>` | `agy --resume <id>` |
| Mistral Vibe | `~/.vibe/logs/session/active/<id>.lock.json` (holder `pid` → `session_id`; sub-agent and maintenance leases ignored), or the ID in `vibe --resume <id>` / `vibe --session-id <id>` | `vibe --resume <id>` |

### Details

- **Automatic tracking:** Works whether you launch agents via **Start agent** or type the command yourself. Tracks `/clear`, `/new`, and `/resume`, and clears tracking when the agent exits.
- **Empty sessions:** If a session has no saved messages yet, the agent launches fresh instead.
- **Extra arguments:** Custom arguments configured in terminal settings (such as `--model opus`) are preserved on resume.
- **Exact Codex tracking:** Because Codex routes all terminals through a shared daemon without per-process records, inference is exact only for one Codex per folder. For multi-Codex accuracy, enable the optional **Codex hook** (offered once at startup, or via **Settings → Integrations**). Terminal Rooster opens a small Codex window where you run `/hooks` to trust it. The hook lives in `~/.codex/hooks.json`, preserves existing hooks, and only writes while Terminal Rooster is running.
- **Debugging detection:** Run `cargo run -p termroost-core --example detect_agents -- <shell pid>…` to inspect what Terminal Rooster detects under any shell PID.
