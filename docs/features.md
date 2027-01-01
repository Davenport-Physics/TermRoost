# Features

All state persists automatically to SQLite as you work: projects, sessions, split layouts, focus, tasks, notes, window geometry, terminal scrollback, and working directories. After a close or crash, Terminal Rooster reopens right where you left off (see [Restoring](restoring.md)).

## Projects and sessions

- **Projects:** Listed on the left, each bound to a working directory: on this computer, or on another one you reach with SSH: add it under **SSH connections** (left of **+**), then pick a folder there (see [Projects on other computers](remote.md)). Hover a project to copy its path.
- **Sessions:** Vertical per-project list; double-click to rename. Each session holds terminals arranged in horizontal or vertical splits.
  - Hover over any session for its buttons, without switching to it: new [worktree](#worktrees) (in a Git repository), rename, remove its worktree, and delete.
  - **Close all**, beside the **Sessions** heading, closes every session of the project after asking, and lists the programs still running in them. The project stays, with its tasks and notes.
- **Quick search (`Ctrl+Shift+P`):** Filters projects matching every word you type against project name or folder (case-insensitive).
  - `Enter` opens the top match and restores the full list.
  - `Esc` clears the search and returns focus to the terminal; **✕** clears the search only.
  - Next/previous and reorder actions operate within the filtered results while searching.
- **Recent:** Turn on **Settings → Appearance → Show recent projects** to list the projects you last typed into, or that last sent an alert, again over the others, one line each, in the order they have in the list. Looking at a project doesn't make it recent. What you use is noted while it is off too, so the section is filled as soon as you turn it on.
  - The heading's **⋯** menu sets how many show: 3, 5 (the default), 7, or 10. For any number from 1 to 20, slide **Settings → Appearance → Recent projects to show**.
  - Hover one to copy its path, as in the list under it.
  - Right-click one and choose **Remove from Recent** to take it out until you type into it again or it sends an alert; the one used before it takes its place.
  - Click **Recent** or **All projects** to fold that part. With **All projects** folded, only the recent ones show, and next/previous project and moving a project go through those; the heading stands in for the rest (the selection, what runs, alerts). A search still looks through every project.
- **Opening a terminal's folder:** Click the folder button in a terminal's title bar to open the folder it is in with your file manager (Explorer, Finder, or your Linux default). bash and PowerShell report their folder at every prompt, through [shell integration](notifications.md#shell-integration). The button opens the session's folder when the terminal's isn't known: its shell doesn't report it, or is somewhere without a path on this computer (inside WSL, or after `ssh`), or on a [network share the session isn't on](notifications.md#shell-integration). Narrow terminals, and those shown in their own window, don't have the button.
- **Starting agents:** Pick Claude Code, Codex, Grok, Antigravity, or Mistral Vibe from a terminal's **Start agent** menu or its settings. If the agent isn't installed, Terminal Rooster shows its maker's install command and, once you confirm, runs it in that terminal and then starts the agent. The installers put agents in your home folder, and terminals find them without a restart. Installing is offered from bash, zsh, sh, PowerShell, and cmd, but not from WSL or MSYS2. Mistral Vibe installs with its maker's script on Linux and macOS, which installs uv too when it is missing; on Windows it installs with `uv tool install --python 3.14 mistral-vibe`, so `uv` must already be on the terminal's PATH there.
- **Mythos sessions:** The shield button in the sessions header starts Claude Code with Claude Mythos 5.2 in a session of its own, for an API key whose workspace has access to it. Your Claude Code login and other sessions stay as they are.
  - Say what to do (or leave it empty and say it in the terminal), and pick what it may do without asking: **Plan**, **Ask**, **Edit**, or **Auto**. `Ctrl+Enter` starts.
  - It works in a new [worktree](#worktrees), on a branch named after the task unless you type a name, or in the session's folder.
  - The terminal asks for the API key; paste it and press `Enter`. It isn't shown, and a key pasted before the terminal asks waits until it does (`Ctrl+C` stops the waiting, and drops what you typed). Claude Code asks once whether to use a key it hasn't seen, with **No** selected: choose **Yes**.
  - Terminal Rooster doesn't save the key, so the terminal asks again after a restart, then resumes the conversation, or starts with your task if there isn't one yet. The task is kept in Terminal Rooster's data folder until then.
  - Only Claude Code gets the key, and with it the commands Claude runs. Other programs you start in that terminal later don't.
  - Needs bash, zsh, or PowerShell (not WSL), and a project on this computer.
- **CPU and memory use:** Turn on **Settings → Appearance → Show CPU and memory use** to see, in the bar above the terminals, how busy the computer of the session on screen is: this one, or the one its project is on. The figures turn red from 90%; hover them for the computer's name, its processors, and its memory in GB.
- **Column widths:** Drag the line at the right edge of the projects or the sessions to make room for long names; double-click it to go back to the usual width. Widths are remembered; a small window shows the columns narrower.
- **Reordering:** Drag projects or sessions up or down (a drop line previews the target; drop outside to cancel), or use the [move shortcuts](shortcuts.md).
- **Groups:** Drop a project onto another to group them. Click a group to fold it; its **⋯** menu (or a right-click) renames, archives, or deletes it. Deleting a group deletes the projects it lists, after asking.
- **Archiving:** Right-click a project and choose **Archive** (also offered when deleting it) to take it out of the list with its sessions, tasks, notes, and scrollback. Its terminals stop; archiving asks first only if that stops running programs or closes unsaved files. The archive button beside the bell (shown, with how many projects are in it, while something is archived) opens what is archived:
  - **Restore** puts a project back about where it was, in its group, and its terminals start as after a restart (agents resume their conversations). A project whose folder no longer exists can't be restored, only deleted.
  - A group's archived projects are listed under its name, to restore or delete together.

## Files

Open the session's folder in the right panel's **Files** tab (`Ctrl+Shift+F`). When the focused terminal reports a directory outside the session's starting folder, Files shows that directory. Anywhere inside the starting folder, Files shows the whole starting folder.

- **File tree:** Click folders to expand/collapse and files to open them in the main view alongside a tab strip (**Terminals** plus open files, commits, and diffs). Git-ignored paths (`.gitignore`, `.git/info/exclude`, global excludes) appear dimmed; `.git` is hidden. Updates automatically via filesystem watch, falling back to periodic polling when unsupported.
- **Uncommitted changes:** For a session in a Git repository, the tree marks what is not committed yet, at the end of each line (hover a mark for the words):
  - **A changed file** shows a letter, and its name takes the letter's color: **M** modified, **U** new (untracked), **A** added, **R** renamed, **C** copied, **!** in conflict, **D** removed from Git but still in its folder. The colors are those of the file's badge under [**Uncommitted changes**](#commits-and-changes) in the Git tab.
  - **A folder with changes anywhere inside it** shows the sessions list's amber square with how many, so a collapsed folder still says there is work in it. Files deleted from it count too, though the tree has no line for them.
  - **A new folder** is marked **U**, along with everything in it that Git doesn't ignore. Another repository or working tree inside it is marked as one thing: its files are its own to commit.
  - **A change you [ignored](#commits-and-changes)** keeps a gray letter on its file and is not counted in its folders.

  The marks follow the files on their own, within ~2 seconds.
- **From an agent:** With the [MCP server](mcp.md) on, an agent can open a file the same way, at a line, for example to show you where an uncommitted change is.
- **Tab management:** Drag a file, commit, or diff tab to reorder it, or right-click it and choose **Move tab left** or **Move tab right**. **Terminals** stays first. The same menu can close the tab, other tabs, or tabs to its left or right. Right-click **Terminals** for **Close all other tabs**. Unsaved files prompt together in one dialog.
- **Creating and revealing files:** Click **+** to create a file relative to the root of the file tree (nested paths like `docs/notes.md` create intermediate directories; `Enter` creates and opens, `Esc` cancels). Right-click any entry, the folder header, or empty space in the tree for **New file**, **New folder** (named the same way; nested names like `docs/api` work too), or **Show in Explorer** (**Open in Explorer** for folders; on Linux, selects the file in your default file manager if supported, or opens its folder).
- **Renaming:** Right-click a file or folder and choose **Rename** to type its new name where it is shown (`Enter` renames, `Esc` cancels). A file's name is selected up to its extension, so typing replaces just the name. A name that is taken is refused, and a name can change in case only (`readme.md` to `README.md`). Open folders and files open in the built-in editor, image viewer, or media player follow the new name; a file open in Neovim or Vim keeps its old path.
- **Deleting:** Right-click a file or folder and choose **Delete…** to move it to the Recycle Bin (the Trash on macOS and Linux) after confirming. Files open from it close, except those with unsaved changes (which can still be saved back) and those open in Neovim or Vim. If the bin can't take it—on Windows, a drive without a Recycle Bin (a network share, a WSL folder) or something too big for it—nothing is deleted until you confirm **Delete for good**. The one exception is a single file too big for the bin on a drive whose files can't have a second name to restore them from (FAT, exFAT): Windows deletes it for good, and a notice says so.
- **Moving files:** Drag a file or folder onto another folder (or onto a file inside it) to move it there; drop it on empty space to move it to the root of the file tree. The folder it would go into lights up. Open folders and files open in the built-in editor, image viewer, or media player follow the move; a file open in Neovim or Vim keeps its old path. Nothing is overwritten: if the name is taken, the move is refused with a message.
- **Files from other apps:** Drop files or folders from your file manager onto a folder in the tree (or empty space, for the root of the file tree) and choose **Move** or **Copy**. On Windows the folder under the pointer lights up while you drag. On macOS and Linux (X11) the drop position isn't known, so files dropped anywhere on the window while **Files** is open go to the root of the file tree; Wayland doesn't deliver dropped files. Moving to another drive copies, then deletes the originals.

### Search and replace

Press `Ctrl+Shift+S`, or click the magnifier at the top of the **Files** tab, to search for text in the folder shown by Files. The dialog opens over everything else; the shortcut again, `Esc`, or a click outside closes it.

- **Searching:** Matches are listed as you type, under their files. **Aa** matches case, **W** only whole words, and **.\*** reads what you typed as a regular expression (the Rust `regex` syntax). A pattern matches inside a line, unless it contains `\n`: then it can match across lines. What is searched is what is saved on disk.
- **Which files:** What Git ignores is left out (check **Ignored files** to search it too), as are `.git`, binary files, files over 32 MB, and links. **Only in** and **Not in** take patterns separated by commas, written as in `.gitignore`: `*.rs`, `*.{rs,toml}`, `docs` (a file or folder of that name, anywhere), `./build` or `src/gen` (from the search root), `!*.md` (but not these). Right-click a folder in the tree and choose **Search in folder…** to search only that folder; for a folder Git ignores, **Ignored files** is checked for you.
- **Results:** `↑` / `↓` and `PgUp` / `PgDn` select a match, and the lines around it show below the list, as the file is now. `Enter` or a double-click opens the file at that line. Click a file to fold its matches away (or **Collapse all**), **✕** takes a match or a file off the list, and the round arrow searches again. A search lists the first 10,000 matches.
- **Tabs:** **+** starts another search, with the same switches and file patterns. A search stays on its tab with what it found until you close it (**✕**, or **Close all**) or quit, so the dialog comes back as you left it. Each folder has tabs of its own.
- **Replacing:** `Ctrl+Shift+H`, or the arrow left of the search field, shows **Replace with**; the list then shows what each match becomes. **Replace** on the selected match or on a file replaces just that, and **Replace all** asks first (and says so when the search stopped at 10,000 matches: the rest stay). For a regular expression, `$1` and `${name}` stand for its groups, `$&` for the whole match, `$$` for a dollar sign, and `\n` and `\t` for a line break and a tab. **AB** keeps each match's case (`old` → `new`, `Old` → `New`, `OLD` → `NEW`).
- **What gets replaced:** Only the matches listed, in the files on disk; everything else in a file stays byte for byte. A file is left alone, with a note saying so, if it changed since it was searched, has unsaved changes in the built-in editor, or isn't UTF-8. Replacing can't be undone here (Git can). Files open in the built-in editor show the new text.

### Code map

Press `Ctrl+Shift+G`, or click the map button at the top of the **Files** tab, to see the project as a map: its parts as boxes, and arrows from what uses something to what it uses. It opens in a tab beside **Terminals**; the shortcut again goes back to the terminals.

- **The whole project:** The map shows everything at once: folders hold files, and files hold functions and types. The more code is in a box, the larger it is, and what uses other code stands roughly left of it. A folder that has nothing to do with those beside it, such as one of build scripts, stands well apart from them; the project's largest parts, and the two sides of a Tauri app, stand a little apart. Without its language server it isn't known what a folder uses, so it stays with every folder that has something it names. Scroll to zoom in, and boxes open up as they get large enough to read what is in them; drag to move. Double-click a box to go to it, and a function you are at to see its code. The line under the map says what the pointer is at.
- **Arrows:** They go from what uses something to what it uses, and merge into fewer as you zoom out. With nothing picked, only the strongest between the parts of each folder and file are drawn. Point at a box, or click it, to see all of its own: those in the accent color lead to what it uses, the others come from what uses it.
- **Search:** Type in **Search the map** beside it, or press `Ctrl+F`. Functions, types, files, and folders with those words in their name, or in the path to it, light up on the map as you type, and are listed with the best match first. A path, such as `store/mod.rs`, finds the file. `Enter` or `F3` goes to the next, `Shift+Enter` or `Shift+F3` to the one before, and `Esc` clears first what is picked, then the search. What agents said of the code is searched too, so `GET /orders` finds both ends of that link.
- **Shown by an agent:** Ask an agent where something happens, or how something works, and it can point to it on the map (see [Agents](mcp.md#showing-places-on-the-map)). The places are numbered and joined in order, and listed beside the map with what the agent says of each. **Start** and **Next** go from one to the next, **Show all** shows them together, and **✕** takes them away. A dashed line joins two places that don't use each other directly in the code.
- **One part at a time:** **Parts** at the top shows one folder, file, or function by itself, with all it has to do with: for a function, everything that calls it on its left and everything it calls on its right. **Focus**, beside a function you picked, goes straight there. Double-click a box to go into it. Boxes with a dashed edge are outside what you are looking at. **Whole** goes back to the whole project.
- **Finding your way:** The path at the top leads back up, the project's name to all of it, and the mouse's back button goes back a step, in either view.
- **What is picked:** Click a box to list, beside the map, the functions that use it and those it uses. Click one to go to it. **Show code** opens the file there.
- **Live:** Files are read again as they are saved, by you or an agent. What is new is green, what changed is yellow, and what is gone is red, with everything else staying in its place. A new folder may move once, when the language server has said what it has to do with. A list beside the map names the functions that changed, and what came to use what. **Clear changes** starts over from how things are now.
- **Commits:** **Compare** lists the branch's latest commits. Click one to see what changed since it, or **Only this** to see what that commit itself changed; **✕** goes back to what is there now. **Show on the code map** in the menu of a commit in the Git tab's log does the same as **Only this**. Nothing is checked out: the commit's code is read from Git. What its calls refer to comes from the same functions as they are now; where that can't tell, a call is marked as a guess (**by name**) or, if several things are called so, left out.
- **Links from agents:** An agent can add what the code doesn't show, such as which handler answers an HTTP request, or that a function talks to Stripe (see [Agents](mcp.md#the-code-map)). These are drawn in long dashes with their label on them, and things that aren't code get a box of their own. A yellow label means that the code at either end changed since. Pick a part to see what was said of it, and click **✕** beside a link to remove it. They are kept in `.terminalrooster/code-map.json` in the repository: commit it with the code.
- **Tauri apps:** A window's `invoke("load")` leads to the Rust command `load`, also through the bindings tauri-specta writes, and an event leads from where it is sent (`emit`) to where it is heard (`listen`), on either side. The name has to be written in the call itself. It is a guess, and dotted, where the call goes through a function of the app's own, such as `safeInvoke("load")`, where several commands have that name, or where only one of the two files names something of Tauri's. Vue and Svelte files aren't read, so calls from those aren't shown.
- **What is left out:** Tests and examples, until you turn on **Tests**. Places that only name a type, without calling anything, until you turn on **Types**. What Git ignores, files over 1 MB, and minified code are never shown.
- **How it knows:** What each name refers to is asked of the same [language servers](#language-support-in-neovim) the editor uses, so two functions of the same name are told apart. The first time, that takes as long as the server needs to load the project (for a large Rust project, half a minute or more). A bar shows how far it is; the map can be looked at and searched meanwhile, but has few arrows yet, and may be rearranged once all of them are known. The server uses as much memory as it does for the editor. Names the server couldn't place, usually code for another system, are counted as **unresolved** at the top; hover over it to see where they are. A dotted arrow is a guess from a name that only one function has, where no server could confirm it.
- **What it can't see:** Uses that aren't in the code as such, like a request to another program over HTTP, or a function found by its name at run time; an agent can add those. A call through an interface or trait leads to the interface, not to each type that implements it.
- **Languages:** Rust, C#, JavaScript, TypeScript, Python, Go, Dart, OCaml, and Haskell. A language whose server isn't installed is offered for installing under the map. Projects on another computer have no map yet.

### Built-in editor

Files opened from **Files** can be edited directly in place:

- **Editing & formatting:** `Ctrl+S` saves, `Ctrl+Z` undoes, `Ctrl+Y` / `Ctrl+Shift+Z` redoes, and `Tab` / `Shift+Tab` matches the file's existing indentation style. Syntax highlighting is automatic by file name, and saving preserves line endings (`LF` / `CRLF`) and UTF-8 BOMs. Scrolling never waits for it: in a long file, lines far down are colored at once as the lines just above them suggest, and corrected a moment later if a comment or string from further up runs into them.
- **Formats under other names:** Files written in a known format under another name are colored as that format: JSON (`.jsonc`, `.jsonl`, `.arb`, `.webmanifest`, `.babelrc`…), XML (`.csproj`, `.props`, `.targets`, `.slnx`, `.resx`, `.config`, `.plist`, `.axaml`…), TOML (`Cargo.lock`, `uv.lock`, `poetry.lock`), YAML (`pubspec.lock`, `.clang-format`, `.prettierrc`), INI (`.npmrc`, systemd units), `.env.*`, `.dockerignore` and other ignore files, `Dockerfile.*`, `CMakeLists.txt`, `requirements*.txt`, `.jsx`, `.mjs` / `.cjs`, `.h`, `.fs`, `.cshtml` / `.razor` (markup only), `go.mod`, `dune` files, and copies such as `settings.json.example`. PowerShell and Visual Basic have no highlighting.
- **Theme:** **Settings → Editor → Theme** picks the colors of code: Tokyo Night (Night, Storm, Moon), Catppuccin (Mocha, Macchiato, Frappé, Latte), One Dark, One Light, Dracula, Gruvbox (Dark, Light), Nord, Monokai, Solarized (Dark, Light), GitHub Light, Inspired GitHub, and Ocean. A chosen theme brings its own page: background, text, selection, and line-number colors. **Match the interface** (the default) keeps the interface's background, with Ocean's code colors in a dark interface and Inspired GitHub's in a light one. Diffs are on the interface's background: they use the chosen theme when it is made for that tone, and otherwise the default for it.
- **Unsaved changes & limits:** A `●` indicator marks dirty tabs; closing a file, deleting its session, or quitting asks first. Open tabs reopen after restart (unsaved edits do not). Binary, non-UTF-8, and >5 MB files do not open.
- **External edits:** Changes made on disk (e.g., by an agent) are detected within a few seconds and on window focus. Clean files reload automatically (preserving undo to the previous content); dirty files show a **Reload** / **Keep mine** banner, and deleted files offer to re-save. Saving over an externally modified file asks first.
- **Line numbers:** Shown in a gutter beside the text, never part of it, so selecting and copying lines takes only their text. Click a number to select its line, or drag down the numbers to select several. `Shift`+click selects from the cursor to the click. Turn them off in **Settings → Editor → Line numbers**.
- **Changes since the last commit:** A strip beside the line numbers marks lines you added (green) or changed (accent color), and a red dash marks where lines were removed. It compares the text as it is now, saved or not, with the file in `HEAD`, and follows commits and checkouts within a few seconds. Files git doesn't track yet show no marks.
- **Minimap:** A strip at the right edge shows the file in miniature, each character drawn small in its syntax color, with the part on screen shaded and the same marks for added, changed and removed lines. Click a spot to scroll there (the cursor stays where it is), or drag to scroll. A file too long to fit moves through the strip as you scroll; the thin lane at the strip's right edge always stands for the whole file, so every change is in sight and one click away. Turn it off in **Settings → Editor → Minimap**; an editor too narrow for it leaves it out.
- **Find:** `Ctrl+F` opens a box at the top right of the file, filled with the selection or the word at the cursor. Matches are found as you type, each one shaded, and the first from the cursor on is selected. `Enter` / `Shift+Enter`, `F3` / `Shift+F3`, or the arrows go to the next / previous one, round past either end, and the box counts them (`3 of 12`). **Aa**, **W** and **.\*** match case, whole words, and regular expressions, as in [Search and replace](#search-and-replace). `Esc` closes it and leaves the match selected. It looks through the text as it is in the editor, saved or not.
- **Menu:** Right-click the text (or press `Shift+F10` / the menu key) for Undo, Redo, Cut, Copy, Paste, Select all, Find, and the language features below, each with its shortcut. A right-click on the selection keeps it; elsewhere it moves the cursor there.
- **Shortcuts:** The editor's shortcuts are its own: they apply while a file has the keyboard, and there win over the app's. Change them under **Settings → Keyboard shortcuts → Editor**, or without leaving the file through **Keyboard shortcuts…** at the bottom of the menu.

#### Language features

**Code completion** opens a list at the cursor as you type. For example, in a Rust project that uses `tracing`, type `use tracing::` to see its exports. Use `↑` and `↓` to choose, `Enter` or `Tab` to insert, and `Esc` to dismiss. You can also click a suggestion or press `Ctrl+Space` to open the list. Local files use their installed language server. Files without one, including remote files, offer matching words and qualified names from nearby lines.

With a language's server installed (see [Language support](#language-support-in-neovim); the same servers, offered below the editor when missing), the built-in editor can:

- **Go to definition** (`F12`, or `Ctrl`+click): jumps to where the symbol at the cursor is defined, opening its file if needed. **Go back** (`Alt+Left`) and **Go forward** (`Alt+Right`) return along the way you came, and so do the mouse's back and forward buttons, wherever the pointer is. With several definitions, a list lets you pick.
- **Show usages** (`Shift+F12`): lists what refers to the symbol at the cursor (a variable, a function, a class), where it is declared included, each with its file, line, and the line's text. Click one to go there, opening its file if needed; **Go back** returns. **Settings → Editor → Show usages in** picks where, as it does for [Neovim](#language-support-in-neovim):
  - **List below** (the default): under the file. It stays open, also under the files you go to, until you close it.
  - **Popup:** at the cursor. `↑` / `↓` and `Enter`, or a click, go to a usage; `Esc` closes it.
  - **Right panel:** the **Usages** tab of the right panel, grouped by file.
- **Usages in the file:** click a name, double-click it, or move the cursor onto it, and every place in the file that names the same thing is shaded: the same variable, field, or type, not just the same letters. In `point.x`, clicking `point` shades that variable and clicking `x` shades that field. Where the language server says it is written to (`x = 2`, `x += 1`), it is framed as well. The shading stays while the cursor moves among those places, and goes when you type. A file with no server, or whose server is still starting, shades the same whole word instead.
- **Show type and docs** (`Ctrl+I`): a card with the symbol's signature and documentation.
- **Rename** (`F2`): type the new name in the box that opens on the symbol. Open files are changed in the editor (one undo step each, saved when you save); other files are rewritten on disk.
- **Format file** (`Shift+Alt+F`): formats with the language's formatter (rustfmt, for Rust) as one undo step.
- **Errors and warnings:** underlined in the text as the server finds them. The line under the editor counts them (click the count, or press `Shift+Alt+P`, for the list; click a problem to go to it) and shows the message of the one the cursor is on. `F8` / `Shift+F8` step through them.

The line under the editor names the server and shows when it is loading a project. A server starts with the first file of a project and is ended a few minutes after its last file closes. Projects configured for Tailwind CSS also get class-name suggestions from the installed Tailwind server. The ESLint integration runs in Neovim.

### Image viewer

PNG, JPEG, GIF (first frame), WebP, BMP, ICO, TIFF, TGA, QOI, PNM, and SVG files up to 64 MB open in the image viewer—even when Neovim is your configured editor.

- **Zoom and pan:** Raster images open fit-to-pane without upscaling (SVGs scale to fit). Scroll to zoom around the cursor (snapping at 100% and fit), drag to pan, and double-click or use **Fit** / **100%** to toggle zoom.
- **Details:** Displays a checkerboard behind transparency, crisp pixel edges when zoomed in, and live-reloads on disk changes at the current zoom level.
- **SVG editing:** Click **Edit as text** to open an SVG as source (or in Neovim), and **Show picture** to return to the preview after saving.

### Music and video

Click a music file or video in **Files** to play it in a file tab. This works with either editor setting. One file plays at a time: playing another pauses the first where it is. Music keeps playing when you move to another file, session, or the settings. A video pauses when you move away from it. Closing the tab stops playback. Tabs restored after a restart open paused.

- **Music** plays directly in Terminal Rooster. Supported formats include MP3, WAV, FLAC, Ogg Vorbis, AAC, M4A with AAC audio, and AIFF. Click the waveform to jump to a point in the track.
- **Video** requires `ffmpeg` and `ffprobe` on your computer's `PATH`. The player opens MP4, M4V, MOV, MKV, WebM, AVI, MPG, MPEG, OGV, WMV, and FLV files with codecs supported by your FFmpeg installation. The preview fits within 1280 × 720 at 30 frames per second. Click the video to pause or resume.
- **Controls** show elapsed time and duration. Drag the timeline to seek, adjust **Volume**, or use **Stop** to return to the beginning. The meters show peak audio levels in dBFS. A peak at 0 dBFS reaches full scale.
- **Speaker:** The file that is playing shows a speaker on its tab, its session, and its project. Click any of them to mute playback without stopping it. The speaker is then crossed out; click it again to turn the sound back on. The same button sits beside **Volume**, and moving the volume also turns the sound back on.

Local files stream from disk. In an SSH project, the player downloads a temporary copy of the file and plays it on your computer. Remote playback supports files up to 32 MB.

### Neovim

In **Settings → Editor**, choose **Edit files with: Neovim or Vim** to open files inside an embedded terminal running Neovim (falling back to Vim), or set a custom editor command (the file path is appended automatically).

- **Behavior:** `:q` closes the tab. Focus events pass through so `autoread` picks up external edits. `Ctrl+Shift` shortcuts and `Alt+Arrows` remain handled by Terminal Rooster.
- **Closing:** Closing a file tab sends `:qa` to Neovim/Vim (staying open and focusing the tab if there are unsaved buffers), terminates other custom editors, and prompts before quitting Terminal Rooster.
- **Installing on Windows:** If `nvim` is not on `PATH`, click **Settings → Editor → Neovim → Install and use** to download a pinned official release, verify its SHA-256, and extract it via Windows' `tar.exe` into `%LOCALAPPDATA%\TerminalRooster\data\nvim` (delete that folder to uninstall). Any `nvim` on `PATH` takes precedence. Four theme plugins come with it (tokyonight.nvim, catppuccin, gruvbox.nvim, and kanagawa.nvim; about 3 MB from GitHub, each at a pinned commit and checked against its SHA-256), in `%LOCALAPPDATA%\TerminalRooster\data\nvim-themes`. A Neovim installed before they came with it gets them from **Settings → Editor → Neovim themes → Install**.
- **Git in the Windows download:** Terminal Rooster also installs [Fugitive](https://github.com/tpope/vim-fugitive). Open a file in a repository and type `:Git` to see its status. Press `g?` there for staging and commit shortcuts, or use `:Gdiffsplit` from a file for a side-by-side diff. Fugitive uses Git on your PATH or the Git included with Terminal Rooster's Bash. If Terminal Rooster already installed Neovim, it downloads just the plugin in the background the next time the app starts. Open a new Neovim session after the download finishes.
- **Installing on Linux:** Install via your package manager (`apt`, `dnf`, `pacman`). Settings indicates when Neovim isn't found.

### Language support in Neovim

By default, Neovim launches with Terminal Rooster's bundled `init.lua` (`nvim -u`) unless you already have an `init.lua` or `init.vim` (toggleable in **Settings → Editor → Terminal Rooster's Neovim setup**; custom editor commands always use your config). This provides inline diagnostics, auto-completion, hover (`K`), go to definition (`gd`), rename (`grn`), code actions (`gra`), and usages (`grr`).

| Languages | Server | Installer |
| --- | --- | --- |
| Rust | `rust-analyzer` (with Clippy) | `rustup` |
| C# | Roslyn (`roslyn-language-server`, auto-discovers solutions/projects) | `dotnet tool` (.NET 10 SDK) |
| JavaScript, TypeScript, React | TypeScript 7 (`tsc --lsp`) | `npm` |
| HTML, CSS, JSON, ESLint | `vscode-langservers-extracted` | `npm` (Node.js 18+) |
| Tailwind CSS | Tailwind CSS IntelliSense | `npm` (Node.js 18+) |
| Dart, Flutter | Dart analysis server (`dart language-server`) | Comes with the Dart SDK (Flutter's own SDK when Flutter is on `PATH`) |
| Python | Pyright | `npm` (Node.js 18+) |
| Go | `gopls` | `go install` |
| OCaml | `ocaml-lsp-server` (`ocamllsp`) | `opam`, into the switch it has selected |
| Haskell | Haskell Language Server | A pinned download on Windows; GHCup where it is on `PATH` |

- Servers install into `%LOCALAPPDATA%\TerminalRooster\data\lsp` (or your platform's local data dir) using your existing `npm`, `dotnet`, `rustup`, `go`, or `opam` toolchains.
- **Missing runtimes on Windows:** If Node.js (18+), the .NET 10 SDK, the Dart SDK, or Go (1.21+) isn't on `PATH`, installing a language that needs it first downloads a pinned release (Node.js LTS, the latest .NET 10 SDK, the latest stable Dart SDK, or the latest stable Go), verifies the hash its publisher lists (SHA-256 for Node.js, Dart, and Go, SHA-512 for .NET), and unpacks it into `lsp\node`, `lsp\dotnet`, `lsp\dart`, or `lsp\go`. Those copies are used only to install and run language servers; nothing on the system changes (the .NET SDK's first run doesn't add to your `PATH` or create a development certificate). The install offer and **Settings → Languages** state the download size. Elsewhere, missing runtimes are flagged rather than installed.
- Opening a file without a server offers **Install** / **Not now** below the editor; **Settings → Languages → Install all** installs and updates all servers automatically, except that Haskell's and OCaml's (gigabytes of downloads, a long build) wait until a file of theirs is first opened. Each language also has its own **Install** button there. Newly installed servers attach immediately to open Neovim buffers.
- **Theme:** With the setup, Neovim is colored as the built-in editor is: in the theme chosen under **Settings → Editor → Theme**, applied as the colorscheme `terminalrooster`. With **Match the interface**, Neovim keeps the terminal's background. Once the theme plugins are installed (see [Neovim](#neovim)), **Settings → Editor → Neovim theme** can give Neovim one of their colorschemes instead: `tokyonight-night`, `-storm`, `-moon`, `-day`; `catppuccin-mocha`, `-macchiato`, `-frappe`, `-latte`; `gruvbox-dark`, `-light`; `kanagawa-wave`, `-dragon`, `-lotus`. A change shows in the Neovims that run already.
- **Usages:** `grr`, or **Show usages** in Neovim's right-click menu, lists what refers to the name under the cursor (a variable, a function, a class). **Settings → Editor → Show usages in** picks where:
  - **List below** (the default): Neovim's own list under the file. `Enter` goes to a usage; the list stays open.
  - **Popup:** a list at the cursor. `Enter` or a click goes to a usage, `Esc` or `q` closes it.
  - **Right panel:** the **Usages** tab of Terminal Rooster's right panel, which is there while this is chosen. The usages are grouped by file; click one and the Neovim that listed them goes to it.

  A change holds in the Neovims that run already. The built-in editor follows the same setting (see [Language features](#language-features)).
- ESLint and Tailwind activate only in projects configured for them. Visual Basic gets syntax highlighting only (Roslyn's published server does not load VB projects).
- **Python:** Pyright checks against a project's own environment when it has one in `.venv` or `venv` at its top.
- **Go:** `gopls` is built from source with `go install` (about a minute); what Go downloads and compiles for that is deleted afterwards. A Go on `PATH` older than 1.21 can't build `gopls` and is passed over. A Go that Terminal Rooster downloaded keeps the modules and build files of your projects in `lsp\go-files`, not in your user folder; Go and `gopls` still keep small caches and usage counters of their own in `%LOCALAPPDATA%\gopls`, `%LOCALAPPDATA%\goimports`, and `%APPDATA%\go`.
- **Haskell:** A `haskell-language-server-wrapper` on `PATH` (GHCup's) is used as it is, and where `ghcup` is on `PATH`, **Install** has it install the server. Otherwise, on Windows, the versions GHCup recommends are downloaded as pinned files, each checked against the SHA-256 GHCup lists: Haskell Language Server (413 MB), plus GHC (349 MB) and Cabal (15 MB) when they aren't on `PATH`. GHC comes as a `.tar.xz`, which Windows' own `tar` must be able to unpack; where it can't, the install says so before downloading. Unpacked, all three take about 5.4 GB in `lsp\hls`, `lsp\ghc`, and `lsp\cabal`; that Cabal keeps its package list (1.2 GB, fetched as the last step of the install) and what it builds in `lsp\cabal-home`. The download holds a server for each of GHC 9.6.7, 9.8.4, 9.10.3, 9.12.2, 9.12.4, and 9.14.1.
- **OCaml:** `ocamllsp` reads what one version of OCaml compiled, so it is built beside that OCaml: **Install** has opam build `ocaml-lsp-server` in the switch it has selected, and the server starts from that switch through `opam exec`. A project with a switch of its own (`_opam`) gets the server from there instead, once `ocaml-lsp-server` is installed in it; with an opam that has no switch selected, only such projects have a server, and the Languages row says a switch is needed. Without opam on `PATH`, Windows downloads opam (13 MB, SHA-256 checked) into `lsp\opam`, sets up an opam root of Terminal Rooster's own in `%LOCALAPPDATA%\TerminalRooster\data\opam` (with the Cygwin opam keeps for building), and builds OCaml 5.5.2 and the server there: about 15 minutes and 1.6 GB; your own shell and opam settings aren't touched. That root's path is kept short because opam unpacks sources with paths near Windows' 260-character limit: with a user name past about 24 characters the build fails. Where the path has a space (a user name with one), opam itself keeps the root's files in `C:\opamroot` instead. As in other editors, `ocamllsp` knows a project's modules and libraries once the project is built (`dune build`).

## Tasks

Manage per-project tasks in the right panel's **Tasks** tab (`Ctrl+Shift+K`). Mark items complete and link tasks to sessions via the dropdown or by dragging a task onto a session in the sidebar or onto a terminal pane. Sessions show a badge with their open task count. Each task has buttons that copy its text, edit it, and delete it.

Editing a task (the pencil, or double-click its text) opens its text in a box that grows to show all of it: `Enter` saves, `Shift+Enter` starts a new line, and `Esc` cancels. While a task of several lines is dragged, its label shows the first.

**All tasks**, under the projects list, opens every project's tasks in one dialog, grouped by project; the button shows how many are open.

- **Adding:** Type a task and press `Enter`. It goes to the project in the dropdown beside the field: the selected project, until you pick another there or click **+** beside a project's name.
- **Per task:** Check it off, copy its text, edit it (as in the **Tasks** tab), or delete it.
- **Show done** lists finished tasks too. Projects without tasks to show aren't listed.
- Linking a task to a session is done in the **Tasks** tab.

With the [MCP server](mcp.md) on, an agent can read a project's list, add a task to it, for example when you tell it to note something for later, check a task off once its work is done, and remove one you ask it to. You are [notified](notifications.md#tasks-changed-by-agents) as of other things agents do, and the notification leads to the project's tasks.

## Notes

The right panel's **Notes** tab (`Ctrl+Shift+J`) is a persistent scratchpad for each project: it shows the selected project's notes.

- Click **+** to add a note (or simply type/paste into the empty view to create the first one).
- Notes appear as stacked cards that grow with their text. Click a card’s text to edit it, or double-click its title to rename it.
- Click **✕** on a card to close it, or use **Close all** to close this project's notes after confirming.
- Notes persist across restarts until closed, and support undo/redo (`Ctrl+Z`, `Ctrl+Y` / `Ctrl+Shift+Z`).
- Deleting a project deletes its notes; archiving it keeps them.
- `Ctrl+Shift+M` shows the same notes in a large popup over everything else; press it again, `Esc` or click outside to close it.

## Running commands

The right panel's **Run** tab (`Ctrl+Shift+R`) lists the commands of the session on screen, and runs each in a session of its own. That session shows a ▶ icon and how the run stands: **Running**, **Done**, **Exited N**, or **Stopped**. You see the command's output as it comes, and you can type into it.

- **Commands:** Click **+** to add a command to the project: a name, a command line in the project's shell's language, and optionally a folder below the session's folder. Use the **⋯** menu to edit or delete it.
- **launch.json:** The configurations in the session folder's `.vscode/launch.json` are listed too, read again when you switch back to Terminal Rooster or click ↻. They run as VS Code's *Run Without Debugging* would, for these types:
  - Dart and Flutter (`dart`): `flutter run`, or `dart run`, with `program`, `args`, `toolArgs`, `cwd`, `env`, `flutterMode`, `deviceId`, and `vmAdditionalArgs`.
  - Node.js (`node`, `pwa-node`, `node-terminal`)
  - Python (`debugpy`, `python`): it uses the folder's `.venv` or `venv` unless `python` names an interpreter.
  - Go (`go`)
  - Programs built beforehand (`cppvsdbg`, `cppdbg`, `lldb`, `codelldb`, and `coreclr`)

  A configuration that can't run says why, for example one that attaches, needs a `preLaunchTask`, or uses `${file}`. `${input:…}` choices from `inputs` (`pickString` and `promptString`) show at the top of the tab, as does the **Device** a Flutter app runs on, listed by `flutter devices`. Choices are kept per project.
- **Run** again in the same folder, and the command runs in its session again; whatever ran there before stops.
- **Stop** (in the tab, or in the terminal's bar) asks the command to end: Flutter gets `q`, which also stops the app on the device, and other commands get `Ctrl+C`. A command still running a few seconds later is ended, with everything it started. Click **Stop** again to end it at once. Once it has ended, click **Run again** or press `Enter` in its terminal.
- **Hot reload:** While a Flutter app runs in debug mode, saving a `.dart` file of the project, from any editor, hot reloads it. The session and the tab say **Reloading…** while it reloads, and **Reload failed** when the code doesn't compile. Reloads you ask for in the terminal (`r`, `R`) show too.
- A command that fails sends a [notification](notifications.md) with its name; one you stopped doesn't.
- After a restart, a command's session shows what it printed, and nothing runs until you run it again.
- Commands run only in projects on this computer, for now.

## Dictation

Speak instead of typing, into any terminal, whatever runs in it: a shell, Claude Code, Codex, Grok, Antigravity, Mistral Vibe, or an editor.

- **Start:** Click the microphone in a terminal's title bar, or press `Ctrl+Shift+D` for the focused terminal. A bar at the bottom of the terminal shows it is listening, with a meter that lights up once it hears speech.
- **Stop:** Listening ends after a pause (2 s by default), when you click **Send**, or when you press `Ctrl+Shift+D` again. **✕** cancels.
- **The text:** Whisper (whisper.cpp) turns the speech into text on your computer; the sound is never sent anywhere. The text goes to the terminal as a paste, followed by Enter, so the prompt or command is submitted.
- **Speech model:** The first time, Terminal Rooster asks before downloading Whisper's model (base.en, 148 MB) into `%LOCALAPPDATA%\TerminalRooster\data\whisper` (or your platform's local data dir). The download is pinned and checked against its SHA-256.
- **Settings → Dictation:** Pick the microphone, a model (**Fast** tiny.en, 78 MB; **Balanced** base.en, 148 MB; **Accurate** small.en, 191 MB), how long a pause ends listening (1–5 s, or **Never**), and whether Enter follows the text (off: the text waits in the terminal, followed by a space).
- **Microphone:** **System default** follows the system's choice; any other connected microphone can be picked instead. A picked microphone that is unplugged stays picked (dictation says it isn't connected) until you plug it back in or pick another.
- Dictation hears English. On Windows, desktop apps need microphone access (**Settings → Privacy & security → Microphone**).

## Git

Each session displays its current branch in the header.

In the sessions list, two marks follow a session's branch while its work still waits for something, each with a count (hover for the words):

- **Uncommitted changes** (a square with a dot, amber): files changed or new in the session's working tree. Changes you [ignored](#commits-and-changes) are not counted.
- **Unmerged commits** (a commit on its line, in the accent color): commits of what is checked out that are in no [main branch](#branches). A main branch itself shows none. A commit that was rebased or cherry-picked into a main branch is in it, though Git gave it another ID there: its change is what is compared. A merge commit counts only when it changed something itself, such as a conflict resolved by hand. Commits squashed into one still count.

The marks follow the files and the repository on their own: within ~2 seconds for the session on screen, a few seconds more for the others.

### Worktrees

Open **Worktrees** from the session bar, the branch icon in the sessions header, or the one a session in the list shows on hover, to manage repository worktrees:

- **Create:** **New worktree** runs `git worktree add` beside the repo on the same drive (`app` → `app-feature-x`) and opens it in a new session named after the branch—or moves the current session if **Move … into it** is checked. When moving a session, idle shells restart in the new worktree with scrollback intact while running programs/agents are left untouched.
- **Switch / New session:** Move the current session to an existing worktree or open a new session there.
- **Watch sub-agents:** With the [MCP server](mcp.md) on, Claude Code, Antigravity and Mistral Vibe can open a session in a worktree whose terminal shows live what their sub-agents do there ([more](mcp.md#watching-sub-agents)).
- **Remove:** Confirms first, closes sessions inside that worktree, and waits for processes to exit (required on Windows before folder deletion):
  - **Branch cleanup:** Local branches fully merged into [main branches](#branches) are deleted by default (uncheck **Delete the branch … too** to keep). Unmerged branches (or when no main branch is set) are deleted only if explicitly checked. Branches marked **Main** or **Keep** are never deleted, and remote branches are left untouched (delete those in **Branches**).
  - **Safety checks:** Uncommitted changes require checking **Delete them too**; external processes holding the folder are listed and require checking **End them**. If a lock leaves files behind, Git still drops the worktree and **Delete the rest** cleans up remaining files.
  - **Background execution:** Removals run in the background (**Removing…**) so you can keep working or queue more. Failures report the reason and offer retry; quitting mid-removal asks first.
  - **From an agent:** With the [MCP server](mcp.md) on, an agent can remove a worktree the same way, for example after merging its branch.

### Branches

Open **Branches** from the session bar to inspect local and remote branches (as of the last fetch) with their latest commit, worktree checkout location, and uncommitted change count.

- **Main & Keep markers:** Mark branches as **Main** (e.g., `master`, `testing`) to measure merge status against them (**in master**, or **3 commits not in master or testing**). A commit is in a main branch when it is part of its history, or when the main branch made the same change in a commit of its own (after a rebase or cherry-pick). Each main branch tracks its own upstream rather than every remote, avoiding confusion with forks; before you mark one, the remote's default branch is used. Mark any branch **Keep** to protect it from deletion (main branches are always kept). Markers match by branch name (e.g., `master` covers `origin/master`) and are stored inside `.git` so all worktrees share them.
- **Bulk deletion:** Select local or remote branches manually, or use **Select merged**, **Select all**, and **Select none** (main, kept, and checked-out branches cannot be selected). Click **Delete** to confirm; unmerged branches require checking **Delete anyway**.
- **Remote safety:** Remote deletions skip branches that received new pushes since your last fetch; branches already missing from the remote (or belonging to a deleted remote) are cleaned up locally only. Deletions run in the background (**Deleting…**) and prompt if you quit before they finish.

### Log

Repositories display a **Git** tab in the right panel (between **Tasks** and **Files**).

- **Commit list:** Shows the latest 200 commits for the current branch—or all branches with **All branches**—with subject, hash, author, age, and branch/tag refs. Refreshes automatically within ~2 seconds by watching ref files under `.git` and invoking `git` only when refs move.
- **Checking out:** Right-click a commit and choose **Check out this commit** (detaching HEAD), or **Check out ‹branch›** for a local branch pointing at it. Uncommitted changes come along unless Git would have to overwrite them. Under the branch name, the tab shows where HEAD is: **At the head of main**, or, when detached, how far it is from the head of the branch it was checked out from (e.g., `2 commits behind the head of main`) with a **Back to main** button. The checked-out commit is marked **HEAD**, and the 50 newest commits of that branch after it are listed above it, dimmed, followed by how many more there are. A checkout that would leave commits made on the detached HEAD behind (on no branch, so only Git's reflog keeps them) asks first. Branches checked out in another worktree can't be checked out here, and nothing can be checked out during a rebase.
- **Reverting:** Right-click a commit and choose **Revert…**, then confirm, to make a new commit that undoes it (`git revert`; a merge is undone against its first parent). If that conflicts with later changes, or the commit fails (for example, it can't be signed), nothing is changed. Reverting waits until nothing is staged and no merge, revert, cherry-pick, or rebase is under way.
- **Stashing:** Right-click **Uncommitted changes** and choose **Stash changes** (or press **Stash changes** on the changes page) to set every change aside, untracked files included. Stashes are listed under **Uncommitted changes**: click one to see what it changed, or right-click it to **Pop**, **Apply** (keeping it), or **Delete…** it. What was staged comes back staged when it still can (a note says when it came back unstaged); a stash that conflicts with the changes here leaves the conflicts to resolve and is kept.
- **Syncing:** Unpushed commits are labeled **not pushed**, alongside ahead/behind status (e.g., `2 commits to push · 1 to pull (origin/main)`). **Pull** (with **Rebase** enabled by default) and **Push** (setting upstream to `origin` if unset) run with a 5-minute timeout.
- **Credential prompts:** When `git` or `ssh` requests a passphrase, password, username, or host-key confirmation (during pull, push, fetch, or commit signing), Terminal Rooster opens a small prompt overlay. Passwords stay hidden, retries indicate rejected credentials, and canceling aborts the command. Keys in `ssh-agent` and stored credential-helper passwords work seamlessly without prompting. The same prompt appears when SSH needs a login to connect to [another computer](remote.md#logging-in), and when git on that computer asks; a prompt whose command has ended meanwhile closes by itself.

### Commits and changes

- **Inspecting commits:** Click any commit in the log to open its metadata and file diffs in the main view. Select text in the commit message to copy it (`Ctrl+C`). Click a file header to fold/unfold, or use **Collapse all** / **Expand all**. Hunks receive full-file syntax highlighting (accurately coloring multiline comments and docstrings).
- **Copying from a commit's changes:** Drag over the code of a commit's diffs to select it, across hunks and files too. Double-click selects a word, triple-click a line, and `Shift`-click extends the selection. Copy with `Ctrl+C` (or right-click → **Copy**); `Ctrl+A` selects every shown line. Only the code is copied: no line numbers or `+`/`-` signs, and lines of folded files are left out. Right-click any diff line (here or among the uncommitted changes) and choose **Copy line** to copy just that line. With several lines chosen in a hunk of the uncommitted changes, right-click one of them and choose **Copy ‹n› lines** to copy them all; a range you dragged over (or chose with `Shift`) is copied whole, unchanged lines too.
- **Staging & committing:** Click **Uncommitted changes** at the top of the log to view merge conflicts, staged changes (folded by default as a commit checklist), unstaged changes, and untracked files.
  - Stage or unstage whole files, hunks, or individual lines (click/drag, `Shift`-click for a range, `Ctrl`-click to toggle).
  - Use **Revert hunk** / **Revert N lines** to discard unstaged edits (with an inline **Undo**).
  - Enter a commit message and click **Commit** (`Ctrl+Enter`), or check **Amend last commit** to revise the previous commit.
- **Jump to line:** Right-click a diff line (not of a deleted file) and choose **Open at this line** to open the file at its current line position in the built-in editor, Neovim, or Vim (adjusted for edits since the commit; custom editor commands open the file without line jumping).
- **Jump to line in another editor:** To have **Open at this line** open the file in an app of its own instead, pick one in **Settings → Editor → Open lines of diffs with**: VS Code, Sublime Text, Notepad++, or Notepad (the last two on Windows), whichever are installed. **Same as files**, the default, follows **Edit files with**. Notepad opens the file at its top, as it can't go to a line.
- **Ignoring local changes:** Click **Ignore** on an unstaged change (such as a local dev config tweak) to move it to **Ignored changes** at the bottom, excluded from **Stage all**. Only that exact diff is ignored—if the file or baseline changes, it reappears under unstaged changes marked **Was ignored** (with **Ignore again** or **×** to dismiss). **Stop ignoring** restores it immediately. Stored per worktree in `.git`; Git itself still sees the change. Ignored changes are counted apart under **Uncommitted changes** (`2 changes · 1 ignored`).
