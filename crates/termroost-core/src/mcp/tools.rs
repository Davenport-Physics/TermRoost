//! The tools agents can call, as MCP lists them, and their arguments read
//! into a [`Tool`].

use std::path::{Component, PathBuf, Prefix};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::model::{ProjectId, TabId, TaskId};

/// The most characters a task added with [`Tool::AddTask`] has: its list
/// shows every task whole.
const MAX_TASK_CHARS: usize = 2000;
/// The most characters said of a piece of code with [`Tool::LinkCode`]: they
/// show on an arrow of the map.
const MAX_LABEL_CHARS: usize = 200;
/// The most places shown at once with [`Tool::ShowOnCodeMap`]: more are no
/// way to follow.
const MAX_STOPS: usize = 30;
const MAX_TITLE_CHARS: usize = 120;
/// The most characters said of one of them.
const MAX_NOTE_CHARS: usize = 600;
/// The most characters a session opened with [`Tool::OpenWorktreeSession`]
/// is called: the sessions list is narrow.
const MAX_SESSION_TITLE_CHARS: usize = 80;

/// A place that [`Tool::ShowOnCodeMap`] shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    /// A folder, a file, or a function in one (`path#name`).
    pub place: String,
    /// What there is to see there.
    pub note: Option<String>,
}

/// A tool call, its arguments checked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum Tool {
    /// Every session, with its project and folder.
    ListSessions,
    /// Close a session; its terminals stop.
    CloseSession { session: TabId },
    /// Open a session of a project in a linked git worktree, for the user
    /// to follow the work done there: its terminal shows what the agent's
    /// sub-agents do in it (see [`crate::follow`]).
    OpenWorktreeSession {
        /// The folder the session works in, in the worktree.
        path: PathBuf,
        /// What the session is called; `None`: after the worktree's branch.
        title: Option<String>,
        /// The project it is a session of; `None`: the project of the
        /// session the agent runs in.
        project: Option<ProjectId>,
    },
    /// Remove a linked git worktree, closing the sessions working in it.
    RemoveWorktree {
        /// The worktree's top folder.
        path: PathBuf,
        /// Delete uncommitted changes too.
        discard_changes: bool,
        /// What becomes of the branch it has checked out.
        branch: BranchChoice,
    },
    /// Show a file in the editor files open in, for the user to look at.
    OpenFile {
        path: PathBuf,
        /// The line to show it at (from 1).
        line: Option<u32>,
    },
    /// Every project in the list, with its folder.
    ListProjects,
    /// The tasks of a project's list, open and done, in its order.
    ListTasks {
        /// `None`: the project of the session the agent runs in.
        project: Option<ProjectId>,
    },
    /// Add a task to a project's task list.
    AddTask {
        /// The task's text, which may have several lines.
        title: String,
        /// The project whose list it goes to; `None`: the project of the
        /// session the agent runs in.
        project: Option<ProjectId>,
    },
    /// Check a task off, as the user does with its box, or put it back to do.
    CheckTask { task: TaskId, done: bool },
    /// Take a task off its list, as the user does with its trash button.
    RemoveTask { task: TaskId },
    /// What uses a part of a project, and what it uses, as the map of the
    /// project's code has it.
    ReadCodeMap {
        /// A folder, a file, or a function in one (`path#name`).
        place: String,
    },
    /// The parts of a project's map with these words in their names.
    SearchCodeMap {
        /// A file or folder of the project.
        path: PathBuf,
        query: String,
    },
    /// Show the user places on the map, one after the other.
    ShowOnCodeMap { title: String, stops: Vec<Stop> },
    /// Say what the code doesn't: what a function has to do with another, or
    /// with something that isn't code of the project.
    LinkCode {
        /// `absolute path#function`, or a whole file.
        from: String,
        /// The same, or the name of what isn't code of the project; `None`
        /// notes something on `from` itself.
        to: Option<String>,
        label: String,
    },
    /// Take that back.
    UnlinkCode {
        /// A file or folder of the project.
        path: PathBuf,
        /// As [`Tool::ListCodeLinks`] gives them.
        from: String,
        to: Option<String>,
        /// Only the one that says this.
        label: Option<String>,
    },
    /// All that was said of a project's code this way.
    ListCodeLinks {
        /// A file or folder of the project.
        path: PathBuf,
    },
    /// Not an agent's: the MCP server asks which [`super::Guidance`] the
    /// user chose, as an agent connects. It isn't listed, and no tool's
    /// name reads as it.
    Guidance,
}

impl Tool {
    /// The call as a log shows it: without a task's text, which is the
    /// user's.
    pub(crate) fn logged(&self) -> impl std::fmt::Debug + '_ {
        Logged(self)
    }
}

struct Logged<'a>(&'a Tool);

impl std::fmt::Debug for Logged<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Tool::AddTask { title, project } => {
                f.debug_struct("AddTask").field("chars", &title.chars().count()).field("project", project).finish()
            }
            // A session may be called after the work it is for.
            Tool::OpenWorktreeSession { path, title, project } => f
                .debug_struct("OpenWorktreeSession")
                .field("path", path)
                .field("chars", &title.as_ref().map(|t| t.chars().count()))
                .field("project", project)
                .finish(),
            Tool::SearchCodeMap { path, query } => {
                f.debug_struct("SearchCodeMap").field("path", path).field("chars", &query.chars().count()).finish()
            }
            Tool::ShowOnCodeMap { stops, .. } => f.debug_struct("ShowOnCodeMap").field("stops", &stops.len()).finish(),
            // Where it is in the code, not what is said of it.
            Tool::LinkCode { from, to, label } => f
                .debug_struct("LinkCode")
                .field("from", from)
                .field("to", to)
                .field("chars", &label.chars().count())
                .finish(),
            tool => std::fmt::Debug::fmt(tool, f),
        }
    }
}

/// What [`Tool::RemoveWorktree`] does with the worktree's branch. A branch
/// marked main or Keep is kept whatever the choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchChoice {
    /// Delete it when all its commits are in a main branch.
    #[default]
    DeleteIfMerged,
    /// Delete it, merged or not.
    Delete,
    Keep,
}

impl BranchChoice {
    const ALL: [BranchChoice; 3] = [BranchChoice::DeleteIfMerged, BranchChoice::Delete, BranchChoice::Keep];

    fn as_str(self) -> &'static str {
        match self {
            BranchChoice::DeleteIfMerged => "delete_if_merged",
            BranchChoice::Delete => "delete",
            BranchChoice::Keep => "keep",
        }
    }
}

const LIST_SESSIONS: &str = "list_sessions";
const CLOSE_SESSION: &str = "close_session";
pub(super) const OPEN_WORKTREE_SESSION: &str = "open_worktree_session";
pub(super) const REMOVE_WORKTREE: &str = "remove_worktree";
pub(super) const OPEN_FILE: &str = "open_file";
const LIST_PROJECTS: &str = "list_projects";
const LIST_TASKS: &str = "list_tasks";
pub(super) const ADD_TASK: &str = "add_task";
pub(super) const CHECK_TASK: &str = "check_task";
const REMOVE_TASK: &str = "remove_task";
pub(super) const READ_CODE_MAP: &str = "read_code_map";
const SEARCH_CODE_MAP: &str = "search_code_map";
pub(super) const SHOW_ON_CODE_MAP: &str = "show_on_code_map";
pub(super) const LINK_CODE: &str = "link_code";
const UNLINK_CODE: &str = "unlink_code";
const LIST_CODE_LINKS: &str = "list_code_links";

/// The tools, as `tools/list` returns them.
pub(crate) fn list() -> Value {
    let branches: Vec<&str> = BranchChoice::ALL.iter().map(|b| b.as_str()).collect();
    json!([
        {
            "name": LIST_SESSIONS,
            "title": "List sessions",
            "description": "Lists Terminal Rooster's sessions: each is a set of terminals working in one folder, \
                in a project. Gives each session's id, title, project and folder, and the coding agents running \
                in it. The session you run in, when Terminal Rooster can tell, has \"yours\": true.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": CLOSE_SESSION,
            "title": "Close session",
            "description": "Closes a Terminal Rooster session. Its terminals stop, with every program and agent \
                running in them. Closing your own session ends you, so finish what you have to say first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "integer", "description": "The session's id, from list_sessions." },
                },
                "required": ["session"],
                "additionalProperties": false,
            },
            "annotations": { "destructiveHint": true, "idempotentHint": true, "openWorldHint": false },
        },
        {
            "name": OPEN_WORKTREE_SESSION,
            "title": "Open worktree session",
            "description": "Opens a Terminal Rooster session in a linked git worktree, for the user to follow the \
                work done there. Its terminal shows what Claude Code, Antigravity and Mistral Vibe sub-agents do in \
                the worktree as they do it: what they say, the commands they run and the files \
                they change. The sessions list shows its branch, its uncommitted changes and its commits that no main branch has, \
                and its files and Git tab are a click away. Call it when you start a sub-agent that works in a worktree of its \
                own, or when you are such a sub-agent, once the worktree is there; once per worktree. The session \
                goes right after the one you run in, without taking the user away from what they look at, and a \
                pop-up tells them. When the work there is merged or dropped, remove the worktree with \
                remove_worktree, which closes its sessions too. If a compatible read-only view is in that folder \
                already, nothing new is opened and the answer names that one; a saved one starts again. A waiting \
                ordinary session can become the read-only view; a started terminal or saved scrollback is left unchanged. If \
                Mistral Vibe has not named its session yet, the answer asks you to try again rather than \
                opening a shell that would miss its sub-agents.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "The worktree's folder, as an absolute path.",
                    },
                    "title": {
                        "type": "string",
                        "maxLength": MAX_SESSION_TITLE_CHARS,
                        "description": "What the session is called in the list, in a few words, such as what \
                            the sub-agent works on. Without it, the worktree's branch.",
                    },
                    "project": {
                        "type": "integer",
                        "description": "The project's id, from list_projects. Without it, the project of the \
                            session you run in.",
                    },
                },
                "required": ["path"],
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        },
        {
            "name": REMOVE_WORKTREE,
            "title": "Remove worktree",
            "description": "Removes a linked git worktree as Terminal Rooster's Worktrees dialog does: closes \
                every session working in it, has git delete its folder, then deletes the branch it had \
                checked out once that branch is merged into a main branch. Answers when git is done. If your \
                own session works in the worktree, it closes too and ends you before the answer comes, so say \
                what you did first. Refuses when the worktree has uncommitted changes (unless discard_changes), \
                or while programs outside Terminal Rooster's terminals work in it. When its folder was deleted \
                already, it closes the sessions that worked there.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "The worktree's top folder, as an absolute path.",
                    },
                    "discard_changes": {
                        "type": "boolean",
                        "default": false,
                        "description": "Delete uncommitted changes too.",
                    },
                    "branch": {
                        "type": "string",
                        "enum": branches,
                        "default": BranchChoice::default().as_str(),
                        "description": "What becomes of the branch the worktree has checked out. Branches \
                            marked main or Keep in Terminal Rooster are always kept.",
                    },
                },
                "required": ["path"],
                "additionalProperties": false,
            },
            "annotations": { "destructiveHint": true, "openWorldHint": false },
        },
        {
            "name": OPEN_FILE,
            "title": "Open file",
            "description": "Shows a file to the user in Terminal Rooster's editor: the built-in one, or Neovim \
                or Vim, as the user has set. Call it when the user asks to see a file, or where something is, \
                such as a change not committed yet; give the line to show it at. The file opens in the session \
                you run in (the one on screen, when Terminal Rooster can't tell), where it takes the place of \
                the terminals until the user goes back to them. It changes nothing in the file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The file, as an absolute path." },
                    "line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "The line to show it at, counted from 1. Pictures have none.",
                    },
                },
                "required": ["path"],
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        },
        {
            "name": LIST_PROJECTS,
            "title": "List projects",
            "description": "Lists Terminal Rooster's projects: each is a folder with sessions working in it, and \
                has a task list of its own. Gives each project's id, name and folder. The project of the session \
                you run in, when Terminal Rooster can tell, has \"yours\": true.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": LIST_TASKS,
            "title": "List tasks",
            "description": "Lists the tasks of a project's task list in Terminal Rooster, in the list's order: \
                each one's id, its text, whether it is done, and the session it is linked to, if it is. Call it to \
                see what the user has noted to do, or for the id check_task and remove_task take. It lists the \
                project of the session you run in, or the project given. A task linked to the session you run \
                in has \"yours\": true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": {
                        "type": "integer",
                        "description": "The project's id, from list_projects. Without it, the project of the \
                            session you run in.",
                    },
                },
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": ADD_TASK,
            "title": "Add task",
            "description": "Adds a task to a project's task list in Terminal Rooster, where the user keeps what \
                is still to do and checks it off. Call it when the user asks for a task or a to-do to be added, \
                or for something to be noted for later. It goes to the project of the session you run in, or to \
                the project given.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "maxLength": MAX_TASK_CHARS,
                        "description": "The task's text: one short line as a rule. More lines may follow it.",
                    },
                    "project": {
                        "type": "integer",
                        "description": "The project's id, from list_projects. Without it, the project of the \
                            session you run in.",
                    },
                },
                "required": ["title"],
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false,
            },
        },
        {
            "name": CHECK_TASK,
            "title": "Check task",
            "description": "Checks a task off on its project's task list in Terminal Rooster, as the user does \
                with its box; with done set to false, it puts the task back to do. Call it when you have \
                finished the work a task on the list is for, or when the user asks. A task checked off stays on \
                the list, among the done ones. The user is told, as of a task added.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": { "type": "integer", "description": "The task's id, from list_tasks." },
                    "done": {
                        "type": "boolean",
                        "default": true,
                        "description": "false puts the task back to do.",
                    },
                },
                "required": ["task"],
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        },
        {
            "name": REMOVE_TASK,
            "title": "Remove task",
            "description": "Takes a task off its project's task list in Terminal Rooster, as the user does with \
                its trash button. It can't be brought back: call it when the user asks for a task to be \
                removed, or for one you added by mistake. A task whose work is done is checked off with \
                check_task instead. The user is told. It refuses while the user is editing the task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": { "type": "integer", "description": "The task's id, from list_tasks." },
                },
                "required": ["task"],
                "additionalProperties": false,
            },
            "annotations": { "destructiveHint": true, "idempotentHint": true, "openWorldHint": false },
        },
        {
            "name": READ_CODE_MAP,
            "title": "Read code map",
            "description": "Says what uses a part of a project and what it uses, from Terminal Rooster's map of \
                the project's code, which language servers resolved: useful before changing something others \
                rely on. It also gives the links and notes added with link_code. The map must be open: the \
                user opens it with the map button of the Files tab, and show_on_code_map does too. It answers \
                once the map has caught up with the files, which can take a while when it was just opened.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "place": {
                        "type": "string",
                        "description": "A folder, a file, or a function or type in one, as an absolute path: \
                            /src/app/cart.rs#Cart::total. Members are written as in the language: Cart::total \
                            in Rust, Cart.total elsewhere.",
                    },
                },
                "required": ["place"],
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": SEARCH_CODE_MAP,
            "title": "Search code map",
            "description": "Finds functions, types, files and folders by name on Terminal Rooster's map of a \
                project's code, and what was said of them with link_code. Gives each one's place, as \
                read_code_map and show_on_code_map take it, its line, and how many others use it and it uses. \
                The map must be open, as for read_code_map.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Any file or folder of the project, as an absolute path.",
                    },
                    "query": {
                        "type": "string",
                        "description": "Words to look for, in any order. Each must be in a part's name or in \
                            the path to it: cart total finds Cart::total, and total in cart.rs.",
                    },
                },
                "required": ["path", "query"],
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": SHOW_ON_CODE_MAP,
            "title": "Show on code map",
            "description": "Shows the user where something happens in the code, on Terminal Rooster's map of the \
                whole project: the places are numbered and joined in the order given, with your note on each, \
                and the user goes from one to the next. Call it when the user asks to see where something is, \
                how something works, or what a change touches: give the places as what happens goes through \
                them, such as from a click to what is saved. It opens the map, in the session you run in, \
                where it takes the place of the terminals until the user goes back to them. The user may not \
                know the code: in notes, say what happens there rather than how it is written. It answers \
                with which places the code doesn't join directly. Showing others replaces them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "maxLength": MAX_TITLE_CHARS,
                        "description": "What the places show together, in a few words: How a session is closed.",
                    },
                    "places": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_STOPS,
                        "description": "In the order to look at them. About 3 to 8 are easy to follow.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "place": {
                                    "type": "string",
                                    "description": "A function or type, a file, or a folder, as an absolute \
                                        path: /src/app/cart.rs#Cart::total. Members are written as in the \
                                        language: Cart::total in Rust, Cart.total elsewhere.",
                                },
                                "note": {
                                    "type": "string",
                                    "maxLength": MAX_NOTE_CHARS,
                                    "description": "What happens there, in a sentence or two.",
                                },
                            },
                            "required": ["place"],
                            "additionalProperties": false,
                        },
                    },
                },
                "required": ["title", "places"],
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        },
        {
            "name": LINK_CODE,
            "title": "Link code",
            "description": "Adds a link to Terminal Rooster's map of a project's code for a connection that can't \
                be seen in the code itself: an HTTP request and the handler that answers it, a message and who \
                receives it, a process that is started, a service or database that is used. Ordinary calls are \
                on the map already: don't add those. Add one when you write such a connection, or when the user \
                asks for them. Without to, it is a note on from itself. The links are kept in \
                .terminalrooster/code-map.json in the repository, to be committed with the code. Adding the \
                same link again confirms that it still holds after the code changed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": {
                        "type": "string",
                        "description": "The function the connection starts from, as its file's absolute path, # \
                            and its name: /src/app/client.ts#fetchOrders. Members are written as in the \
                            language: Cart::total in Rust, Cart.total elsewhere. A path alone is the whole file.",
                    },
                    "to": {
                        "type": "string",
                        "description": "Where it leads: a function in the same repository, written as from is, or \
                            the short name of something that isn't code there, such as Stripe or Postgres: \
                            orders. Use the same name each time.",
                    },
                    "label": {
                        "type": "string",
                        "maxLength": MAX_LABEL_CHARS,
                        "description": "What the connection is, in a few words, such as GET /orders.",
                    },
                },
                "required": ["from", "label"],
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        },
        {
            "name": UNLINK_CODE,
            "title": "Unlink code",
            "description": "Removes a link or note that was added with link_code, when it no longer holds.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Any file or folder of the repository, as an absolute path.",
                    },
                    "from": { "type": "string", "description": "The link's from, as list_code_links gives it." },
                    "to": {
                        "type": "string",
                        "description": "Its to, as list_code_links gives it. Leave it out for a note.",
                    },
                    "label": {
                        "type": "string",
                        "description": "Its label, when only one of several between the two is to go.",
                    },
                },
                "required": ["path", "from"],
                "additionalProperties": false,
            },
            "annotations": { "destructiveHint": true, "idempotentHint": true, "openWorldHint": false },
        },
        {
            "name": LIST_CODE_LINKS,
            "title": "List code links",
            "description": "Lists the links and notes added with link_code to a project's code map. Each has a \
                state: ok, or that the code it names changed since or is gone. Look at those again: add them \
                again if they hold, else remove them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Any file or folder of the repository, as an absolute path.",
                    },
                },
                "required": ["path"],
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
    ])
}

/// `path` without the `\\?\` some programs write before a Windows path,
/// as the rest of the system writes it: the same folder is then the same
/// path wherever it is compared.
fn plain(path: PathBuf) -> PathBuf {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else { return path };
    let start = match prefix.kind() {
        Prefix::VerbatimDisk(drive) => format!("{}:", drive as char),
        Prefix::VerbatimUNC(server, share) => {
            format!(r"\\{}\{}", server.to_string_lossy(), share.to_string_lossy())
        }
        _ => return path,
    };
    let mut plain = PathBuf::from(start);
    plain.extend(parts.map(|c| c.as_os_str().to_owned()));
    plain
}

/// Why a call can't be made.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParseError {
    /// No tool has that name.
    Unknown,
    /// The arguments are wrong; says how.
    Arguments(String),
}

/// Reads a call of the tool `name`.
pub(crate) fn parse(name: &str, args: &Map<String, Value>) -> Result<Tool, ParseError> {
    let known: &[&str] = match name {
        LIST_SESSIONS => &[],
        CLOSE_SESSION => &["session"],
        OPEN_WORKTREE_SESSION => &["path", "title", "project"],
        REMOVE_WORKTREE => &["path", "discard_changes", "branch"],
        OPEN_FILE => &["path", "line"],
        LIST_PROJECTS => &[],
        LIST_TASKS => &["project"],
        ADD_TASK => &["title", "project"],
        CHECK_TASK => &["task", "done"],
        REMOVE_TASK => &["task"],
        READ_CODE_MAP => &["place"],
        SEARCH_CODE_MAP => &["path", "query"],
        SHOW_ON_CODE_MAP => &["title", "places"],
        LINK_CODE => &["from", "to", "label"],
        UNLINK_CODE => &["path", "from", "to", "label"],
        LIST_CODE_LINKS => &["path"],
        _ => return Err(ParseError::Unknown),
    };
    if let Some(other) = args.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(ParseError::Arguments(format!("{name} takes no argument {other}.")));
    }
    let wrong = |arg: &str, what: &str| ParseError::Arguments(format!("{arg} must be {what}."));
    // The absolute path given as `path`, which names `what`.
    let path = |what: &str| match args.get("path") {
        Some(Value::String(p)) if !p.trim().is_empty() => {
            let path = PathBuf::from(p.trim());
            if path.is_absolute() { Ok(plain(path)) } else { Err(wrong("path", "an absolute path")) }
        }
        Some(_) => Err(wrong("path", what)),
        None => Err(wrong("path", "given")),
    };
    // The text given as `arg`, if it is.
    let optional = |arg: &str| match args.get(arg) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(Some(text.trim().to_owned())),
        Some(_) => Err(wrong(arg, "a text")),
    };
    let required = |arg: &str| optional(arg)?.ok_or_else(|| wrong(arg, "given"));
    // A place in the code: an absolute path, perhaps with a name after `#`.
    let absolute = |arg: &str, place: String| {
        let path = place.split('#').next().unwrap_or_default();
        if PathBuf::from(path).is_absolute() {
            Ok(place)
        } else {
            Err(wrong(arg, "an absolute path, with # and the function's name"))
        }
    };
    let place = |arg: &str| absolute(arg, required(arg)?);
    let project = || match args.get("project") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let id = v.as_i64().ok_or_else(|| wrong("project", "a project id from list_projects"))?;
            Ok(Some(ProjectId(id)))
        }
    };
    let task = || match args.get("task") {
        None | Some(Value::Null) => Err(wrong("task", "given")),
        Some(v) => Ok(TaskId(v.as_i64().ok_or_else(|| wrong("task", "a task id from list_tasks"))?)),
    };
    match name {
        LIST_SESSIONS => Ok(Tool::ListSessions),
        CLOSE_SESSION => {
            let session = args.get("session").ok_or_else(|| wrong("session", "given"))?;
            let id = session.as_i64().ok_or_else(|| wrong("session", "a session id from list_sessions"))?;
            Ok(Tool::CloseSession { session: TabId(id) })
        }
        OPEN_FILE => {
            // As the system writes it: `\` all through on Windows.
            let path: PathBuf = path("a file")?.components().collect();
            let line = match args.get("line") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let line = v.as_u64().filter(|n| *n >= 1).and_then(|n| u32::try_from(n).ok());
                    Some(line.ok_or_else(|| wrong("line", "a line number, counted from 1"))?)
                }
            };
            Ok(Tool::OpenFile { path, line })
        }
        LIST_PROJECTS => Ok(Tool::ListProjects),
        ADD_TASK => {
            let title = match args.get("title") {
                Some(Value::String(title)) if !title.trim().is_empty() => title.trim().to_owned(),
                Some(_) => return Err(wrong("title", "the task's text")),
                None => return Err(wrong("title", "given")),
            };
            if title.chars().count() > MAX_TASK_CHARS {
                return Err(wrong("title", &format!("at most {MAX_TASK_CHARS} characters")));
            }
            Ok(Tool::AddTask { title, project: project()? })
        }
        LIST_TASKS => Ok(Tool::ListTasks { project: project()? }),
        CHECK_TASK => {
            let done = match args.get("done") {
                None | Some(Value::Null) => true,
                Some(v) => v.as_bool().ok_or_else(|| wrong("done", "true or false"))?,
            };
            Ok(Tool::CheckTask { task: task()?, done })
        }
        REMOVE_TASK => Ok(Tool::RemoveTask { task: task()? }),
        OPEN_WORKTREE_SESSION => {
            // As the system writes it: `\` all through on Windows.
            let path: PathBuf = path("a folder")?.components().collect();
            // On one line, as the list shows it.
            let title = optional("title")?.map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "));
            if title.as_ref().is_some_and(|t| t.chars().count() > MAX_SESSION_TITLE_CHARS) {
                return Err(wrong("title", &format!("at most {MAX_SESSION_TITLE_CHARS} characters")));
            }
            Ok(Tool::OpenWorktreeSession { path, title, project: project()? })
        }
        READ_CODE_MAP => Ok(Tool::ReadCodeMap { place: place("place")? }),
        SEARCH_CODE_MAP => Ok(Tool::SearchCodeMap { path: path("a file or folder")?, query: required("query")? }),
        SHOW_ON_CODE_MAP => {
            let title = required("title")?;
            if title.chars().count() > MAX_TITLE_CHARS {
                return Err(wrong("title", &format!("at most {MAX_TITLE_CHARS} characters")));
            }
            let places = args.get("places").and_then(Value::as_array).filter(|places| !places.is_empty());
            let places = places.ok_or_else(|| wrong("places", "a list with at least one place"))?;
            if places.len() > MAX_STOPS {
                return Err(wrong("places", &format!("at most {MAX_STOPS}")));
            }
            let stop = |(at, given): (usize, &Value)| {
                let called = format!("places[{at}]");
                let text = |key: &str| match given.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(text)) => Ok(Some(text.trim().to_owned()).filter(|text| !text.is_empty())),
                    Some(_) => Err(wrong(&format!("{called}.{key}"), "a text")),
                };
                // A place by itself is one without a note.
                let given_place = match given {
                    Value::String(place) => Some(place.trim().to_owned()).filter(|place| !place.is_empty()),
                    _ => text("place")?,
                };
                let place = given_place.ok_or_else(|| wrong(&format!("{called}.place"), "given"))?;
                let note = text("note")?;
                if note.as_ref().is_some_and(|note| note.chars().count() > MAX_NOTE_CHARS) {
                    return Err(wrong(&format!("{called}.note"), &format!("at most {MAX_NOTE_CHARS} characters")));
                }
                Ok(Stop { place: absolute(&format!("{called}.place"), place)?, note })
            };
            let stops = places.iter().enumerate().map(stop).collect::<Result<_, _>>()?;
            Ok(Tool::ShowOnCodeMap { title, stops })
        }
        LINK_CODE => {
            let label = required("label")?;
            if label.chars().count() > MAX_LABEL_CHARS {
                return Err(wrong("label", &format!("at most {MAX_LABEL_CHARS} characters")));
            }
            Ok(Tool::LinkCode { from: place("from")?, to: optional("to")?, label })
        }
        UNLINK_CODE => Ok(Tool::UnlinkCode {
            path: path("a file or folder")?,
            from: required("from")?,
            to: optional("to")?,
            label: optional("label")?,
        }),
        LIST_CODE_LINKS => Ok(Tool::ListCodeLinks { path: path("a file or folder")? }),
        _ => {
            let path = path("a folder")?;
            let discard_changes = match args.get("discard_changes") {
                None | Some(Value::Null) => false,
                Some(v) => v.as_bool().ok_or_else(|| wrong("discard_changes", "true or false"))?,
            };
            let branch = match args.get("branch") {
                None | Some(Value::Null) => BranchChoice::default(),
                Some(v) => {
                    let choice = BranchChoice::ALL.into_iter().find(|b| v.as_str() == Some(b.as_str()));
                    choice.ok_or_else(|| wrong("branch", "delete_if_merged, delete or keep"))?
                }
            };
            Ok(Tool::RemoveWorktree { path, discard_changes, branch })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn every_listed_tool_parses() {
        let tools = list();
        let names: Vec<&str> = tools.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        let sessions = [LIST_SESSIONS, CLOSE_SESSION, OPEN_WORKTREE_SESSION, REMOVE_WORKTREE, OPEN_FILE];
        let tasks = [LIST_PROJECTS, LIST_TASKS, ADD_TASK, CHECK_TASK, REMOVE_TASK];
        let code = [READ_CODE_MAP, SEARCH_CODE_MAP, SHOW_ON_CODE_MAP, LINK_CODE, UNLINK_CODE, LIST_CODE_LINKS];
        assert_eq!(names, [&sessions[..], &tasks, &code].concat());
        for t in tools.as_array().unwrap() {
            assert_eq!(t["inputSchema"]["type"], "object", "{t}");
            assert!(t["description"].as_str().is_some_and(|d| !d.contains("  ")), "{t}");
        }
    }

    #[test]
    fn calls() {
        assert_eq!(parse("list_sessions", &Map::new()), Ok(Tool::ListSessions));
        assert_eq!(parse("close_session", &args(json!({"session": 7}))), Ok(Tool::CloseSession { session: TabId(7) }));
        let dir = std::env::temp_dir().join("app-feature");
        let path = dir.to_string_lossy().into_owned();
        assert_eq!(
            parse("remove_worktree", &args(json!({"path": path}))),
            Ok(Tool::RemoveWorktree {
                path: dir.clone(),
                discard_changes: false,
                branch: BranchChoice::DeleteIfMerged
            })
        );
        assert_eq!(
            parse("remove_worktree", &args(json!({"path": path, "discard_changes": true, "branch": "keep"}))),
            Ok(Tool::RemoveWorktree { path: dir.clone(), discard_changes: true, branch: BranchChoice::Keep })
        );
        let file = dir.join("src").join("main.rs");
        let path = file.to_string_lossy().into_owned();
        assert_eq!(
            parse("open_file", &args(json!({"path": path}))),
            Ok(Tool::OpenFile { path: file.clone(), line: None })
        );
        assert_eq!(
            parse("open_file", &args(json!({"path": path, "line": 42}))),
            Ok(Tool::OpenFile { path: file.clone(), line: Some(42) })
        );
        // Written with more than it takes, it is cut down to the same path.
        let dotted = format!("{}/./src//main.rs", dir.display());
        let Ok(Tool::OpenFile { path: read, .. }) = parse("open_file", &args(json!({"path": dotted}))) else {
            panic!("not read")
        };
        assert_eq!(read.as_os_str(), file.as_os_str());
    }

    #[test]
    fn task_calls() {
        assert_eq!(parse("list_projects", &Map::new()), Ok(Tool::ListProjects));
        assert_eq!(
            parse("add_task", &args(json!({"title": "  Fix the build\n\n- on Windows\n"}))),
            Ok(Tool::AddTask { title: "Fix the build\n\n- on Windows".into(), project: None })
        );
        assert_eq!(
            parse("add_task", &args(json!({"title": "Fix the build", "project": 7}))),
            Ok(Tool::AddTask { title: "Fix the build".into(), project: Some(ProjectId(7)) })
        );
        // As long as a task gets, counted in characters.
        let longest = "é".repeat(MAX_TASK_CHARS);
        assert_eq!(
            parse("add_task", &args(json!({"title": longest}))),
            Ok(Tool::AddTask { title: longest.clone(), project: None })
        );

        let refused = |a: Value| match parse("add_task", &args(a)) {
            Err(ParseError::Arguments(why)) => why,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(json!({})), "title must be given.");
        assert_eq!(refused(json!({"project": 7})), "title must be given.");
        for title in [json!(""), json!(" \n "), json!(7), json!(["Fix the build"])] {
            assert_eq!(refused(json!({"title": title})), "title must be the task's text.");
        }
        assert_eq!(refused(json!({"title": format!("{longest}é")})), "title must be at most 2000 characters.");
        for project in [json!("app"), json!(1.5), json!(true)] {
            assert_eq!(
                refused(json!({"title": "Fix the build", "project": project})),
                "project must be a project id from list_projects."
            );
        }
        assert_eq!(refused(json!({"title": "Fix the build", "session": 3})), "add_task takes no argument session.");
    }

    #[test]
    fn calls_on_the_tasks_there_are() {
        assert_eq!(parse("list_tasks", &Map::new()), Ok(Tool::ListTasks { project: None }));
        assert_eq!(
            parse("list_tasks", &args(json!({"project": 7}))),
            Ok(Tool::ListTasks { project: Some(ProjectId(7)) })
        );
        // Checked off, unless done says otherwise.
        assert_eq!(
            parse("check_task", &args(json!({"task": 12}))),
            Ok(Tool::CheckTask { task: TaskId(12), done: true })
        );
        assert_eq!(
            parse("check_task", &args(json!({"task": 12, "done": false}))),
            Ok(Tool::CheckTask { task: TaskId(12), done: false })
        );
        assert_eq!(parse("remove_task", &args(json!({"task": 12}))), Ok(Tool::RemoveTask { task: TaskId(12) }));

        let refused = |name: &str, a: Value| match parse(name, &args(a)) {
            Err(ParseError::Arguments(why)) => why,
            other => panic!("{other:?}"),
        };
        for name in ["check_task", "remove_task"] {
            assert_eq!(refused(name, json!({})), "task must be given.");
            assert_eq!(refused(name, json!({"task": null})), "task must be given.");
            for task in [json!("12"), json!(1.5), json!(true), json!("Fix the build")] {
                assert_eq!(refused(name, json!({"task": task})), "task must be a task id from list_tasks.");
            }
        }
        assert_eq!(refused("check_task", json!({"task": 12, "done": "yes"})), "done must be true or false.");
        assert_eq!(refused("remove_task", json!({"task": 12, "done": true})), "remove_task takes no argument done.");
        assert_eq!(
            refused("list_tasks", json!({"project": "app"})),
            "project must be a project id from list_projects."
        );
        assert_eq!(refused("list_tasks", json!({"done": true})), "list_tasks takes no argument done.");

        // They name no text of the user's: logged whole, and they cross to
        // the app as they are.
        for tool in [
            Tool::ListTasks { project: Some(ProjectId(4)) },
            Tool::CheckTask { task: TaskId(12), done: false },
            Tool::RemoveTask { task: TaskId(12) },
        ] {
            assert_eq!(format!("{:?}", tool.logged()), format!("{tool:?}"));
            assert_eq!(serde_json::from_str::<Tool>(&serde_json::to_string(&tool).unwrap()).unwrap(), tool);
        }
    }

    #[test]
    fn worktree_session_calls() {
        let dir = std::env::temp_dir().join("app-feature");
        let path = dir.to_string_lossy().into_owned();
        assert_eq!(
            parse("open_worktree_session", &args(json!({"path": path}))),
            Ok(Tool::OpenWorktreeSession { path: dir.clone(), title: None, project: None })
        );
        // On one line, and as the system writes the path.
        let dotted = format!("{}/./src/..//", dir.display());
        let Ok(Tool::OpenWorktreeSession { path: read, title, project }) = parse(
            "open_worktree_session",
            &args(json!({"path": dotted, "title": " Fix the\n login  page ", "project": 4})),
        ) else {
            panic!("not read")
        };
        assert_eq!(read.as_os_str(), dir.join("src").join("..").as_os_str());
        assert_eq!((title.as_deref(), project), (Some("Fix the login page"), Some(ProjectId(4))));
        // Called with as much as a session's name takes.
        let longest = "é".repeat(MAX_SESSION_TITLE_CHARS);
        assert!(parse("open_worktree_session", &args(json!({"path": path, "title": longest}))).is_ok());

        let refused = |a: Value| match parse("open_worktree_session", &args(a)) {
            Err(ParseError::Arguments(why)) => why,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(json!({})), "path must be given.");
        assert_eq!(refused(json!({"path": "app-feature"})), "path must be an absolute path.");
        assert_eq!(refused(json!({"path": path, "title": 7})), "title must be a text.");
        assert_eq!(
            refused(json!({"path": path, "title": format!("{longest}é")})),
            "title must be at most 80 characters."
        );
        assert_eq!(
            refused(json!({"path": path, "project": "app"})),
            "project must be a project id from list_projects."
        );
        assert_eq!(refused(json!({"path": path, "branch": "x"})), "open_worktree_session takes no argument branch.");
        // A log gets where, not what it is called.
        let tool = Tool::OpenWorktreeSession { path: dir, title: Some("secret".into()), project: None };
        assert!(!format!("{:?}", tool.logged()).contains("secret"));
        assert_eq!(serde_json::from_str::<Tool>(&serde_json::to_string(&tool).unwrap()).unwrap(), tool);
        let listed = list();
        let described = listed
            .as_array()
            .into_iter()
            .flatten()
            .find(|tool| tool["name"] == OPEN_WORKTREE_SESSION)
            .expect("the tool is listed");
        assert!(described["description"].as_str().unwrap().contains("Mistral Vibe"));
    }

    #[cfg(windows)]
    #[test]
    fn paths_are_read_as_the_system_writes_them() {
        let read = |p: &str| match parse("remove_worktree", &args(json!({"path": p}))) {
            Ok(Tool::RemoveWorktree { path, .. }) => path,
            other => panic!("{other:?}"),
        };
        assert_eq!(read(r"\\?\D:\projects\app-feature").as_os_str(), r"D:\projects\app-feature");
        assert_eq!(read(r"\\?\UNC\server\share\app-feature").as_os_str(), r"\\server\share\app-feature");
        assert_eq!(read(r"D:\projects\app-feature").as_os_str(), r"D:\projects\app-feature");
        let Ok(Tool::OpenWorktreeSession { path, .. }) =
            parse("open_worktree_session", &args(json!({"path": r"\\?\D:\projects\app-feature\"})))
        else {
            panic!("not read")
        };
        assert_eq!(path.as_os_str(), r"D:\projects\app-feature");
    }

    #[test]
    fn code_map_calls() {
        let file = std::env::temp_dir().join("client.ts").to_string_lossy().into_owned();
        let from = format!("{file}#orders");
        assert_eq!(
            parse("link_code", &args(json!({"from": from, "to": "Stripe", "label": " Charges the card "}))),
            Ok(Tool::LinkCode { from: from.clone(), to: Some("Stripe".into()), label: "Charges the card".into() })
        );
        assert_eq!(
            parse("link_code", &args(json!({"from": file, "label": "Made by a tool"}))),
            Ok(Tool::LinkCode { from: file.clone(), to: None, label: "Made by a tool".into() })
        );
        assert_eq!(
            parse("read_code_map", &args(json!({"place": from}))),
            Ok(Tool::ReadCodeMap { place: from.clone() })
        );
        assert_eq!(
            parse("unlink_code", &args(json!({"path": file, "from": "client.ts#orders", "to": "Stripe"}))),
            Ok(Tool::UnlinkCode {
                path: file.clone().into(),
                from: "client.ts#orders".into(),
                to: Some("Stripe".into()),
                label: None
            })
        );
        let refused = |name: &str, a: Value| match parse(name, &args(a)) {
            Err(ParseError::Arguments(why)) => why,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused("link_code", json!({"from": from})), "label must be given.");
        assert_eq!(
            refused("link_code", json!({"from": "client.ts#orders", "label": "x"})),
            "from must be an absolute path, with # and the function's name."
        );
        assert_eq!(
            refused("link_code", json!({"from": from, "label": "x".repeat(201)})),
            "label must be at most 200 characters."
        );
        assert_eq!(refused("list_code_links", json!({})), "path must be given.");
        // A log gets where, not what.
        let tool = Tool::LinkCode { from: "a#b".into(), to: None, label: "secret".into() };
        assert!(!format!("{:?}", tool.logged()).contains("secret"));
    }

    #[test]
    fn places_to_show_on_the_map() {
        let file = std::env::temp_dir().join("client.ts").to_string_lossy().into_owned();
        let orders = format!("{file}#orders");
        let shown = json!({"title": " How orders load ", "places": [
            {"place": orders, "note": "Asks the server."},
            {"place": file, "note": null},
            orders,
        ]});
        let stop = |place: &str, note: Option<&str>| Stop { place: place.into(), note: note.map(str::to_owned) };
        let tool = Tool::ShowOnCodeMap {
            title: "How orders load".into(),
            stops: vec![stop(&orders, Some("Asks the server.")), stop(&file, None), stop(&orders, None)],
        };
        assert_eq!(parse("show_on_code_map", &args(shown)), Ok(tool.clone()));
        assert_eq!(serde_json::from_str::<Tool>(&serde_json::to_string(&tool).unwrap()).unwrap(), tool);
        assert_eq!(format!("{:?}", tool.logged()), "ShowOnCodeMap { stops: 3 }");
        assert_eq!(
            parse("search_code_map", &args(json!({"path": file, "query": " order "}))),
            Ok(Tool::SearchCodeMap { path: file.clone().into(), query: "order".into() })
        );

        let refused = |a: Value| match parse("show_on_code_map", &args(a)) {
            Err(ParseError::Arguments(why)) => why,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(json!({"places": [orders]})), "title must be given.");
        for places in [json!(null), json!([]), json!(orders)] {
            let why = refused(json!({"title": "x", "places": places}));
            assert_eq!(why, "places must be a list with at least one place.");
        }
        assert_eq!(refused(json!({"title": "x", "places": [orders, {"note": "x"}]})), "places[1].place must be given.");
        assert_eq!(
            refused(json!({"title": "x", "places": [{"place": "client.ts#orders"}]})),
            "places[0].place must be an absolute path, with # and the function's name."
        );
        assert_eq!(refused(json!({"title": "x", "places": vec![orders; 31]})), "places must be at most 30.");
    }

    #[test]
    fn a_log_does_not_get_a_tasks_text() {
        let tool = Tool::AddTask { title: "Rotate the key é12".into(), project: Some(ProjectId(4)) };
        assert_eq!(format!("{:?}", tool.logged()), "AddTask { chars: 18, project: Some(ProjectId(4)) }");
        // The other calls are logged whole.
        let tool = Tool::CloseSession { session: TabId(3) };
        assert_eq!(format!("{:?}", tool.logged()), format!("{tool:?}"));
        assert_eq!(format!("{:?}", Tool::ListProjects.logged()), "ListProjects");
    }

    #[test]
    fn wrong_calls() {
        assert_eq!(parse("rm_rf", &Map::new()), Err(ParseError::Unknown));
        let refused = |name: &str, a: Value| match parse(name, &args(a)) {
            Err(ParseError::Arguments(why)) => why,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused("close_session", json!({})), "session must be given.");
        assert_eq!(
            refused("close_session", json!({"session": "agents"})),
            "session must be a session id from list_sessions."
        );
        assert_eq!(refused("list_sessions", json!({"all": true})), "list_sessions takes no argument all.");
        assert_eq!(refused("remove_worktree", json!({"path": "app-feature"})), "path must be an absolute path.");
        let path = std::env::temp_dir().to_string_lossy().into_owned();
        assert_eq!(
            refused("remove_worktree", json!({"path": path, "branch": "maybe"})),
            "branch must be delete_if_merged, delete or keep."
        );
        assert_eq!(
            refused("remove_worktree", json!({"path": path, "discard_changes": "yes"})),
            "discard_changes must be true or false."
        );
        assert_eq!(refused("open_file", json!({})), "path must be given.");
        assert_eq!(refused("open_file", json!({"path": 7})), "path must be a file.");
        assert_eq!(refused("open_file", json!({"path": "src/main.rs"})), "path must be an absolute path.");
        for line in [json!(0), json!(-3), json!(1.5), json!("12"), json!(u64::MAX)] {
            assert_eq!(
                refused("open_file", json!({"path": path, "line": line})),
                "line must be a line number, counted from 1."
            );
        }
    }

    #[test]
    fn calls_survive_the_trip_to_the_app() {
        let tool =
            Tool::RemoveWorktree { path: "/src/app-x".into(), discard_changes: true, branch: BranchChoice::Delete };
        let wire = serde_json::to_string(&tool).unwrap();
        assert_eq!(serde_json::from_str::<Tool>(&wire).unwrap(), tool);
        let wire = serde_json::to_string(&Tool::CloseSession { session: TabId(3) }).unwrap();
        assert_eq!(wire, r#"{"tool":"close_session","session":3}"#);
        for line in [Some(12), None] {
            let tool = Tool::OpenFile { path: "/src/app/main.rs".into(), line };
            let wire = serde_json::to_string(&tool).unwrap();
            assert_eq!(serde_json::from_str::<Tool>(&wire).unwrap(), tool);
        }
        let wire = serde_json::to_string(&Tool::ListProjects).unwrap();
        assert_eq!(wire, r#"{"tool":"list_projects"}"#);
        assert_eq!(serde_json::from_str::<Tool>(&wire).unwrap(), Tool::ListProjects);
        for project in [Some(ProjectId(4)), None] {
            let tool = Tool::AddTask { title: "Fix the build\n- on Windows".into(), project };
            let wire = serde_json::to_string(&tool).unwrap();
            assert_eq!(serde_json::from_str::<Tool>(&wire).unwrap(), tool);
        }
    }
}
