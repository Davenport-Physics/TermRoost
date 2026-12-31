# Notifications

Terminal Rooster alerts you when something needs attention in an unfocused terminal:

- **Coding agents:** Claude Code, Codex, Grok, Antigravity, or Mistral Vibe finishes a turn, requests approval, or asks a question.
- **Failed commands:** A command or shell exits with a non-zero status, or a [command run in a session of its own](features.md#running-commands) fails (not when you stop it).

## Alert levels

Configure agents and failed commands independently in **Settings → Notifications** (**Off**, **Subtle**, or **Prominent**). By default, agents are **Prominent** and failed commands are **Subtle**.

- **Subtle:** Shows `✓` (agent) or `✗` (failure) beside the session and project, plus a status label in the terminal title bar until you focus that terminal.
- **Prominent:** Includes the same indicators, plus:
  - **App focused (terminal out of view):** A toast with a **Show** button appears at the top center of the window. Pick another spot (top or bottom; left, center or right) under **Pop-up position**.
  - **App in background:** Sends a desktop notification and flashes the taskbar icon; clicking the notification focuses the terminal.

The currently focused terminal never notifies. Use **Send a test notification** in Settings to verify desktop notifications. On Windows, Terminal Rooster registers its app name and icon under `HKCU\Software\Classes\AppUserModelId` (removed on uninstall).

## Notification list

The bell beside **Projects** keeps every alert (Subtle or Prominent), so you can catch up after being away. Its count shows the alerts that arrived since you last opened it, minus any you have already seen—by focusing the terminal or dismissing the toast.

Click the bell to open the list (newest first); seen alerts are dimmed. Click an entry to show its terminal, or **Clear** to empty the list. The list keeps the latest 100 alerts, drops those of closed terminals and of a kind set to **Off**, and is not kept across restarts.

### On the taskbar icon

While there are new alerts, their count is also on Terminal Rooster's icon in the taskbar, so you can see it with the window minimized. It goes away as you see them, or once you open the bell.

- **Windows:** `1` to `9`, then `9+`. Windows can hide these for all apps: **Settings → Personalization → Taskbar → Taskbar behaviors → Show badges on taskbar apps**.
- **Linux:** In docks and taskbars that take a count from apps: KDE Plasma, Ubuntu's dock and Dash to Dock.

## Tasks changed by agents

A task an agent adds to a project's list through the [MCP server](mcp.md), checks off, unchecks, or removes is an agent alert too, at the level set for agents. It has no terminal to mark:

- **Subtle:** It goes in the list under the bell.
- **Prominent:** It also pops up in the window, whichever session is on screen, saying what the agent did, with the task's first line and the project. A project has one such pop-up at a time, for the latest change. While Terminal Rooster is in the background it is a desktop notification instead.

**Show** on the pop-up, the entry under the bell, and a click on the desktop notification go to the project and open its **Tasks** tab, scrolled to the end, where new tasks are. A task linked to a session shows in that session. If **This session only** would leave the task out, it is unchecked, and if the task is done, **Show done** is checked. The keyboard stays with the terminal.

The entry counts as seen once shown or dismissed. It goes when the task is deleted or its project is deleted or archived; for a task the agent removed, when the project is.

## How detection works

No agent configuration is required.

| Source | Signal read |
| --- | --- |
| Claude Code | Terminal title (`◐`/`◑` while working, `✳` when done or waiting) |
| Codex, Antigravity, Mistral Vibe | Terminal state sequences (`OSC 7501`: working, done, error, waiting for approval/question) |
| Grok & other tools | Desktop notification requests (`OSC 9`, `OSC 777`, `OSC 99`), progress (`OSC 9;4`), and terminal bell during an agent session |
| Failed commands | Command exit status reported by the shell (`OSC 133;D`) |

Mistral Vibe reports `OSC 7501` with `app=vibe` when its tab status is on (the default); with it off, it rings the bell and marks the window title instead, which the table's last agent row covers.

## Shell integration

Because Bash, zsh, and PowerShell (`pwsh`, `powershell`) do not emit exit codes or working directories by default, Terminal Rooster injects a lightweight script from `<data dir>/shell-integration/` on startup without modifying your dotfiles:

- **Bash:** Sets `PROMPT_COMMAND` in the environment to source the script at the first prompt after `~/.bashrc`. (If your `~/.bashrc` overwrites `PROMPT_COMMAND` instead of appending to it, integration is skipped.)
- **zsh:** Sets `ZDOTDIR` to a folder whose `.zshenv` puts your own `ZDOTDIR` back, runs your `.zshenv`, and loads the script. zsh then reads your `.zprofile`, `.zshrc`, and `.zlogin` as usual, and the script adds its hooks at the first prompt, once your `.zshrc` has set up its own (a prompt theme's, say). (Skipped for `zsh -f`, which reads no startup files, and on Windows. If your `.zshrc` sets `precmd_functions` afresh instead of adding to it, integration is skipped too.)
- **PowerShell:** Loads the script after your profile via `-NoExit -Command` (skipped if the shell is launched with an explicit command or script file).

Integration also gives each terminal its own command history so `Up` in a restored terminal recalls what you ran there. New terminals seed their history from `~/.bash_history`, zsh's `$HISTFILE`, or PSReadLine's history file without writing new entries back to it. In zsh this needs history to be saved at all (`HISTFILE` and `SAVEHIST` set, as macOS does).

Other shells (`fish`, `cmd`, WSL) launch unmodified and work automatically if they emit `OSC 133;D;<status>` for exit codes and `OSC 7` or `OSC 9;9` for directories (as `fish` and many prompt themes do). You can disable shell integration in **Settings → Notifications**.

Anything printed in a terminal can report a directory, even a file you show with `cat`. On Windows, looking at a network share logs in to its server, so a share is only followed (by the folder button, the Files tab, and restored terminals) when the session's own folder is on it.

## Quitting with running programs

Closing the window while programs are running (agents, builds, dev servers) prompts for confirmation and lists them. Agents resume their conversation on next launch, though an in-progress reply will be cut off.

- Select **Don't ask again** in the dialog or disable the prompt in **Settings → Notifications**.
- Programs inside WSL cannot be inspected from Windows, so WSL terminals are excluded—as are terminals set to [keep running](restoring.md#terminals-that-keep-running).
