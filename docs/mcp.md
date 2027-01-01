# Agents (MCP)

Terminal Rooster has an MCP server, so coding agents can act on it. For example, an agent that has merged a worktree's branch can remove the worktree, and the sessions working in it close with it. An agent asked where a change is can open the file at that line for you to look at. One asked how something works can walk you through it on the project's [code map](features.md#code-map), place by place. An agent told to note something for later can add it to a project's tasks, and one that finished a task on the list can check it off. And one that writes a request to another program can put that connection on the map.

The server is **off by default**. While it is off, agents can't reach the app.

## Turning it on

1. Open **Settings → Integrations** and switch on **MCP server**.
2. Add it to your agent once. Settings shows the commands with this computer's path to `terminalrooster` filled in, each with a copy button:
   - **Claude Code:** `claude mcp add --scope user terminalrooster -- "<path to terminalrooster>" mcp`
   - **Codex:** `codex mcp add terminalrooster -- "<path to terminalrooster>" mcp`
   - **Antigravity:** `agy mcp add terminalrooster -- "<path to terminalrooster>" mcp`
   - **Mistral Vibe:** `vibe mcp add terminalrooster --transport stdio --command "<path to terminalrooster>" --arg mcp`

   Any other agent that runs stdio MCP servers can start `terminalrooster mcp` the same way.

3. Optionally, switch on **Agents use it on their own** (see [below](#agents-using-it-on-their-own)).

   On Windows the commands point at a copy, `terminalrooster-mcp.exe` in the data folder's `mcp` folder, which Terminal Rooster refreshes after it is updated or rebuilt. Agents keep their MCP server running while they run, and Windows can't replace a running program, so a server started from `terminalrooster.exe` itself would block updating it.

## Agents using it on their own

When an agent starts, the MCP server tells it what Terminal Rooster is and what each tool is for. By default that is all, so agents use the tools when you ask them to.

With **Settings → Integrations → Agents use it on their own** switched on, agents are also told when to use the tools without being asked, and to say briefly what they did:

- open the place in a file they are telling you about, such as a bug or the change to look at, with `open_file`;
- open a session for each sub-agent they start in a git worktree, with `open_worktree_session`;
- remove a worktree whose branch they merged, unless you want it kept, with `remove_worktree`;
- add a task for something you ask to be reminded of, or for work outside the task at hand, with `add_task`;
- check a task on the project's list off once they finish its work, with `check_task`;
- show you on the code map where something happens when you ask how it works, with `show_on_code_map`;
- add connections the code doesn't show to the code map, with `link_code`;
- check what uses a function before changing it, with `read_code_map`.

This goes into the MCP server's instructions and into the descriptions of those tools, for agents that don't read the instructions. Agents hear it when they start, so a change reaches agents started after it. An agent started while Terminal Rooster isn't running, or while its MCP server is off, gets the default.

## Tools

| Tool | What it does |
| --- | --- |
| `list_sessions` | Lists the sessions: id, title, project, folder, the agents running in them, and whether the folder was deleted. The session the calling agent runs in is marked `"yours": true`. |
| `close_session` | Closes a session by id. Its terminals stop, along with the programs and agents running in them. |
| `open_worktree_session` | Opens a session in a linked git worktree that shows you what the agent's sub-agents do there (see [below](#watching-sub-agents)). |
| `remove_worktree` | Removes a linked git worktree the way **Worktrees → Remove** does (see [Worktrees](features.md#worktrees)). |
| `open_file` | Shows you a file, at a line if the agent gives one, in the editor files open in (see [Files](features.md#files)). |
| `list_projects` | Lists the projects: id, name, folder, and group. The project of the session the calling agent runs in is marked `"yours": true`. Archived projects aren't listed. |
| `list_tasks` | Lists the tasks of a project's list: id, text, whether it is done, and the session it is linked to. |
| `add_task` | Adds a task to a project's list (see [Tasks](features.md#tasks)). |
| `check_task` | Checks a task off, or puts it back to do. |
| `remove_task` | Removes a task from its list. |
| `read_code_map` | Says what uses a folder, file, or function, and what it uses, from the project's open [code map](features.md#code-map). |
| `search_code_map` | Finds functions, types, files, and folders on the open code map by name. |
| `show_on_code_map` | Shows you places on the code map, numbered and with a note on each (see [below](#showing-places-on-the-map)). |
| `link_code` | Adds a link the code doesn't show, or a note, to the code map. |
| `unlink_code` | Removes one. |
| `list_code_links` | Lists them, with whether the code they name changed since. |

`remove_worktree` takes the worktree's top folder as an absolute `path`. It closes every session working in that folder and waits for their processes to exit. Then git deletes the folder in the background. The tool answers once git is done.

- **Branch:** `branch` is `delete_if_merged` (the default), `delete`, or `keep`. Branches marked **Main** or **Keep** are never deleted.
- **Refusals:** It refuses the repository's main working tree. It refuses a worktree with uncommitted changes, unless `discard_changes` is `true`. It also refuses while programs outside Terminal Rooster's terminals are working in the folder; they are named so they can be stopped.
- **Your own session:** If the agent's own session is in the worktree, the agent stops along with that session, before the answer can reach it. A banner in Terminal Rooster says what the agent removed and which sessions closed.

`open_file` takes the file as an absolute `path` and, optionally, a `line` counted from 1. It opens text in the editor selected under **Settings → Editor → Edit files with**, pictures in the image viewer, and music and videos in the media player without starting playback. The file is not changed.

- **Where:** The file opens in the session the agent runs in, in place of its terminals; click **Terminals** in the tab strip to go back to the agent. If that session is not the one on screen, you are left where you are, and the file is showing when you select the session. An agent that doesn't run in one of Terminal Rooster's terminals opens the file in the session on screen.
- **Keyboard:** The file does not take the keyboard, so what you are typing as it opens doesn't land in it. Click in the file to edit it.
- **Line:** The built-in editor, Neovim, and Vim go to the line, also when the file is open already. A custom editor command opens the file at its top. Pictures, music, and videos have no lines. The agent is told when the line was not gone to.
- **Same file, one tab:** A file in the session's folder is the same open file as when you click it in **Files**, also when the agent reaches the folder through a link or writes the path another way.
- **Refusals:** It refuses a path with no file at it, and a folder. A file the editor can't show (binary, not UTF-8, or over 5 MB in the built-in editor) is not opened, the agent is told why, and the session shows what it showed before.

`add_task` takes the task's text as `title`: up to 2000 characters, on one line or several. The task is added at the end of the project's list, to do, as one typed into the **Tasks** tab is.

- **Session:** The task is linked to no session. While **This session only** is checked in the **Tasks** tab, a task for the agent's own project is linked to the agent's session, as one typed there is linked to the session on screen: the tab then lists it with that session's tasks.
- **Project:** Without `project`, the task goes to the project of the session the agent runs in, whichever project is on screen. With `project`, an id from `list_projects`, it goes to that project.
- **Notification:** You are told as of other things agents do, as loudly as **Settings → Notifications** has it for agents (see [Notifications](notifications.md#tasks-changed-by-agents)): the task goes in the list under the bell, and pops up in the window, or as a desktop notification while Terminal Rooster is in the background. **Show** on the pop-up, its entry under the bell, or a click on the desktop notification goes to the project and opens its **Tasks** tab.
- **Refusals:** It refuses an archived project, and an id no project has. An agent that doesn't run in one of Terminal Rooster's terminals has to give `project`: the task doesn't go to the project on screen in its place.

`list_tasks` lists the tasks of the project of the session the agent runs in, or of the project given as `project`, in the order of the list. Done tasks are listed too, whatever **Show done** and **This session only** are set to. A task linked to a session names it, and one linked to the agent's own session is marked `"yours": true`.

`check_task` takes a task's id from `list_tasks` as `task`, and checks it off as its box in the **Tasks** tab does. With `done` set to `false` it puts the task back to do. A task checked off stays on the list, among the done ones.

`remove_task` takes a task's id as `task`, and deletes the task as its trash button does. It can't be brought back. Agents are told to remove a task only when you ask, or one they added by mistake, and to check off a finished task instead.

- **Notification:** You are told of each, as of a task added: the notification says what the agent did, with the task's first line.
- **Refusals:** They refuse an id no task has, and a task of an archived project. `remove_task` refuses while you are editing the task, so what you typed isn't lost.

### Watching sub-agents

An agent can have sub-agents work in git worktrees of their own. A sub-agent has no terminal: it runs inside the agent's process. `open_worktree_session` opens a session for you to follow one in. It takes the worktree's folder as an absolute `path`, and optionally a `title` and a `project` (an id from `list_projects`). The session goes right after the agent's own, you stay where you are, and a pop-up tells you.

- **What you see:** What the sub-agent was told, what it says, the commands it runs with the start and end of their output, the edits it makes, and its report. It is a view: you can scroll and copy, but not type to the sub-agent. Scrolled up, the bar has **↓ Latest** at its right end, which takes you back down to the latest (as **Shift+End** does). The bar at the bottom says whether it works, finished, or was stopped, and the sessions list shows a spinner while it works.
- **Which sub-agents:** Those that do something in that folder. Each shows from its start as soon as it runs a command there or opens a file, so there may be a short wait; Antigravity sub-agents started directly in the worktree (`Workspace: "branch"` or `"share"`) show from the start. Several in one folder are shown together, each under its name.
- **A shell:** Press **Enter** to open one in the worktree, below the view.
- **After a restart:** The view shows again, for as long as the agent keeps the conversation (30 days in Claude Code unless you changed its `cleanupPeriodDays`, and while Antigravity or Vibe keeps the conversation in its data folder).
- **Claude Code, Antigravity and Mistral Vibe, on this computer:** The view reads the conversations they save as they work. Their formats are their own and may change with a version, and then things may be missing from the view until Terminal Rooster is updated. For other agents, and for agents on another computer, the session has a shell.
- **Refusals:** It refuses the repository's main working tree, and a folder that isn't a worktree of the project's repository. If a compatible read-only view is in the folder already, nothing new is opened, and the agent is told which one it is; a saved one starts again. A waiting ordinary session can become the read-only view; a started terminal or saved scrollback is left unchanged rather than stopped or mixed with another history. If Mistral Vibe has not named its session yet, as can happen just after `/clear`, the call is refused with a request to try again rather than opening a shell that would miss its sub-agents.

### The code map

`link_code` takes `from`, the function the connection starts at, as its file's absolute path, `#`, and its name (`/src/app/client.ts#fetchOrders`; members as the language writes them, `Cart::total` in Rust and `Cart.total` elsewhere). `to` is another function of the same repository, written the same way, or the name of something that isn't code there (`Stripe`). `label` says what the connection is, in up to 200 characters (`GET /orders`). Without `to`, it is a note on `from`.

- **Checked:** A function that isn't there is refused, with the names that are.
- **Kept:** In `.terminalrooster/code-map.json` at the top of the repository, one line for each, so it goes with the code and branches merge. It works without the map being open.
- **Out of date:** Each link remembers the text of both ends. `list_code_links` gives each a `state`: `ok`, that the code changed since, or that it is gone. Adding the same link again confirms it.

`read_code_map` takes a `place`: a folder, a file, or a function in one. It needs the project's map to be open in Terminal Rooster, on screen or not, and says so when it isn't. It answers once the map has caught up with the files, also with what the agent just wrote, and after 40 seconds with what is known so far (`incomplete`). Uses that no language server confirmed are marked `unconfirmed`.

`search_code_map` takes a `path`, any file or folder of the project, and a `query`: words that each have to be in a part's name or in the path to it. It gives up to 40 places, the best match first, as the other tools take them, with each one's line and how many others use it and it uses. Like `read_code_map`, it needs the map to be open.

To have an agent fill in a project's connections, ask it to, for example: "Find the HTTP requests and their handlers, and add them to the code map."

#### Showing places on the map

Ask your agent, for example: "Show me on the map what happens when I close a session." It calls `show_on_code_map` with a `title` and up to 30 `places`, in the order to look at them. Each is a `place`, written as for `read_code_map`, with a `note` on what happens there.

- **Where:** The map opens, if it isn't open yet, in the session the agent runs in, in place of its terminals, as a file does with `open_file`. It doesn't take the keyboard. In another session than the one on screen, it shows once you select that.
- **Checked:** A function that isn't there is refused, with the names that are. So are places in more than one project.
- **What the agent hears:** Which places in a row don't use each other directly in the code. That may mean it left out a step, or that they are connected in a way the code doesn't show, which `link_code` can add.
- **Kept:** Until you click **✕**, the agent shows others, or the map closes. It isn't saved. Places the code no longer has lose their mark.

Projects on another computer have no code map yet, so these tools refuse agents there.

## Agents on another computer

Agents in the terminals of a [project on another computer](remote.md#agents-and-the-mcp-server) reach the same tools. They are added to the agent there, with a script Terminal Rooster keeps on that computer (`~/.terminalrooster/terminalrooster-mcp`; on Windows a program, `mcp\terminalrooster-mcp.exe` in that folder), and their calls come over the project's SSH connection. `list_sessions` gives a `host` for sessions on other computers, and `list_projects` for projects there. The paths such an agent gives are its own computer's.

## How it works

`terminalrooster mcp` is a small MCP server that speaks protocol revision 2025-11-25 over standard input and output. Clients that also speak the newer 2026-07-28 revision fall back to it.

It passes each tool call to the running app over a loopback connection. While the server is on, the app writes the connection's port and a token to `mcp.json` in its [data folder](installing.md), and it deletes the file when the server is switched off or the app quits. Without that file, tool calls answer that Terminal Rooster isn't running or its MCP server is off.

The app tells which session called by walking up from the MCP server's process to a terminal's shell. Its own log file is `terminalrooster-mcp.<date>.log` in the logs folder.
