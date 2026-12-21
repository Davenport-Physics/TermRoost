//! Application state, messages and update logic.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::futures::StreamExt as _;
use iced::widget::{column, container, operation, pane_grid, row, stack, text_editor};
use iced::{Element, Length, Subscription, Task, keyboard, window};
use serde::{Deserialize, Serialize};
use termroost_core::agent::key::Permission;
use termroost_core::session::shell::{self, ShellOption};
use termroost_core::session::{bundled_bash, bundled_nvim, nvim_themes};
use termroost_core::{
    Activity, AgentEvent, AgentKind, Alert, Axis, Command, Core, Event, GroupId, NoteId, Outcome, PaneId, ProjectId,
    RemoteStatus, TabId, TaskId, dictation, git,
};

use crate::all_tasks::{AllTasks, AllTasksMsg};
use crate::archive::ArchiveMsg;
use crate::askpass::{Asks, Prompts};
use crate::branches::{BranchDelete, BranchesForm, BranchesMsg};
use crate::code_map::MapMsg;
use crate::color_picker::{ColorPicker, Hsl};
use crate::dictation::{Dictating, DictationMsg};
use crate::editor::code_theme::CodeTheme;
use crate::editor::{DocId, EditorApp, EditorMsg, FileEditor, MenuOf, SessionFiles};
use crate::files::{FilesMsg, FilesState};
use crate::git_panel::{Done, GitLog, GitOp, GitRun, LogRead};
use crate::git_view::{GitViewMsg, LineAt};
use crate::groups;
use crate::keymap::{Action, Combo, Keymap, Scope};
use crate::languages::{InstallMode, LangMsg, Languages};
use crate::layout_conv;
use crate::log_menus::{DropStashQuestion, LeaveQuestion, LogMenu, RevertQuestion, leaving_behind};
use crate::mcp::{McpMsg, McpOpening, McpServer};
use crate::meter::{self, Meter, MeterMsg};
use crate::mythos::{MythosForm, MythosMsg};
use crate::notes::{Notes, NotesMsg};
use crate::notify::{self, About, Category, Inbox, Level, Notice, PaneNotices, Toast};
use crate::recent::{self, RecentMenu, RecentMsg};
use crate::remotes::{RemotesForm, RemotesMsg};
use crate::search::{self, SearchMsg, Searches};
use crate::side_panel::SideTab;
use crate::sidebar::ListMenu;
use crate::standing::{StandingRead, Standings};
use crate::terminal_view::{self, KeyboardFocus, LastTyped};
use crate::theme;
use crate::themes::{self, ColorField, Hex, ThemeDef, ThemeStore};
use crate::toasts;
use crate::ui;
use crate::usages::{Listed, UsagesMsg};
use crate::worktree::{WorktreeForm, WorktreeMsg};
use crate::worktree_remove::{Removal, RemoveForm, RemoveMsg};

/// How often the branches of the visible sessions, and the git log when it
/// shows, are checked again.
const GIT_POLL: Duration = Duration::from_secs(2);

const PREFS_KEY: &str = "iced.prefs";
pub const RENAME_INPUT: &str = "rename-input";
pub const PROJECT_SEARCH: &str = "project-search";
pub const TASK_INPUT: &str = "task-input";
pub const TASK_EDIT_INPUT: &str = "task-edit-input";
/// Widget id of the Tasks tab's list, for scrolling it.
pub const TASKS_LIST: &str = "tasks-list";
pub const DIALOG_FIRST_INPUT: &str = "dialog-first-input";

/// Front-end preferences, stored in the core as an opaque JSON value.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub font_size: f32,
    /// The right panel is shown (its old name is from when it only held tasks).
    #[serde(rename = "tasks_open")]
    pub panel_open: bool,
    /// What the right panel shows.
    pub side_tab: SideTab,
    /// It shows the Run tab, which is stored as another (see `SideTab::Run`).
    pub side_run: bool,
    pub show_done: bool,
    pub tasks_this_tab_only: bool,
    /// The dialog of every project's tasks shows the finished ones too.
    pub all_tasks_show_done: bool,
    pub window: Option<WindowGeom>,
    /// Extra arguments last used per agent kind.
    pub agent_args: HashMap<String, String>,
    /// Switch between `light_theme` and `dark_theme` with the system setting.
    pub follow_system: bool,
    /// Theme used when not following the system.
    pub theme: String,
    /// Theme used in light mode when following the system (the last light theme picked).
    pub light_theme: String,
    /// Theme used in dark mode when following the system (the last dark theme picked).
    pub dark_theme: String,
    /// Terminal colors come from this theme; `None` matches the interface theme.
    pub terminal_theme: Option<String>,
    /// The user was already asked about the Codex hook at startup.
    pub codex_hook_asked: bool,
    /// Keyboard shortcuts the user changed: action id -> its shortcuts, such
    /// as `"Ctrl+Shift+T"`. Actions not listed use their defaults.
    pub shortcuts: BTreeMap<String, Vec<String>>,
    /// How to tell the user that a command failed.
    pub notify_errors: Level,
    /// How to tell the user that a coding agent finished or needs them.
    pub notify_agents: Level,
    /// Also tell when an agent ends its turn while its sub-agents still run;
    /// it goes on by itself when they report back.
    pub notify_subagent_waits: bool,
    /// Where in the window pop-ups about alerts show.
    pub toast_position: toasts::Position,
    /// Ask before quitting while terminals run programs.
    pub confirm_quit: bool,
    /// The git log shows every branch, not just the session's.
    pub log_all_branches: bool,
    /// Pull rebases the branch's own commits on top of what came in,
    /// instead of merging.
    pub pull_rebase: bool,
    /// What files open in: the built-in editor, or Neovim/Vim in a terminal.
    pub file_editor: FileEditor,
    /// The terminal editor's command line (the file is added at the end);
    /// empty finds Neovim or Vim.
    pub editor_command: String,
    /// The app a line of a diff opens in ("Open at this line"); `None` opens
    /// it as files open.
    pub diff_editor: Option<EditorApp>,
    /// The built-in editor numbers the lines of a file.
    pub line_numbers: bool,
    /// The built-in editor shows a file in miniature beside its text.
    pub minimap: bool,
    /// The theme code is colored in; `None` takes the one for the
    /// interface's tone, on the interface's background.
    pub code_theme: Option<CodeTheme>,
    /// The colorscheme Neovim gets, with Terminal Rooster's setup: one of a
    /// theme plugin (by its key), or (`None`) the colors of `code_theme`.
    pub nvim_theme: Option<String>,
    /// Neovim runs with Terminal Rooster's setup (language servers and
    /// such); `None` does unless the user has a configuration of their own.
    pub nvim_setup: Option<bool>,
    /// Where a name's usages show: the built-in editor's, and those of
    /// Neovim with Terminal Rooster's setup.
    pub usages: termroost_core::lsp::usages::View,
    /// Whether to ask before installing a language's support.
    pub install_languages: InstallMode,
    /// The note to focus when opening each project's Notes panel.
    pub shown_notes: BTreeMap<ProjectId, NoteId>,
    /// The branch each project's new worktrees last started from.
    pub worktree_base: BTreeMap<ProjectId, String>,
    /// What a new Mythos session may do without asking, as last picked.
    pub mythos_permission: Permission,
    /// The microphone dictation listens to; `None`: the system's default
    /// one.
    pub dictation_microphone: Option<dictation::Microphone>,
    /// The speech model dictation uses.
    pub dictation_model: dictation::Model,
    /// Dictation stops on its own after this many milliseconds of quiet
    /// following speech; `None` listens until stopped.
    pub dictation_stop_after_ms: Option<u32>,
    /// Dictated text is followed by Enter.
    pub dictation_enter: bool,
    /// Coding agents act on the app through its MCP server (see `mcp`).
    pub mcp_server: bool,
    /// The bar over the terminals says how busy the session's computer is
    /// (see `meter`).
    pub show_meter: bool,
    /// The projects list shows the recent projects over the others (see
    /// `recent`).
    pub show_recent: bool,
    /// The projects typed into or heard from, the latest first (see
    /// `recent`).
    pub recent_projects: Vec<ProjectId>,
    /// How many of them the projects list shows over the others.
    pub recent_count: usize,
    /// The projects list's Recent section shows only its heading.
    pub recent_folded: bool,
    /// So does the list of every project, under it.
    pub all_folded: bool,
    /// What was chosen for commands to run with (the device a Flutter app
    /// runs on), per project and choice.
    pub run_choices: crate::runs::Choices,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            font_size: theme::DEFAULT_FONT_SIZE,
            panel_open: true,
            side_tab: SideTab::Tasks,
            side_run: false,
            show_done: true,
            tasks_this_tab_only: false,
            all_tasks_show_done: false,
            window: None,
            agent_args: HashMap::new(),
            follow_system: true,
            theme: themes::DARK.into(),
            light_theme: themes::LIGHT.into(),
            dark_theme: themes::DARK.into(),
            terminal_theme: None,
            codex_hook_asked: false,
            shortcuts: BTreeMap::new(),
            notify_errors: Level::Subtle,
            notify_agents: Level::Prominent,
            notify_subagent_waits: false,
            toast_position: toasts::Position::TopCenter,
            confirm_quit: true,
            line_numbers: true,
            minimap: true,
            code_theme: None,
            nvim_theme: None,
            log_all_branches: false,
            pull_rebase: true,
            file_editor: FileEditor::Builtin,
            editor_command: String::new(),
            diff_editor: None,
            nvim_setup: None,
            usages: Default::default(),
            install_languages: InstallMode::Ask,
            shown_notes: BTreeMap::new(),
            worktree_base: BTreeMap::new(),
            mythos_permission: Permission::default(),
            dictation_microphone: None,
            dictation_model: dictation::Model::default(),
            dictation_stop_after_ms: Some(2000),
            dictation_enter: true,
            mcp_server: false,
            show_meter: false,
            show_recent: false,
            recent_projects: Vec::new(),
            recent_count: recent::DEFAULT_COUNT,
            recent_folded: false,
            all_folded: false,
            run_choices: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct WindowGeom {
    pub width: f32,
    pub height: f32,
    pub x: Option<f32>,
    pub y: Option<f32>,
}

impl Prefs {
    pub fn load(core: &Core) -> Prefs {
        let mut prefs: Prefs = core.state().gui_value(PREFS_KEY).map(Prefs::read).unwrap_or_default();
        if prefs.side_run {
            prefs.side_tab = SideTab::Run;
        }
        prefs
    }

    /// The preferences saved as `saved`. One this build can't read (a
    /// choice a later build added, say) is left at its default, and the
    /// others are read all the same: failing them all would start from the
    /// defaults, which the next change then saves over what was there.
    fn read(saved: &str) -> Prefs {
        if let Ok(prefs) = serde_json::from_str(saved) {
            return prefs;
        }
        let Ok(serde_json::Value::Object(saved)) = serde_json::from_str(saved) else {
            tracing::warn!("the saved preferences can't be read; starting from the defaults");
            return Prefs::default();
        };
        // One at a time, each kept if the preferences still read with it.
        let mut readable = serde_json::Map::new();
        for (name, value) in saved {
            readable.insert(name.clone(), value);
            if serde_json::from_value::<Prefs>(serde_json::Value::Object(readable.clone())).is_err() {
                tracing::warn!(preference = %name, "this build can't read a saved preference; using its default");
                readable.remove(&name);
            }
        }
        serde_json::from_value(serde_json::Value::Object(readable)).unwrap_or_default()
    }

    pub fn level(&self, category: Category) -> Level {
        match category {
            Category::Error => self.notify_errors,
            Category::Agent => self.notify_agents,
        }
    }

    /// How long dictation waits in quiet after speech before it stops.
    pub fn dictation_stop_after(&self) -> Option<Duration> {
        self.dictation_stop_after_ms.map(|ms| Duration::from_millis(ms.into()))
    }
}

/// A terminal with programs running in it, listed when asking before quitting.
#[derive(Clone, Debug)]
pub struct RunningTerminal {
    pub pane: PaneId,
    /// "Session 2 · my-service".
    pub place: String,
    /// "Claude Code (working), cargo".
    pub programs: String,
    /// One of them is a coding agent.
    pub agent: bool,
    /// One of them is the user's: neither a coding agent nor started by
    /// one, such as an editor or a dev server.
    pub users: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameTarget {
    Project(ProjectId),
    Group(GroupId),
    Tab(TabId),
    Note(NoteId),
}

#[derive(Clone, Debug)]
pub struct Rename {
    pub target: RenameTarget,
    pub value: String,
}

#[derive(Clone, Debug)]
pub enum Dialog {
    Project {
        editing: Option<ProjectId>,
        name: String,
        dir: String,
        shell: String,
        /// The SSH host the project is on; empty: this computer.
        host: String,
        /// The host is being asked whether the folder is there.
        checking: bool,
        error: Option<String>,
    },
    ConfirmDeleteProject(ProjectId),
    /// Deleting a group's listed projects.
    ConfirmDeleteGroup(GroupId),
    ConfirmDeleteTab(TabId),
    /// Closing every session of a project, some running programs.
    CloseSessions {
        project: ProjectId,
        running: Vec<RunningTerminal>,
    },
    /// Archiving a listed project, or a group's, stops programs running in
    /// its terminals, or closes files with unsaved changes.
    ConfirmArchive {
        item: groups::Row,
        running: Vec<RunningTerminal>,
    },
    /// The archived projects, to restore or delete.
    Archive {
        /// Those whose folders are gone, as they were when it opened.
        missing: HashSet<ProjectId>,
    },
    /// Deleting an archived project, or a group's archived projects; the
    /// archive comes back after.
    ConfirmDeleteArchived(groups::Row),
    Pane {
        pane: PaneId,
        resume: String,
        args: String,
        /// Keep the terminal running when Terminal Rooster quits.
        keep: bool,
    },
    /// Starting an agent that isn't installed: install it first?
    InstallAgent {
        pane: PaneId,
        kind: AgentKind,
        args: String,
        /// What installs it, shown before it runs.
        command: String,
    },
    /// Offer to add the Codex hook (shown once at startup).
    CodexHook,
    /// A small Codex window for trusting the hook (`/hooks`).
    CodexTrust(termroost_core::TerminalHandle),
    /// Says once what was carried over from TermRoost, the app's old name.
    Renamed(termroost_core::Renamed),
    /// Switch the session to another git worktree, or make one.
    Worktree(Box<WorktreeForm>),
    /// Start Claude Code with Mythos in a session of its own.
    Mythos(Box<MythosForm>),
    /// Ask before removing a worktree, which closes its sessions.
    RemoveWorktree(Box<RemoveForm>),
    /// Add remotes to the Git tab's repository, or change their URLs.
    Remotes(Box<RemotesForm>),
    /// The session's branches: how far they are merged, marking them, and
    /// deleting them.
    Branches(Box<BranchesForm>),
    /// Quitting while terminals still run programs, files have unsaved
    /// changes, or git is still removing a worktree (`App::removals`, shown
    /// as they are now).
    ConfirmQuit {
        running: Vec<RunningTerminal>,
        /// Files with unsaved changes ("src/main.rs (agents)").
        unsaved: Vec<String>,
        dont_ask: bool,
    },
    /// Closing files with unsaved changes (named like "src/main.rs").
    CloseFiles {
        docs: Vec<DocId>,
        names: Vec<String>,
    },
    /// Saving a file that changed on disk since it was read.
    SaveConflict {
        doc: DocId,
        name: String,
    },
    /// Files another app dropped on a folder of the Files tab: move or copy
    /// them there?
    DropFiles {
        files: Vec<PathBuf>,
        into: PathBuf,
    },
    /// Deleting a file or folder of the Files tab.
    DeleteFile {
        path: PathBuf,
        is_dir: bool,
        /// Why the system's bin didn't take it: the question is whether to
        /// delete it for good.
        refused: Option<String>,
    },
    /// Closing every note of a project.
    CloseAllNotes {
        project: ProjectId,
        /// Asked from the notes popup, which comes back after.
        popup: bool,
    },
    /// Reverting a commit of the Git tab's log: committing its opposite.
    ConfirmRevert(Box<RevertQuestion>),
    /// Deleting a stash of the Git tab's log.
    ConfirmDropStash(Box<DropStashQuestion>),
    /// A checkout from the Git tab that leaves commits behind.
    ConfirmLeave(Box<LeaveQuestion>),
    /// The selected project's notes, over everything else.
    Notes,
    /// Every project's tasks.
    AllTasks,
    /// Searching the files of the session's folder (see `search`).
    Search,
    /// The built-in editor's shortcuts, to change without leaving a file.
    EditorShortcuts,
    /// Dictating needs the speech model: download it, then dictate into
    /// `pane`?
    DictationModel {
        pane: PaneId,
    },
    /// Adding a command for the Run tab, or changing one.
    Command(Box<crate::runs::CommandForm>),
}

/// State of the settings page while it is open.
#[derive(Clone, Debug, Default)]
pub struct SettingsState {
    pub section_query: String,
    /// Custom theme being edited.
    pub editing: Option<String>,
    /// Raw text of color fields (kept while not yet a valid color).
    pub inputs: HashMap<ColorField, String>,
    /// Color picker open under one of the edited theme's colors.
    pub picker: Option<ColorPicker>,
    pub name_input: String,
    pub name_error: Option<String>,
    pub shell_input: String,
    /// The terminal editor files open in when no command is set (looked
    /// for when settings open).
    pub editor_found: Option<PathBuf>,
    /// The editor apps installed, looked for when settings open; `None`
    /// until that is known.
    pub editor_apps: Option<Vec<EditorApp>>,
    /// The user's own Neovim, on PATH.
    pub nvim_on_path: Option<PathBuf>,
    /// Whether Neovim runs with Terminal Rooster's setup (see
    /// [`App::nvim_setup_on`]).
    pub nvim_setup: bool,
    /// Why the file manager didn't open on the data or logs folder.
    pub folder_error: Option<String>,
}

/// A shortcut being changed, in Settings or in the dialog of the editor's
/// shortcuts.
#[derive(Clone, Debug, Default)]
pub struct ShortcutEdit {
    /// Waiting for the keys of a new shortcut for this action.
    pub recording: Option<Action>,
    /// What the last shortcut change did, e.g. which action lost its keys.
    pub note: Option<String>,
}

/// One of the two lists that show tasks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskList {
    /// The Tasks tab of the right panel: the selected project's.
    Tab,
    /// The dialog of every project's tasks (see `all_tasks`).
    All,
}

/// A task whose text is being changed.
pub struct TaskEdit {
    pub task: TaskId,
    /// The text, in a box as high as it needs: all of it shows.
    pub content: text_editor::Content,
    /// The list it is changed in. Both may show the task at once (the
    /// dialog is over the tab): only this one shows the box.
    pub list: TaskList,
}

impl TaskEdit {
    /// With the cursor at the end, so what is typed goes after the text.
    fn new(task: TaskId, title: &str, list: TaskList) -> TaskEdit {
        let mut content = text_editor::Content::with_text(title);
        content.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        TaskEdit { task, content, list }
    }

    /// The text as typed. Its lines are joined the same way whatever ended
    /// them in what was pasted.
    pub fn text(&self) -> String {
        self.content.lines().map(|l| l.text).collect::<Vec<_>>().join("\n")
    }
}

/// Choice in a task's "linked session" dropdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabChoice {
    pub id: Option<TabId>,
    pub label: String,
}

impl std::fmt::Display for TabChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

/// Installing TerminalRooster's own bash or Neovim (Settings, Windows only).
#[derive(Clone, Debug, Default)]
pub enum InstallState {
    #[default]
    Idle,
    Running(bundled_bash::Progress),
    Failed(String),
}

/// News from the thread installing the bash or Neovim.
#[derive(Clone, Debug)]
pub enum InstallEvent {
    Progress(bundled_bash::Progress),
    Done(Result<PathBuf, String>),
}

#[derive(Clone, Debug)]
pub enum Message {
    Core(Event),
    Tick,
    WindowMoved(iced::Point),
    WindowResized(iced::Size),
    /// The window gained (`true`) or lost focus.
    WindowFocus(window::Id, bool),
    WindowFound(Option<window::Id>),
    /// The window's id from the system.
    WindowRawId(u64),
    CloseRequested,
    /// Bring what a notification is about into view: a terminal, which is
    /// focused, or the tasks of a project.
    ShowNotified(About),
    /// Take down the pop-up of this notification in the list under the bell.
    DismissToast(u64),
    /// Open or close the list of notifications under the bell.
    ToggleInbox,
    CloseInbox,
    /// Empty that list.
    ClearInbox,
    NotifyLevel(Category, Level),
    NotifySubagentWaits(bool),
    ToastPosition(toasts::Position),
    ShellIntegration(bool),
    ConfirmQuitPref(bool),
    /// "Don't ask again" in the quit dialog.
    DialogDontAsk(bool),
    TestNotification,
    Key(keyboard::Event),
    /// Escape, even when a text input captured it (closes dialogs and editors).
    Escape,
    /// Tab/Shift+Tab, even when captured (moves between dialog fields).
    TabKey {
        shift: bool,
    },
    /// Enter, even when captured (confirms dialogs without text fields).
    Enter,
    /// Which of Shift, Ctrl, Alt and the logo key are held now.
    Modifiers(keyboard::Modifiers),
    /// The mouse's back button (or its forward one) was pressed, wherever
    /// the pointer is.
    BackButton {
        forward: bool,
    },
    Shortcut(Action),

    SelectProject(ProjectId),
    /// Try now to connect to a remote host that couldn't be reached.
    ConnectHost(String),
    SelectTab(TabId),
    NewTab,
    /// Move or group projects (dragged, or moved with the keyboard): a
    /// `MoveProject`, `MoveGroup` or `GroupProjects` command.
    ArrangeProjects(Command),
    /// Show or hide a group's projects.
    ToggleGroup(GroupId),
    /// A double click on a group: rename it. Its first click opened or
    /// closed the group, so that is undone.
    GroupDoubleClicked(GroupId),
    /// Open (or close) the menu of a row of the projects list.
    ListMenu(Option<ListMenu>),
    Archive(ArchiveMsg),
    /// Move a session to this index of its project's list without it.
    MoveTab(TabId, usize),
    /// The text in the projects search box changed.
    ProjectSearch(String),
    /// Enter in the projects search box: open the first project it lists.
    ProjectSearchSubmit,
    /// Empty the projects search box (its ✕).
    ProjectSearchClear,
    /// Escape in the projects search box: empty it and go back to the terminal.
    ProjectSearchEscape,

    NewProject,
    EditProject(ProjectId),

    OpenSettings,
    CloseSettings,
    SettingsSectionQuery(String),
    JumpToSettingsSection(&'static str),
    /// Open the file manager on one of Terminal Rooster's own folders (settings).
    OpenFolder(PathBuf),
    FolderOpened(Result<(), String>),
    AddCodexHook,
    RemoveCodexHook,
    /// Open the Codex window to trust the hook.
    TrustCodexHook,
    /// git or ssh asks for a password, a passphrase or a yes (see `askpass`).
    AskPass(termroost_core::askpass::Prompt),
    /// What is typed in answer (never logged).
    AskPassInput(String),
    /// Answer the question on screen, or (`false`) cancel it.
    AskPassAnswer(bool),
    /// Coding agents calling the MCP server, and its switch.
    Mcp(McpMsg),
    Noop,
    SystemTheme(iced::theme::Mode),
    FollowSystem(bool),
    /// Use a theme for the interface.
    UseTheme(String),
    /// Take terminal colors from a theme (`None`: match the interface).
    TerminalTheme(Option<String>),
    EditTheme(String),
    DuplicateTheme(String),
    DeleteTheme(String),
    ThemeNameInput(String),
    ThemeColor(ColorField, String),
    /// Open the color picker for a color of the edited theme (`None`: close it).
    PickColor(Option<ColorField>),
    /// A hue/saturation/lightness slider of the color picker moved.
    PickerHsl(Hsl),
    FontSize(f32),
    ShellInput(String),
    ShellCommit,
    /// Wait for the keys of a new shortcut for an action (`None`: stop waiting).
    RecordShortcut(Option<Action>),
    RemoveShortcut(Action, Combo),
    /// Back to the default shortcuts of one action, or of all (`None`).
    ResetShortcuts(Option<Action>),

    PaneSettings(PaneId),
    AskDeleteProject(ProjectId),
    /// Ask before deleting a group's listed projects.
    AskDeleteGroup(GroupId),
    AskDeleteTab(TabId),
    /// Ask before closing every session of a project.
    AskCloseSessions(ProjectId),
    DialogName(String),
    DialogDir(String),
    DialogShell(String),
    DialogHost(String),
    /// The project dialog's host said where its folder is, or why not.
    ProjectChecked(Result<PathBuf, String>),
    DialogResume(String),
    DialogArgs(String),
    DialogKeepRunning(bool),
    BrowseDir,
    DirPicked(Option<PathBuf>),
    DialogSubmit,
    DialogCancel,
    DialogStartAgent(AgentKind),
    DialogClearAgent,

    StartRename(RenameTarget),
    RenameInput(String),
    RenameCommit,
    RenameCancel,

    FocusPane(PaneId),
    PaneClicked(pane_grid::Pane),
    PaneDragged(pane_grid::DragEvent),
    PaneResized(pane_grid::ResizeEvent),
    Split(PaneId, Axis),
    ClosePane(PaneId),
    RestartPane(PaneId),
    StartAgent(PaneId, AgentKind),
    /// Show a terminal that keeps running in a console window of its own.
    OpenInWindow(PaneId),
    /// Show a terminal here again that a window of its own shows.
    BringBack(PaneId),

    /// Whether an agent to start has to be installed first (`install`: how).
    /// `request`: which one it was looked into for.
    AgentChecked {
        request: u64,
        pane: PaneId,
        kind: AgentKind,
        args: String,
        install: Option<String>,
    },

    /// It still isn't known for this request: say what is waited for.
    AgentCheckWaits {
        request: u64,
        pane: PaneId,
        kind: AgentKind,
    },

    /// Show the right panel on this tab, or hide it if it already shows it.
    TogglePanel(SideTab),
    /// Show the right panel on this tab.
    ShowPanel(SideTab),
    ClosePanel,
    Files(FilesMsg),
    Editor(EditorMsg),
    Notes(NotesMsg),
    /// The Run tab, and the sessions that run commands.
    Runs(crate::runs::RunsMsg),
    Dictation(DictationMsg),
    /// Edit files in the built-in editor or in a terminal editor (settings).
    FileEditor(FileEditor),
    /// The terminal editor's command line changed (settings).
    EditorCommand(String),
    /// Open lines of diffs in this app, or as files open (settings).
    DiffEditor(Option<EditorApp>),
    /// The editor apps installed, looked for as settings opened.
    EditorAppsFound(Vec<EditorApp>),
    /// Run Neovim with Terminal Rooster's setup, or not (settings).
    NvimSetup(bool),
    /// Give Neovim this colorscheme of a theme plugin, or (`None`) the
    /// editor's colors (settings).
    NvimTheme(Option<String>),
    /// Usages an editor listed: where they show, and going to one.
    Usages(UsagesMsg),
    Languages(LangMsg),
    NewTaskInput(String),
    AddTask,
    TaskDone(TaskId, bool),
    TaskTab(TaskId, TabChoice),
    DeleteTask(TaskId),
    /// Change a task's text, in the list it was asked from.
    EditTask(TaskId, TaskList),
    /// Something done in the box of the task being changed: typing, moving,
    /// selecting.
    TaskEditAction(text_editor::Action),
    TaskEditCommit,
    TaskEditCancel,
    ShowDone(bool),
    ThisTabOnly(bool),
    /// A task was pressed: it may be dragged onto a session.
    TaskGrab(TaskId),
    /// The pointer moved while a task is held (window coordinates).
    TaskDragMove(iced::Point),
    /// The pointer went onto (`true`) or off a place a held task can be dropped.
    TaskDragOver(DropTarget, bool),
    /// A held task was let go over a session: link it to that session.
    TaskDrop(DropTarget),
    /// The button was let go (or the window lost focus): the task is put down.
    TaskDragEnd,
    /// The dialog of every project's tasks.
    AllTasks(AllTasksMsg),
    /// The dialog that searches the session's files.
    Search(SearchMsg),

    /// Shells found on this machine (detected in the background).
    ShellsDetected(Vec<ShellOption>),
    /// A shell picked from the list in settings becomes the default.
    PickDefaultShell(ShellOption),
    InstallBash,
    BashInstall(InstallEvent),
    InstallNvim(bundled_nvim::Install),
    NvimInstall(InstallEvent),
    InstallNvimThemes,
    NvimThemesInstall(InstallEvent),

    /// Time to read the visible sessions' branches again.
    GitPoll,
    GitStatus {
        /// Where each session directory of the selected project stands in
        /// git (`None`: not in a repository).
        statuses: Vec<(Place, Option<git::Status>)>,
        /// The directories of all sessions that no longer exist.
        gone: Vec<Place>,
    },
    /// Where the work in some working trees stands was read: what is not
    /// committed there, and the commits in no main branch.
    Standings(Vec<StandingRead>),
    /// The meter in the bar over the terminals: how busy the computer is.
    Meter(MeterMsg),
    /// The projects list's Recent section.
    Recent(RecentMsg),
    Worktree(WorktreeMsg),
    Mythos(MythosMsg),
    RemoveWorktree(RemoveMsg),
    LogRead(Box<LogRead>),
    LogAllBranches(bool),
    /// Do something to the Git tab's repository: pull, push or change its
    /// remote, check out a commit or branch, revert a commit, or stash the
    /// changes or bring them back.
    GitOp(GitOp),
    /// It was done (what happened, and whether a note says so), or why not.
    GitOpDone(PathBuf, Result<Done, String>),
    /// Open the menu of an item of the Git tab's log, or close it (`None`).
    LogMenu(Option<LogMenu>),
    /// Ask before reverting a commit of the log (by id).
    AskRevert(String),
    /// Ask before deleting a stash (by id).
    AskDropStash(String),
    PullRebase(bool),
    DismissGitNote,
    Remotes(RemotesMsg),
    Branches(BranchesMsg),
    /// Commits shown in place of the terminals.
    GitView(GitViewMsg),
    /// The map of a project's code.
    Map(MapMsg),

    /// Puts text on the clipboard.
    CopyText(String),
    DismissError,
    DismissNotice,
}

pub struct App {
    pub(crate) core: Core,
    pub(crate) grids: HashMap<TabId, pane_grid::State<PaneId>>,
    pub(crate) prefs: Prefs,
    prefs_dirty: bool,
    layout_dirty: HashSet<TabId>,
    pub(crate) rename: Option<Rename>,
    /// The projects list shows only projects matching this.
    pub(crate) project_search: String,
    /// The menu of a row of the projects list, while it is open.
    pub(crate) list_menu: Option<ListMenu>,
    /// The menu of the list's Recent section, while it is open.
    pub(crate) recent_menu: Option<RecentMenu>,
    pub(crate) dialog: Option<Dialog>,
    /// Questions from git and ssh, shown above any dialog.
    pub(crate) asks: Asks,
    /// Where they arrive; `None` if git can't ask here.
    askpass: Option<async_channel::Receiver<termroost_core::askpass::Prompt>>,
    pub(crate) new_task: String,
    pub(crate) task_edit: Option<TaskEdit>,
    /// What is typed into the dialog of every project's tasks, and where it goes.
    pub(crate) all_tasks: AllTasks,
    /// The folders read for the Files tab.
    pub(crate) files: FilesState,
    /// The searches of the files of each folder, and what they found.
    pub(crate) searches: Searches,
    /// The files each session has open.
    pub(crate) editors: HashMap<TabId, SessionFiles>,
    /// Only the visible file can play.
    pub(crate) playback: Option<crate::editor::media::Playback>,
    pub(crate) media_workers: crate::editor::media::Workers,
    /// The tab of the strip of open files whose menu is open.
    pub(crate) strip_menu: Option<MenuOf>,
    /// What floats over the text of a file in the built-in editor.
    pub(crate) editor_popup: Option<crate::editor::Popup>,
    /// The language servers of the files in the built-in editor.
    pub(crate) lsp: crate::editor::Lsp,
    /// The find box of the built-in editor, and what it finds.
    pub(crate) finder: crate::editor::Finder,
    /// Which of Shift, Ctrl, Alt and the logo key are held.
    pub(crate) held: keyboard::Modifiers,
    /// The line of a commit's or the changes' hunks whose menu is open.
    pub(crate) line_menu: Option<LineAt>,
    /// The item of the Git tab's log whose menu is open.
    pub(crate) log_menu: Option<LogMenu>,
    /// The line (from 1) a file not read yet (or its editor not started
    /// yet) goes to once it is, and one in the built-in editor once it is
    /// on screen.
    pub(crate) go_to: HashMap<DocId, u32>,
    /// What each file took the place of on screen as it was opened to be
    /// read (`None`: the terminals), to show again if it can't be read.
    pub(crate) shown_before: HashMap<DocId, Option<DocId>>,
    /// The files a terminal editor is being looked for to open: where each
    /// is, and its session's folder, as it was asked for.
    pub(crate) finding_editors: HashMap<DocId, (PathBuf, PathBuf)>,
    /// The agents to start of which it isn't known yet whether they are
    /// installed, by terminal: which request, and how much the terminal was
    /// used by then (see `TerminalHandle::uses`).
    agent_checks: HashMap<PaneId, (u64, Option<(u64, u64)>)>,
    agents_asked: u64,
    /// The usages last listed in each session: by a Neovim for the right
    /// panel, or by the built-in editor.
    pub(crate) usages: HashMap<TabId, Listed>,
    /// How many files for usages were given to Neovims (see `usages`).
    pub(crate) usages_files: u64,
    /// Whether Neovim runs with Terminal Rooster's setup, as
    /// [`App::nvim_setup_on`] last found: that looks at the disk, which the
    /// view can't do each time it is drawn.
    pub(crate) nvim_setup_now: bool,
    /// The last id given to an open file.
    pub(crate) next_doc: u64,
    /// The last version number given to the text of an open file.
    pub(crate) next_version: u64,
    /// The list of open files changed since it was last saved.
    pub(crate) open_files_dirty: bool,
    /// Open files are being compared with the disk.
    pub(crate) disk_polling: bool,
    /// The text of the notes, being edited.
    pub(crate) notes: Notes,
    /// What the Run tab read and listed.
    pub(crate) runs: crate::runs::Runs,
    /// Dictation into a terminal, while it listens or writes down, or its
    /// last note.
    pub(crate) dictating: Option<Dictating>,
    /// How many dictations were started (see [`Dictating`]).
    pub(crate) dictation_runs: u64,
    /// The microphones connected, for Settings: looked for when settings
    /// open and when their dropdown does, and kept so that the next time
    /// starts from what was there. `None` until first known.
    pub(crate) microphones: Option<dictation::Microphones>,
    /// Tabs with output the user has not looked at yet.
    pub(crate) activity: HashSet<TabId>,
    /// What goes on in the terminals that are not idle (see [`Activity`]).
    pub(crate) busy: HashMap<PaneId, Activity>,
    pub(crate) error: Option<String>,
    /// Information worth a banner that is not an error.
    pub(crate) notice: Option<String>,
    /// Git status of session directories, read in the background.
    pub(crate) git: HashMap<Place, Option<git::Status>>,
    /// A periodic git read is running.
    git_polling: bool,
    /// Session folders deleted outside the app (see `gone_folders`).
    pub(crate) gone: HashSet<Place>,
    /// Worktrees git is removing in the background, and ones it failed to.
    pub(crate) removals: Vec<Removal>,
    /// Worktrees a session's quick remove button is looking over, before
    /// they go.
    pub(crate) looking_over: Vec<PathBuf>,
    /// Branches git is deleting in the background.
    pub(crate) branch_deletes: Vec<BranchDelete>,
    /// How many times the Branches dialog's list was read, ever: each read
    /// is numbered, so only the one the dialog waits for is taken in.
    pub(crate) branch_reads: u64,
    /// The logs of the side panel's Git tab, by working tree: the one on
    /// screen, and the ones of other sessions, which show at once when the
    /// session is switched to.
    pub(crate) git_logs: HashMap<PathBuf, GitLog>,
    /// Whole versions of the files whose changes are open, for coloring.
    pub(crate) sources: crate::git_view::Sources,
    /// What the Git tab did last to a repository, or is doing.
    pub(crate) git_run: Option<GitRun>,
    /// Working trees whose log is being read.
    pub(crate) log_reads: HashSet<PathBuf>,
    /// Logs of other sessions to read ahead (see `read_ahead`).
    pub(crate) ahead_queue: VecDeque<git::Repo>,
    /// The working tree whose log is read ahead now.
    pub(crate) reading_ahead: Option<PathBuf>,
    /// Where the work of the listed sessions stands: what is not committed
    /// in their working trees, and their commits in no main branch.
    pub(crate) standings: Standings,
    /// How busy the computer of the session on screen is, as last read.
    pub(crate) meter: Meter,
    pub(crate) themes: ThemeStore,
    themes_dirty: bool,
    pub(crate) settings: Option<SettingsState>,
    /// Shells installed on this machine, for the shell pickers.
    pub(crate) shells: Vec<ShellOption>,
    /// SSH hosts to offer in the project dialog: those of `~/.ssh/config`
    /// and of the projects.
    pub(crate) ssh_hosts: Vec<String>,
    pub(crate) bash_install: InstallState,
    pub(crate) nvim_install: InstallState,
    pub(crate) nvim_themes_install: InstallState,
    pub(crate) nvim_install_kind: bundled_nvim::Install,
    pub(crate) languages: Languages,
    pub(crate) system_mode: iced::theme::Mode,
    ui_theme: iced::Theme,
    /// Cached Codex integration state (reads files, so refreshed on demand).
    pub(crate) codex_hook: termroost_core::CodexHookStatus,
    /// Shortcuts in effect (from `prefs.shortcuts`); shared with the terminals.
    pub(crate) keymap: Arc<Keymap>,
    pub(crate) shortcut_edit: ShortcutEdit,
    /// Which terminal has the keyboard; shared with the terminals.
    pub(crate) keyboard_focus: KeyboardFocus,
    /// Which terminal was typed into last; shared with the terminals.
    pub(crate) last_typed: LastTyped,
    /// A task held with the mouse, to be dropped on a session.
    pub(crate) task_drag: Option<TaskDrag>,
    /// Alerts in terminals the user has not looked at since.
    pub(crate) notices: HashMap<PaneId, PaneNotices>,
    /// Pop-ups about terminals that are out of view, and about tasks agents
    /// added, oldest first.
    pub(crate) toasts: Vec<Toast>,
    /// Every alert, for the list under the bell.
    pub(crate) inbox: Inbox,
    window_focused: bool,
    window_id: Option<window::Id>,
    /// The terminal the user is looking at: the focused one of the visible
    /// session, while the window has focus. Programs in it are told they
    /// have focus (if they asked to know), and its alerts are dropped.
    attended: Option<PaneId>,
    /// Clicks on desktop notifications, by what they are about.
    clicks: (async_channel::Sender<About>, async_channel::Receiver<About>),
    /// The MCP server, while it is on (see `mcp`).
    pub(crate) mcp: Option<McpServer>,
    /// Why the MCP server is off though turned on.
    pub(crate) mcp_error: Option<String>,
    /// What agents run as their MCP server (see `mcp::server_exe`).
    pub(crate) mcp_exe: Option<PathBuf>,
    /// How many times the MCP server was started.
    pub(crate) mcp_runs: u64,
    /// The files agents asked to open that are still being read.
    pub(crate) mcp_opening: Vec<McpOpening>,
    /// Sessions agents opened in worktrees, each with the session of the
    /// agent that opened it, which the next one it opens follows too.
    pub(crate) opened_from: HashMap<TabId, TabId>,
    closing: bool,
}

/// Where a task can be dropped to link it to a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropTarget {
    /// A session in the sessions list.
    Session(TabId),
    /// The terminals of the session on screen.
    Terminals,
}

/// A task being dragged from the task panel onto a session.
#[derive(Clone, Copy, Debug)]
pub struct TaskDrag {
    pub task: TaskId,
    /// Where the pointer was when it first moved after the press.
    origin: Option<iced::Point>,
    /// Where the pointer is now (window coordinates).
    pub cursor: Option<iced::Point>,
    /// Far enough from where it was picked up to be a drag rather than a click.
    pub moving: bool,
    /// The drop target under the pointer.
    pub over: Option<DropTarget>,
}

/// How far the pointer moves with a task held before it counts as dragging it.
const TASK_DRAG_THRESHOLD: f32 = 5.0;

/// Hashable wrapper so the event receiver can back a subscription.
struct Events(async_channel::Receiver<Event>);

impl Hash for Events {
    fn hash<H: Hasher>(&self, state: &mut H) {
        "terminalrooster-core-events".hash(state);
    }
}

/// Hashable wrapper for what language servers send.
struct Servers(async_channel::Receiver<termroost_core::lsp::client::Incoming>);

impl Hash for Servers {
    fn hash<H: Hasher>(&self, state: &mut H) {
        "terminalrooster-language-servers".hash(state);
    }
}

/// Hashable wrapper for the clicks on desktop notifications.
struct Clicks(async_channel::Receiver<About>);

impl Hash for Clicks {
    fn hash<H: Hasher>(&self, state: &mut H) {
        "terminalrooster-notification-clicks".hash(state);
    }
}

impl App {
    pub fn new(
        core: Core,
        askpass: Option<async_channel::Receiver<termroost_core::askpass::Prompt>>,
    ) -> (App, Task<Message>) {
        let prefs = Prefs::load(&core);
        let themes = ThemeStore::load(&core);
        let keymap = Arc::new(Keymap::new(&prefs.shortcuts));
        let notes = Notes::of(&core.state().notes);
        let mut app = App {
            core,
            grids: HashMap::new(),
            prefs,
            prefs_dirty: false,
            layout_dirty: HashSet::new(),
            rename: None,
            project_search: String::new(),
            list_menu: None,
            recent_menu: None,
            dialog: None,
            asks: Asks::default(),
            askpass,
            new_task: String::new(),
            task_edit: None,
            all_tasks: AllTasks::default(),
            files: FilesState::default(),
            searches: Searches::default(),
            editors: HashMap::new(),
            playback: None,
            media_workers: Default::default(),
            strip_menu: None,
            editor_popup: None,
            lsp: crate::editor::Lsp::default(),
            finder: crate::editor::Finder::default(),
            held: keyboard::Modifiers::default(),
            line_menu: None,
            log_menu: None,
            go_to: HashMap::new(),
            shown_before: HashMap::new(),
            finding_editors: HashMap::new(),
            agent_checks: HashMap::new(),
            agents_asked: 0,
            usages: HashMap::new(),
            usages_files: 0,
            nvim_setup_now: false,
            next_doc: 0,
            next_version: 0,
            open_files_dirty: false,
            disk_polling: false,
            notes,
            runs: Default::default(),
            dictating: None,
            dictation_runs: 0,
            microphones: None,
            activity: HashSet::new(),
            busy: HashMap::new(),
            error: None,
            notice: None,
            git: HashMap::new(),
            git_polling: false,
            gone: HashSet::new(),
            removals: Vec::new(),
            looking_over: Vec::new(),
            branch_deletes: Vec::new(),
            branch_reads: 0,
            git_logs: HashMap::new(),
            sources: Default::default(),
            git_run: None,
            log_reads: HashSet::new(),
            ahead_queue: VecDeque::new(),
            reading_ahead: None,
            standings: Standings::default(),
            meter: Meter::default(),
            themes,
            themes_dirty: false,
            settings: None,
            shells: Vec::new(),
            ssh_hosts: Vec::new(),
            bash_install: InstallState::Idle,
            nvim_install: InstallState::Idle,
            nvim_themes_install: InstallState::Idle,
            nvim_install_kind: bundled_nvim::Install::EditorAndPlugin,
            languages: Languages::default(),
            system_mode: iced::theme::Mode::None,
            ui_theme: ThemeDef::dark().iced_theme(),
            codex_hook: termroost_core::CodexHookStatus::default(),
            keymap,
            shortcut_edit: ShortcutEdit::default(),
            keyboard_focus: KeyboardFocus::default(),
            last_typed: LastTyped::default(),
            task_drag: None,
            notices: HashMap::new(),
            toasts: Vec::new(),
            inbox: Inbox::default(),
            window_focused: true,
            window_id: None,
            attended: None,
            clicks: async_channel::unbounded(),
            mcp: None,
            mcp_error: None,
            mcp_exe: None,
            mcp_runs: 0,
            mcp_opening: Vec::new(),
            opened_from: HashMap::new(),
            closing: false,
        };
        notify::init(app.core.data_dir());
        app.apply_theme();
        app.ensure_active_grid();
        app.nvim_setup_now = app.nvim_setup_on();
        App::remove_usages_files();
        app.restore_open_files();
        app.codex_hook = app.core.codex_hook_status();
        app.start_mcp();
        if app.codex_hook.codex_found && app.codex_hook.installed_in.is_none() && !app.prefs.codex_hook_asked {
            app.dialog = Some(Dialog::CodexHook);
        }
        let renamed = app.core.renamed();
        if renamed.moved_from.is_some() || renamed.codex_hook_updated {
            app.dialog = Some(Dialog::Renamed(renamed.clone()));
        }
        // A file shown before the restart is read again (or its editor started).
        let revived = app.revive_shown();
        app.sync_attention();
        let task = Task::batch([
            revived,
            if bundled_nvim::needs_git_plugin() {
                Task::done(Message::InstallNvim(bundled_nvim::Install::PluginOnly))
            } else {
                Task::none()
            },
            app.focus_active(),
            iced::system::theme().map(Message::SystemTheme),
            detect_shells(),
            app.read_git(),
            window::latest().map(Message::WindowFound),
        ]);
        (app, task)
    }

    pub fn theme(&self) -> iced::Theme {
        self.ui_theme.clone()
    }

    pub(crate) fn system_is_dark(&self) -> bool {
        self.system_mode != iced::theme::Mode::Light
    }

    /// The interface theme currently applied.
    pub(crate) fn active_theme(&self) -> ThemeDef {
        let name = if !self.prefs.follow_system {
            &self.prefs.theme
        } else if self.system_is_dark() {
            &self.prefs.dark_theme
        } else {
            &self.prefs.light_theme
        };
        self.themes.find(name).cloned().unwrap_or_else(|| {
            if self.prefs.follow_system && !self.system_is_dark() { ThemeDef::light() } else { ThemeDef::dark() }
        })
    }

    /// The theme the terminal colors come from.
    pub(crate) fn terminal_theme(&self) -> ThemeDef {
        self.prefs
            .terminal_theme
            .as_deref()
            .and_then(|n| self.themes.find(n))
            .cloned()
            .unwrap_or_else(|| self.active_theme())
    }

    /// Applies the active theme to the interface and to every terminal.
    fn apply_theme(&mut self) {
        let def = self.active_theme();
        let term = self.terminal_theme();
        tracing::debug!(theme = %def.name, terminal = %term.name, "applying theme");
        self.ui_theme = def.iced_theme();
        self.core.set_palette(term.palette());
        self.sync_nvim_setup();
    }

    pub fn title(&self) -> String {
        use crate::DISPLAY_NAME as NAME;
        let s = self.core.state();
        match (s.selected_project.and_then(|p| s.project(p)), s.active_tab()) {
            (Some(p), Some(t)) => format!("{} · {} — {NAME}", t.title, p.name),
            (Some(p), None) => format!("{} — {NAME}", p.name),
            _ => NAME.to_owned(),
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            Subscription::run_with(Events(self.core.events()), |e| e.0.clone()).map(Message::Core),
            Subscription::run_with(Clicks(self.clicks.1.clone()), |c| c.0.clone()).map(Message::ShowNotified),
            keyboard::listen().map(Message::Key),
            iced::system::theme_changes().map(Message::SystemTheme),
            iced::event::listen_with(window_event),
            iced::time::every(GIT_POLL).map(|_| Message::GitPoll),
        ];
        if self.meter_shows() {
            subs.push(iced::time::every(meter::POLL).map(|_| Message::Meter(MeterMsg::Poll)));
        }
        if self.playback.as_ref().is_some_and(|p| p.started()) {
            subs.push(iced::time::every(Duration::from_millis(33)).map(|_| Message::Editor(EditorMsg::MediaTick)));
        }
        if let Some(prompts) = &self.askpass {
            subs.push(Subscription::run_with(Prompts(prompts.clone()), |p| p.0.clone()).map(Message::AskPass));
        }
        if let Some(mcp) = &self.mcp {
            subs.push(Subscription::run_with(mcp.calls(), |c| c.0.clone()).map(|c| Message::Mcp(McpMsg::Call(c))));
        }
        if self.files_shown() {
            subs.push(
                Subscription::run_with(self.files.watch.changes(), |c| c.0.clone())
                    .map(|c| Message::Files(FilesMsg::Changed(c))),
            );
            // Folders that can't be watched are read now and then instead.
            if self.window_focused && self.files.watch.needs_poll() {
                subs.push(iced::time::every(crate::files::POLL).map(|_| Message::Files(FilesMsg::Poll)));
            }
        }
        // Agents change open files: look at them now and then, and when coming back to the window.
        if self.has_files_to_check() && self.window_focused {
            subs.push(iced::time::every(crate::files::POLL).map(|_| Message::Editor(EditorMsg::DiskPoll)));
        }
        if let Some(queued) = self.completion_timer() {
            subs.push(
                iced::time::every(Duration::from_millis(100))
                    .with(queued)
                    .map(|((id, version), _)| Message::Editor(EditorMsg::CompleteAfterTyping(id, version))),
            );
        }
        if self.lsp.hub.is_running() {
            subs.push(
                // As many at once as have come: the map asks thousands of things.
                Subscription::run_with(Servers(self.lsp.hub.incoming()), |s| s.0.clone().ready_chunks(256))
                    .map(|m| Message::Editor(EditorMsg::Server(m))),
            );
            // Servers no file needs any more are ended after a while.
            subs.push(iced::time::every(Duration::from_secs(30)).map(|_| Message::Editor(EditorMsg::ServersTick)));
        }
        if self.map_waits() {
            subs.push(iced::time::every(crate::code_map::TICK).map(|_| Message::Map(MapMsg::Tick)));
        }
        // A server hears of what is typed once typing pauses.
        if self.lsp_stale() {
            subs.push(iced::time::every(Duration::from_millis(300)).map(|_| Message::Editor(EditorMsg::SyncServers)));
        }
        if self.task_drag.is_some() {
            // Only while a task is held, so moving the mouse doesn't redraw the app otherwise.
            // A drop on a session arrives from that widget before this end does.
            subs.push(iced::event::listen_with(|event, _status, _id| match event {
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                    Some(Message::TaskDragMove(position))
                }
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left))
                | iced::Event::Window(window::Event::Unfocused) => Some(Message::TaskDragEnd),
                _ => None,
            }));
        }
        if !self.layout_dirty.is_empty()
            || self.prefs_dirty
            || self.themes_dirty
            || self.open_files_dirty
            || self.notes.unsaved()
            || !self.toasts.is_empty()
            // A question is taken down when what asked it is gone.
            || self.asks.open()
        {
            subs.push(iced::time::every(Duration::from_millis(500)).map(|_| Message::Tick));
        }
        Subscription::batch(subs)
    }

    pub(crate) fn dispatch(&mut self, cmd: Command) -> Option<Outcome> {
        match self.core.dispatch(cmd) {
            Ok(o) => Some(o),
            Err(e) => {
                tracing::warn!(error = %e, "command failed");
                self.error = Some(e.to_string());
                None
            }
        }
    }

    pub(crate) fn active_tab_id(&self) -> Option<TabId> {
        self.core.state().active_tab().map(|t| t.id)
    }

    /// The session a task dropped on `target` gets linked to.
    pub(crate) fn drop_tab(&self, target: DropTarget) -> Option<TabId> {
        match target {
            DropTarget::Session(tab) => Some(tab),
            DropTarget::Terminals => self.active_tab_id(),
        }
    }

    /// Whether a task is being dragged and is over `target`.
    pub(crate) fn is_drop_target(&self, target: DropTarget) -> bool {
        self.task_drag.is_some_and(|d| d.moving && d.over == Some(target))
    }

    fn ensure_active_grid(&mut self) {
        if let Some(tab) = self.core.state().active_tab() {
            self.grids.entry(tab.id).or_insert_with(|| layout_conv::grid_state(&tab.layout));
        }
    }

    fn rebuild_grid(&mut self, tab: TabId) {
        if let Some(t) = self.core.state().tab(tab) {
            self.grids.insert(tab, layout_conv::grid_state(&t.layout));
        }
    }

    /// Git status of a tab's working directory, from the last background read.
    pub(crate) fn git_of(&self, tab: &termroost_core::Tab) -> Option<&git::Status> {
        self.git.get(&self.tab_place(tab))?.as_ref()
    }

    /// A tab's working directory, with the host it is on.
    pub(crate) fn tab_place(&self, tab: &termroost_core::Tab) -> Place {
        let s = self.core.state();
        (s.project(tab.project).and_then(|p| p.host.clone()), s.tab_working_dir(tab))
    }

    /// The sessions whose git is followed: the selected project's, then the
    /// one each other project shows, which comes on screen with its project.
    pub(crate) fn followed_tabs(&self) -> impl Iterator<Item = &termroost_core::Tab> {
        let s = self.core.state();
        let selected = s.selected_project;
        let own = s.tabs.iter().filter(move |t| Some(t.project) == selected);
        let shown = s.projects.iter().filter(move |p| Some(p.id) != selected).filter_map(|p| s.tab(p.active_tab?));
        own.chain(shown)
    }

    /// Reads the git status of the sessions followed (see `followed_tabs`) on
    /// a thread (directories may be on a slow network drive, or another
    /// computer), and looks whether the folders of all sessions still exist.
    /// A remote host is only asked while connected: what it said last stays.
    pub(crate) fn read_git(&self) -> Task<Message> {
        let s = self.core.state();
        let sorted = |mut dirs: Vec<Place>| {
            dirs.sort();
            dirs.dedup();
            dirs
        };
        let connected =
            |place: &Place| place.0.as_deref().is_none_or(|h| self.core.remote_status(h) == RemoteStatus::Connected);
        let dirs = sorted(self.followed_tabs().map(|t| self.tab_place(t)).filter(connected).collect());
        let all = sorted(s.tabs.iter().map(|t| self.tab_place(t)).collect());
        let machines: HashMap<Option<String>, termroost_core::Machine> =
            all.iter().map(|(host, _)| (host.clone(), self.core.machine(host.as_deref()))).collect();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let statuses = dirs
                .into_iter()
                .map(|place| {
                    let status = machines.get(&place.0).and_then(|m| m.git_status(&place.1));
                    (place, status)
                })
                .collect();
            // Each computer's at once; one that can't be asked now has none gone.
            let mut gone = Vec::new();
            for (host, machine) in &machines {
                let dirs: Vec<PathBuf> = all.iter().filter(|(h, _)| h == host).map(|(_, d)| d.clone()).collect();
                if let Some(are) = machine.are_dirs(&dirs) {
                    gone.extend(dirs.into_iter().zip(are).filter(|(_, is)| !is).map(|(d, _)| (host.clone(), d)));
                }
            }
            let _ = tx.send_blocking((statuses, gone));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_default() }, |(statuses, gone)| Message::GitStatus {
            statuses,
            gone,
        })
    }

    /// Moves keyboard focus to the focused terminal of the visible tab, or to
    /// the file shown in place of its terminals.
    pub(crate) fn focus_active(&self) -> Task<Message> {
        if self.dialog.is_some() || self.asks.open() || self.rename.is_some() || self.task_edit.is_some() {
            return Task::none();
        }
        if let Some(focus) = self.focus_doc() {
            return focus;
        }
        match self.core.state().active_tab().and_then(|t| t.focused_pane) {
            Some(p) => operation::focus(terminal_view::widget_id(p)),
            None => Task::none(),
        }
    }

    pub(crate) fn mark_prefs(&mut self) {
        self.prefs_dirty = true;
    }

    pub(crate) fn flush_pending(&mut self) {
        for tab in std::mem::take(&mut self.layout_dirty) {
            if let Some(layout) = self.grids.get(&tab).and_then(layout_conv::layout_of) {
                self.dispatch(Command::SetLayout { tab, layout });
            }
        }
        if self.prefs_dirty {
            self.prefs_dirty = false;
            let value = serde_json::to_string(&self.prefs).expect("prefs serialize");
            self.dispatch(Command::SetGuiValue { key: PREFS_KEY.into(), value });
        }
        if self.themes_dirty {
            self.themes_dirty = false;
            let value = self.themes.to_json();
            self.dispatch(Command::SetGuiValue { key: themes::THEMES_KEY.into(), value });
        }
        if let Some(value) = self.take_open_files_value() {
            self.dispatch(Command::SetGuiValue { key: App::OPEN_FILES_KEY.into(), value });
        }
        for (note, text) in self.notes.take_unsaved() {
            self.dispatch(Command::SetNoteText { note, text });
        }
    }

    /// Where the keyboard goes once a rename ends: back to the note's text
    /// for a note, else to the terminal.
    fn after_rename(&self, target: RenameTarget) -> Task<Message> {
        match target {
            RenameTarget::Note(_) => self.focus_note(),
            _ => self.focus_active(),
        }
    }

    pub(crate) fn after_select(&mut self) -> Task<Message> {
        if let Some(tab) = self.active_tab_id() {
            self.activity.remove(&tab);
        }
        // A rename whose box left the screen with its project (a new project
        // was made, or the shown one deleted) would hold on to the keyboard.
        let s = self.core.state();
        let shown = |project: Option<ProjectId>| project.is_some() && project == s.selected_project;
        let rename_shown = self.rename.as_ref().is_none_or(|r| match r.target {
            RenameTarget::Project(p) => s.project(p).is_some(),
            RenameTarget::Group(g) => s.group(g).is_some(),
            RenameTarget::Tab(t) => shown(s.tab(t).map(|t| t.project)),
            RenameTarget::Note(n) => shown(s.note(n).map(|n| n.project)),
        });
        if !rename_shown {
            self.rename = None;
        }
        self.ensure_active_grid();
        // The log kept for the session shows at once; this checks it.
        Task::batch([self.focus_active(), self.read_git(), self.refresh_log(), self.refresh_files()])
    }

    fn grid_pane(&self, pane: pane_grid::Pane) -> Option<(TabId, PaneId)> {
        let tab = self.active_tab_id()?;
        let id = *self.grids.get(&tab)?.get(pane)?;
        Some((tab, id))
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle(message);
        if self.closing {
            return task;
        }
        let revived = self.revive_shown();
        self.sync_playback();
        self.tell_opened();
        // Whatever closed a terminal or a session, or started removing a
        // worktree, takes along what was about it.
        self.drop_orphaned_dictation();
        self.drop_hidden_task_edit();
        let rename_dropped = self.drop_hidden_recent();
        let refocus = if self.drop_orphaned_dialog() || rename_dropped { self.focus_active() } else { Task::none() };
        // Whatever took the search dialog's place closed it: it doesn't come
        // back still asking what it asked.
        if !matches!(self.dialog, Some(Dialog::Search)) {
            self.searches.closed();
        }
        // A shortcut or git can open these with the bell's list open: settings
        // hide the bell, and the list would float over a dialog or git's question.
        if self.settings.is_some() || self.dialog.is_some() || self.asks.open() {
            self.close_inbox();
            self.list_menu = None;
            self.recent_menu = None;
        }
        self.sync_attention();
        crate::badge::show(self.inbox.unread());
        // The Run tab lists what the folder on screen has to run.
        let listed = self.follow_run_place();
        let task = Task::batch([task, revived, refocus, listed]);
        // Lets go of the folders when the Files tab is hidden, and watches
        // another session's when it comes on screen.
        self.watch_files();
        match self.ensure_files_root() {
            Some(read) => Task::batch([task, read]),
            None => task,
        }
    }

    /// Closes a dialog about something that is gone: a terminal or session
    /// closed meanwhile (an agent can close one under it), or the worktree a
    /// Git tab question is about, once git is removing it. Says whether it
    /// did.
    fn drop_orphaned_dialog(&mut self) -> bool {
        let s = self.core.state();
        let gone = |tab: TabId| s.tab(tab).is_none();
        let removing = |repo: &git::Repo| self.removal(&repo.worktree).is_some_and(|r| r.failed.is_none());
        let orphaned = match &self.dialog {
            Some(Dialog::ConfirmDeleteTab(tab)) => gone(*tab),
            Some(Dialog::CloseSessions { project, .. }) => s.tabs_of(*project).next().is_none(),
            Some(Dialog::Pane { pane, .. } | Dialog::InstallAgent { pane, .. } | Dialog::DictationModel { pane }) => {
                s.pane(*pane).is_none()
            }
            Some(Dialog::Worktree(f)) => gone(f.tab),
            // The session it was opened from isn't needed.
            Some(Dialog::Mythos(f)) => s.project(f.project).is_none(),
            Some(Dialog::RemoveWorktree(f)) => gone(f.tab),
            Some(Dialog::Branches(f)) => gone(f.tab),
            Some(Dialog::ConfirmRevert(q)) => removing(&q.repo),
            Some(Dialog::ConfirmDropStash(q)) => removing(&q.repo),
            Some(Dialog::ConfirmLeave(q)) => removing(&q.repo),
            // The folder it searches is no longer the one on screen.
            Some(Dialog::Search) => self.searches.root() != self.files_root().as_deref(),
            _ => false,
        };
        if orphaned {
            self.dialog = None;
            self.searches.closed();
        }
        orphaned
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        if self.closing {
            return Task::none();
        }
        // Key events are never logged: they can carry what the user types.
        // Nor are editor actions, folder listings and the files that
        // changed: what is in people's files, and what they are called.
        let quiet = match &message {
            Message::Core(_)
            | Message::Tick
            | Message::Key(_)
            | Message::Modifiers(_)
            | Message::AskPassInput(_)
            | Message::TaskEditAction(_)
            | Message::Standings(_)
            | Message::Meter(MeterMsg::Poll | MeterMsg::Read { .. })
            | Message::Files(
                FilesMsg::Listed { .. } | FilesMsg::Changed(_) | FilesMsg::NewFileName(_) | FilesMsg::RenameName(_),
            ) => true,
            Message::Editor(msg) => !msg.loggable(),
            Message::Notes(msg) => !msg.loggable(),
            Message::Runs(msg) => !msg.loggable(),
            Message::Dictation(msg) => !msg.loggable(),
            Message::GitView(msg) => !msg.loggable(),
            Message::Map(msg) => !msg.loggable(),
            Message::AllTasks(msg) => !msg.loggable(),
            Message::Usages(msg) => !msg.loggable(),
            Message::Search(msg) => !msg.loggable(),
            Message::Mythos(msg) => !msg.loggable(),
            _ => false,
        };
        if !quiet {
            tracing::trace!(?message, "update");
        }
        match message {
            Message::Core(ev) => {
                self.core.apply_event(&ev);
                // A terminal editor quit: its file closes.
                if let Event::ProcessExited { pane, code } = ev
                    && let Some(task) = self.editor_exited(pane, code)
                {
                    return task;
                }
                match ev {
                    Event::TerminalDirty(pane) | Event::Bell(pane) => {
                        let tab = self.core.state().pane(pane).map(|p| p.tab);
                        if let Some(tab) = tab.filter(|t| Some(*t) != self.active_tab_id()) {
                            self.activity.insert(tab);
                        }
                    }
                    Event::ActivityChanged(pane) => {
                        match self.core.terminal(pane).map(|h| h.activity()).filter(|a| !a.is_idle()) {
                            Some(activity) => self.busy.insert(pane, activity),
                            None => self.busy.remove(&pane),
                        };
                    }
                    Event::ClipboardStore(text) => return iced::clipboard::write(text),
                    Event::Remote { host, status } => {
                        let copying = format!("Copying Terminal Rooster's helper to {host}…");
                        match status {
                            RemoteStatus::Copying => self.notice = Some(copying),
                            _ if self.notice.as_ref() == Some(&copying) => self.notice = None,
                            _ => {}
                        }
                        if status == RemoteStatus::Connected {
                            // What the host's sessions stand at in git, now that it can be asked.
                            return self.read_git();
                        }
                    }
                    Event::UsagesListed(pane) => return self.usages_listed(pane),
                    // It goes on by itself when its sub-agents report back.
                    Event::Alert { alert: Alert::Agent { event: AgentEvent::WaitingOnSubagents, .. }, .. }
                        if !self.prefs.notify_subagent_waits => {}
                    Event::Alert { pane, alert } => return self.on_notice(pane, Notice::from_alert(&alert)),
                    // A command's run says it failed, by the command's name.
                    Event::ProcessExited { pane, code: Some(code) } if code != 0 => {
                        return match self.run_failed(pane, code) {
                            Some(Some(headline)) => self.on_notice(pane, Notice::run_failed(headline, code)),
                            Some(None) => Task::none(),
                            None => self.on_notice(pane, Notice::shell_exited(code)),
                        };
                    }
                    _ => {}
                }
            }
            Message::Tick => {
                self.flush_pending();
                self.toasts.retain(|t| t.shown.elapsed() < notify::TOAST_LIFETIME);
                return self.drop_withdrawn_asks();
            }
            Message::WindowFocus(id, focused) => {
                self.window_id = Some(id);
                self.window_focused = focused;
                if focused {
                    let changes = self.poll_changes();
                    // In case the system lost track of a change (its queue can overflow).
                    let files = self.refresh_files();
                    // launch.json may have changed meanwhile.
                    let launch = self.read_launch_json(true);
                    let listed = self.list_choices(false);
                    let disk = self.update(Message::Editor(EditorMsg::DiskPoll));
                    return Task::batch([disk, changes, files, launch, listed]);
                }
                // An open list reads what comes in: not while the user is elsewhere.
                self.close_inbox();
            }
            Message::WindowFound(id) => {
                self.window_id = self.window_id.or(id);
                // macOS has started up by now: the icon in the Dock.
                crate::dock_icon::show();
                // For where files from other apps are dropped (see `drag_pointer`),
                // and the count on its taskbar button (see `badge`).
                if let Some(id) = self.window_id {
                    return window::raw_id::<Message>(id).map(Message::WindowRawId);
                }
            }
            Message::WindowRawId(raw) => {
                crate::drag_pointer::set_window(raw);
                crate::badge::set_window(raw);
            }
            Message::ShowNotified(About::Pane(pane)) => return self.show_pane(pane),
            Message::ShowNotified(About::Task { project, task }) => return self.show_task(project, task),
            Message::DismissToast(entry) => {
                self.inbox.seen(entry);
                self.toasts.retain(|t| t.entry != entry);
            }
            Message::ToggleInbox => self.inbox.set_open(!self.inbox.is_open()),
            Message::CloseInbox => self.inbox.set_open(false),
            Message::ClearInbox => self.inbox.clear(),
            Message::NotifyLevel(category, level) => {
                match category {
                    Category::Error => self.prefs.notify_errors = level,
                    Category::Agent => self.prefs.notify_agents = level,
                }
                if level == Level::Off {
                    for n in self.notices.values_mut() {
                        match category {
                            Category::Error => n.error = None,
                            Category::Agent => n.agent = None,
                        }
                    }
                    self.toasts.retain(|t| t.notice.category != category);
                    self.inbox.retain(|e| e.notice.category != category);
                }
                self.mark_prefs();
            }
            Message::NotifySubagentWaits(on) => {
                self.prefs.notify_subagent_waits = on;
                self.mark_prefs();
            }
            Message::ToastPosition(at) => {
                self.prefs.toast_position = at;
                self.mark_prefs();
            }
            Message::ShellIntegration(on) => {
                self.dispatch(Command::SetShellIntegration(on));
            }
            Message::ConfirmQuitPref(on) => {
                self.prefs.confirm_quit = on;
                self.mark_prefs();
            }
            Message::DialogDontAsk(v) => {
                if let Some(Dialog::ConfirmQuit { dont_ask, .. }) = &mut self.dialog {
                    *dont_ask = v;
                }
            }
            Message::TestNotification => {
                let pane = self.core.state().active_tab().and_then(|t| t.focused_pane).unwrap_or(PaneId(0));
                notify::desktop(
                    crate::DISPLAY_NAME.into(),
                    "Desktop notifications work. Clicking one brings its terminal into view.".into(),
                    About::Pane(pane),
                    self.clicks.0.clone(),
                );
            }
            Message::WindowMoved(p) => {
                let w = self.prefs.window.get_or_insert_with(Default::default);
                w.x = Some(p.x);
                w.y = Some(p.y);
                self.mark_prefs();
            }
            Message::WindowResized(s) => {
                let w = self.prefs.window.get_or_insert_with(Default::default);
                w.width = s.width;
                w.height = s.height;
                self.mark_prefs();
            }
            Message::CloseRequested => {
                if matches!(self.dialog, Some(Dialog::ConfirmQuit { .. })) {
                    return Task::none();
                }
                // Unsaved files, and worktrees or branches being removed, are
                // always asked about; running programs as the user chose.
                let unsaved = self.unsaved_files();
                let removing = !self.removing_worktrees().is_empty() || !self.branch_deletes.is_empty();
                let running = if self.prefs.confirm_quit {
                    // Terminals under helpers go on running.
                    let s = self.core.state();
                    let stops = |t: &RunningTerminal| {
                        let remote = self.core.terminal(t.pane).is_some_and(|h| h.remote().is_some());
                        (self.core.host_command().is_none() && !remote)
                            || !s.pane(t.pane).is_some_and(|p| p.keep_running)
                    };
                    self.running_terminals().into_iter().filter(stops).chain(self.running_editors(|_| true)).collect()
                } else {
                    Vec::new()
                };
                if !running.is_empty() || !unsaved.is_empty() || removing {
                    self.rename = None;
                    self.dialog = Some(Dialog::ConfirmQuit { running, unsaved, dont_ask: false });
                    return Task::none();
                }
                return self.quit();
            }
            Message::Escape => {
                if self.asks.open() {
                    return self.answer_ask(false);
                }
                if self.task_drag.take().is_some()
                    || self.close_inbox()
                    || self.list_menu.take().is_some()
                    || self.recent_menu.take().is_some()
                    || self.runs.menu.take().is_some()
                    || self.close_files_menu()
                    || self.close_strip_menu()
                    || self.close_line_menu()
                    || self.close_log_menu()
                {
                    return Task::none();
                }
                // What floats over a file's text; the box of a new name had
                // the keyboard, which goes back to the text.
                if self.close_editor_popup() {
                    return self.focus_active();
                }
                // Then the find box over it, and the same for its keyboard.
                if self.dialog.is_none() && self.close_find() {
                    return self.focus_active();
                }
                if matches!(self.dialog, Some(Dialog::CodexTrust(_))) {
                    return Task::none();
                }
                // A remote's URL being changed: stop changing it, not the dialog.
                if let Some(Dialog::Remotes(f)) = &self.dialog
                    && f.editing.is_some()
                {
                    return self.update(Message::Remotes(RemotesMsg::CancelEdit));
                }
                // A note being renamed in the notes popup: stop renaming, not the popup.
                if matches!(self.dialog, Some(Dialog::Notes)) && self.rename.is_some() {
                    return self.update(Message::RenameCancel);
                }
                // The same for a task being changed among every project's.
                if matches!(self.dialog, Some(Dialog::AllTasks)) && self.task_edit.is_some() {
                    return self.update(Message::TaskEditCancel);
                }
                // The search dialog asking before replacing everything: not that, then.
                if matches!(self.dialog, Some(Dialog::Search)) && self.searches.stop_asking() {
                    return Task::none();
                }
                // A shortcut being recorded: its keys are no longer waited
                // for, and what it is recorded in stays open.
                if self.shortcut_edit.recording.take().is_some() {
                    return Task::none();
                }
                if self.dialog.is_some() {
                    return self.update(Message::DialogCancel);
                }
                if let Some(st) = &mut self.settings
                    && st.picker.take().is_some()
                {
                    return Task::none();
                }
                if self.settings.is_some() {
                    return self.update(Message::CloseSettings);
                }
                if self.rename.is_some() {
                    return self.update(Message::RenameCancel);
                }
                if self.task_edit.is_some() {
                    return self.update(Message::TaskEditCancel);
                }
                if self.cancel_naming() {
                    return self.focus_active();
                }
                self.map_escape();
            }
            Message::Enter => {
                // A question's field submits itself; Enter must not also
                // confirm a dialog under it. A yes is clicked, not typed.
                if self.asks.open() {
                    return Task::none();
                }
                // Dialogs with text fields submit through the fields themselves.
                if matches!(
                    self.dialog,
                    Some(
                        Dialog::ConfirmDeleteProject(_)
                            | Dialog::ConfirmDeleteGroup(_)
                            | Dialog::ConfirmDeleteTab(_)
                            | Dialog::CloseSessions { .. }
                            | Dialog::ConfirmArchive { .. }
                            | Dialog::ConfirmDeleteArchived(_)
                            | Dialog::ConfirmQuit { .. }
                            | Dialog::CloseFiles { .. }
                            // Deleting for good is clicked, not typed: Enter may
                            // still be down from the question before.
                            | Dialog::DeleteFile { refused: None, .. }
                            | Dialog::CloseAllNotes { .. }
                            | Dialog::ConfirmRevert(_)
                            | Dialog::ConfirmDropStash(_)
                            | Dialog::ConfirmLeave(_)
                    )
                ) {
                    return self.submit_dialog();
                }
                // In the search dialog Enter opens the selected match.
                if matches!(self.dialog, Some(Dialog::Search)) {
                    return self.update_search(SearchMsg::Enter);
                }
            }
            Message::TabKey { shift } => {
                // Moving on would reach the fields of a dialog under the question.
                if self.asks.open() {
                    return self.focus_ask();
                }
                // In the notes popup Tab is typed into the note.
                if self.dialog.is_some() && !matches!(self.dialog, Some(Dialog::CodexTrust(_) | Dialog::Notes)) {
                    return if shift { operation::focus_previous() } else { operation::focus_next() };
                }
            }
            Message::Key(keyboard::Event::KeyPressed { key, physical_key, modifiers, .. }) => {
                if let Some(action) = self.shortcut_edit.recording {
                    // A lone modifier or Escape isn't a shortcut: keep waiting.
                    if let Some(combo) = Combo::from_event(&key, physical_key, modifiers) {
                        self.record_shortcut(action, combo);
                    }
                    return Task::none();
                }
                // The arrow keys move through what the search dialog lists,
                // also from its fields (which leave these keys alone).
                if matches!(self.dialog, Some(Dialog::Search))
                    && !self.asks.open()
                    && let Some(step) = search::step_of(&key, modifiers)
                {
                    return self.update_search(SearchMsg::Move(step));
                }
                // The editor's keys for finding work from its find box too.
                if let Some(task) = self.find_key(&key, physical_key, modifiers) {
                    return task;
                }
                // And they find things on the code map.
                if let Some(task) = self.map_key(&key, physical_key, modifiers) {
                    return task;
                }
                // Copying from a commit.
                if let Some(task) = self.commit_key(&key, physical_key, modifiers) {
                    return task;
                }
                if let Some(action) = self.keymap.action(&key, physical_key, modifiers)
                    && !action.in_terminal()
                {
                    return self.update(Message::Shortcut(action));
                }
            }
            Message::Key(_) => {}
            Message::Modifiers(held) => self.held = held,
            Message::BackButton { forward } => return self.back_button(forward),
            Message::Shortcut(sc) => return self.shortcut(sc),

            Message::ConnectHost(host) => self.core.connect(&host),
            Message::SelectProject(p) => {
                self.rename = None;
                self.dispatch(Command::SelectProject(p));
                return self.after_select();
            }
            Message::SelectTab(t) => {
                if self.rename.as_ref().is_some_and(|r| r.target != RenameTarget::Tab(t)) {
                    self.rename = None;
                }
                self.dispatch(Command::SelectTab(t));
                return self.after_select();
            }
            Message::NewTab => {
                if let Some(project) = self.core.state().selected_project {
                    self.dispatch(Command::CreateTab { project, title: None, working_dir: None });
                    return self.after_select();
                }
            }
            Message::ArrangeProjects(cmd) => {
                // A new group gets its name right away.
                if let Some(Outcome::Group(group)) = self.dispatch(cmd) {
                    return self.update(Message::StartRename(RenameTarget::Group(group)));
                }
            }
            Message::ToggleGroup(group) => {
                if let Some(g) = self.core.state().group(group) {
                    let collapsed = !g.collapsed;
                    self.dispatch(Command::SetGroupCollapsed { group, collapsed });
                }
            }
            Message::GroupDoubleClicked(group) => {
                // While searching, clicks don't open or close groups.
                if !self.searching_projects() {
                    let _ = self.update(Message::ToggleGroup(group));
                }
                return self.update(Message::StartRename(RenameTarget::Group(group)));
            }
            Message::ListMenu(menu) => {
                // The ⋯ button that opened it closes it.
                let again = menu.is_some_and(|m| !m.at_pointer) && menu == self.list_menu;
                self.list_menu = if again { None } else { menu };
                if self.list_menu.is_some() {
                    self.recent_menu = None;
                }
            }
            Message::Archive(msg) => return self.update_archive(msg),
            Message::MoveTab(tab, to_index) => {
                self.dispatch(Command::MoveTab { tab, to_index });
            }
            Message::ProjectSearch(query) => self.project_search = query,
            Message::ProjectSearchSubmit => {
                // Done searching: the whole list comes back, with the project selected.
                let first = self.listed_projects().next().map(|p| p.id);
                if let Some(first) = first {
                    self.project_search.clear();
                    return self.update(Message::SelectProject(first));
                }
            }
            Message::ProjectSearchClear => {
                self.project_search.clear();
                return operation::focus(PROJECT_SEARCH);
            }
            Message::ProjectSearchEscape => {
                self.project_search.clear();
                return self.focus_active();
            }

            Message::NewProject => {
                self.ssh_hosts = self.known_ssh_hosts();
                self.dialog = Some(Dialog::Project {
                    editing: None,
                    name: String::new(),
                    dir: String::new(),
                    shell: String::new(),
                    host: String::new(),
                    checking: false,
                    error: None,
                });
                return operation::focus(DIALOG_FIRST_INPUT);
            }
            Message::EditProject(id) => {
                if let Some(p) = self.core.state().project(id) {
                    self.dialog = Some(Dialog::Project {
                        editing: Some(id),
                        name: p.name.clone(),
                        dir: p.working_dir.display().to_string(),
                        shell: p.shell.clone().unwrap_or_default(),
                        host: p.host.clone().unwrap_or_default(),
                        checking: false,
                        error: None,
                    });
                    return operation::focus(DIALOG_FIRST_INPUT);
                }
            }
            Message::OpenSettings => {
                self.rename = None;
                self.task_edit = None;
                let shell_input = self.core.state().settings.default_shell.clone().unwrap_or_default();
                let editor_found = shell::find_terminal_editor().map(|e| e.program);
                let path = std::env::var_os("PATH").unwrap_or_default();
                let nvim_on_path = shell::find_program("nvim", &path);
                let nvim_setup = self.nvim_setup_on();
                self.nvim_setup_now = nvim_setup;
                self.settings = Some(SettingsState {
                    shell_input,
                    editor_found,
                    nvim_on_path,
                    nvim_setup,
                    ..SettingsState::default()
                });
                self.codex_hook = self.core.codex_hook_status();
                // Pick up shells, editor apps, Node or .NET installed since the
                // last look, and the microphones plugged in.
                return Task::batch([
                    detect_shells(),
                    detect_editor_apps(),
                    self.detect_languages(),
                    crate::dictation::find_microphones(),
                ]);
            }
            Message::AddCodexHook => {
                self.prefs.codex_hook_asked = true;
                self.mark_prefs();
                let added = self.core.install_codex_hook();
                self.codex_hook = self.core.codex_hook_status();
                match added {
                    Ok(_) => return self.update(Message::TrustCodexHook),
                    Err(e) => self.error = Some(format!("Could not add the Codex hook: {e}")),
                }
            }
            Message::TrustCodexHook => {
                let s = self.core.state();
                let cwd = s
                    .selected_project
                    .and_then(|p| s.project(p))
                    .filter(|p| p.host.is_none())
                    .map(|p| p.working_dir.clone())
                    .filter(|d| d.is_dir())
                    .or_else(|| directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()))
                    .unwrap_or_default();
                let handle = self.core.open_scratch_terminal(&cwd, Some("codex"));
                let focus = operation::focus(terminal_view::widget_id(handle.pane()));
                self.dialog = Some(Dialog::CodexTrust(handle));
                return focus;
            }
            Message::ShellsDetected(list) => self.shells = list,
            Message::EditorAppsFound(apps) => {
                if let Some(st) = &mut self.settings {
                    st.editor_apps = Some(apps);
                }
            }
            Message::PickDefaultShell(option) => {
                if let Some(st) = &mut self.settings {
                    st.shell_input = option.command.clone();
                }
                self.dispatch(Command::SetDefaultShell(Some(option.command)));
            }
            Message::InstallBash => {
                if matches!(self.bash_install, InstallState::Running(_)) {
                    return Task::none();
                }
                let total = bundled_bash::download_size();
                self.bash_install = InstallState::Running(bundled_bash::Progress::Downloading { done: 0, total });
                return Task::run(run_install(|p| bundled_bash::install(p)), Message::BashInstall);
            }
            Message::InstallNvim(kind) => {
                if matches!(self.nvim_install, InstallState::Running(_)) {
                    return Task::none();
                }
                self.nvim_install_kind = kind;
                self.nvim_install =
                    InstallState::Running(bundled_nvim::Progress::Downloading { done: 0, total: kind.download_size() });
                return Task::run(run_install(move |p| kind.run(p)), Message::NvimInstall);
            }
            Message::NvimInstall(InstallEvent::Progress(p)) => {
                if matches!(self.nvim_install, InstallState::Running(_)) {
                    self.nvim_install = InstallState::Running(p);
                }
            }
            Message::NvimInstall(InstallEvent::Done(Ok(_))) => {
                self.nvim_install = InstallState::Idle;
                // The button says "Install and use": files open in Neovim now.
                if self.nvim_install_kind == bundled_nvim::Install::EditorAndPlugin {
                    self.prefs.file_editor = FileEditor::Terminal;
                    self.prefs.editor_command.clear();
                    self.mark_prefs();
                }
                if let Some(st) = &mut self.settings {
                    st.editor_found = shell::find_terminal_editor().map(|e| e.program);
                }
            }
            Message::NvimInstall(InstallEvent::Done(Err(e))) => {
                tracing::warn!(error = %e, "installing Neovim failed");
                self.nvim_install = InstallState::Failed(e);
            }
            Message::InstallNvimThemes => {
                if matches!(self.nvim_themes_install, InstallState::Running(_)) {
                    return Task::none();
                }
                let total = nvim_themes::download_size();
                self.nvim_themes_install = InstallState::Running(nvim_themes::Progress::Downloading { done: 0, total });
                return Task::run(run_install(|p| nvim_themes::install(p)), Message::NvimThemesInstall);
            }
            Message::NvimThemesInstall(InstallEvent::Progress(p)) => {
                if matches!(self.nvim_themes_install, InstallState::Running(_)) {
                    self.nvim_themes_install = InstallState::Running(p);
                }
            }
            Message::NvimThemesInstall(InstallEvent::Done(Ok(_))) => {
                self.nvim_themes_install = InstallState::Idle;
                // One of them may be chosen already.
                self.sync_nvim_setup();
            }
            Message::NvimThemesInstall(InstallEvent::Done(Err(e))) => {
                tracing::warn!(error = %e, "installing the Neovim themes failed");
                self.nvim_themes_install = InstallState::Failed(e);
            }
            Message::NvimTheme(key) => {
                self.prefs.nvim_theme = key;
                self.mark_prefs();
                self.sync_nvim_setup();
            }
            Message::BashInstall(InstallEvent::Progress(p)) => {
                if matches!(self.bash_install, InstallState::Running(_)) {
                    self.bash_install = InstallState::Running(p);
                }
            }
            Message::BashInstall(InstallEvent::Done(Ok(exe))) => {
                self.bash_install = InstallState::Idle;
                // The button says "Install and use": new terminals start bash.
                let command = bundled_bash::shell_option(&exe).command;
                if let Some(st) = &mut self.settings {
                    st.shell_input = command.clone();
                }
                self.dispatch(Command::SetDefaultShell(Some(command)));
                return detect_shells();
            }
            Message::BashInstall(InstallEvent::Done(Err(e))) => {
                tracing::warn!(error = %e, "installing TerminalRooster bash failed");
                self.bash_install = InstallState::Failed(e);
            }
            Message::Noop => {}
            Message::RemoveCodexHook => {
                if let Err(e) = self.core.remove_codex_hook() {
                    self.error = Some(format!("Could not remove the Codex hook: {e}"));
                }
                self.codex_hook = self.core.codex_hook_status();
            }
            Message::SettingsSectionQuery(query) => {
                if let Some(st) = &mut self.settings {
                    st.section_query = query;
                }
            }
            Message::JumpToSettingsSection(title) => {
                self.shortcut_edit.recording = None;
                return crate::settings::jump_to_section(title);
            }
            Message::CloseSettings => {
                if self.settings.is_some() {
                    self.commit_shell();
                    self.settings = None;
                    self.shortcut_edit = ShortcutEdit::default();
                }
                return self.focus_active();
            }
            Message::OpenFolder(dir) => {
                if let Some(st) = &mut self.settings {
                    st.folder_error = None;
                }
                return crate::reveal::in_background(dir, true).map(Message::FolderOpened);
            }
            Message::FolderOpened(result) => {
                if let Err(e) = result {
                    let error = Some(format!("Could not open the file manager: {e}"));
                    match &mut self.settings {
                        Some(st) => st.folder_error = error,
                        None => self.error = error,
                    }
                }
            }
            Message::SystemTheme(mode) => {
                self.system_mode = mode;
                self.apply_theme();
            }
            Message::FollowSystem(on) => {
                self.prefs.follow_system = on;
                if !on {
                    // Keep showing what was visible.
                    self.prefs.theme = self.active_theme().name;
                }
                self.mark_prefs();
                self.apply_theme();
            }
            Message::UseTheme(name) => {
                if let Some(t) = self.themes.find(&name) {
                    let dark = t.is_dark();
                    if dark {
                        self.prefs.dark_theme = name.clone();
                    } else {
                        self.prefs.light_theme = name.clone();
                    }
                    // Picking a theme of the other tone than the system shows it
                    // now, instead of silently waiting for the system to switch.
                    if self.prefs.follow_system && dark != self.system_is_dark() {
                        self.prefs.follow_system = false;
                    }
                    self.prefs.theme = name;
                    self.mark_prefs();
                    self.apply_theme();
                }
            }
            Message::TerminalTheme(name) => {
                self.prefs.terminal_theme = name;
                self.mark_prefs();
                self.apply_theme();
            }
            Message::EditTheme(name) => {
                if let Some(st) = &mut self.settings {
                    st.inputs.clear();
                    st.picker = None;
                    st.name_error = None;
                    st.name_input = name.clone();
                    st.editing = Some(name);
                }
            }
            Message::DuplicateTheme(name) => {
                if let Some(mut copy) = self.themes.find(&name).cloned() {
                    copy.name = self.themes.unique_name(&format!("{name} copy"));
                    let new_name = copy.name.clone();
                    self.themes.custom.push(copy);
                    self.themes_dirty = true;
                    return self.update(Message::EditTheme(new_name));
                }
            }
            Message::DeleteTheme(name) => {
                if !self.themes.is_builtin(&name) {
                    self.themes.custom.retain(|t| t.name != name);
                    self.themes_dirty = true;
                    let p = &mut self.prefs;
                    for (slot, fallback) in [
                        (&mut p.theme, themes::DARK),
                        (&mut p.light_theme, themes::LIGHT),
                        (&mut p.dark_theme, themes::DARK),
                    ] {
                        if *slot == name {
                            *slot = fallback.into();
                        }
                    }
                    if p.terminal_theme.as_deref() == Some(name.as_str()) {
                        p.terminal_theme = None;
                    }
                    self.mark_prefs();
                    if let Some(st) = &mut self.settings
                        && st.editing.as_deref() == Some(name.as_str())
                    {
                        st.editing = None;
                        st.picker = None;
                    }
                    self.apply_theme();
                }
            }
            Message::ThemeNameInput(value) => self.rename_theme(value),
            Message::ThemeColor(field, value) => {
                let Some(st) = &mut self.settings else { return Task::none() };
                let hex = Hex::parse(&value);
                st.inputs.insert(field, value);
                if let Some(hex) = hex {
                    if let Some(p) = st.picker.as_mut().filter(|p| p.field == field) {
                        p.hsl = Hsl::of(hex);
                    }
                    self.set_theme_color(field, hex);
                }
            }
            Message::PickColor(field) => {
                if let Some(st) = &mut self.settings {
                    let theme = st.editing.as_deref().and_then(|n| self.themes.find(n));
                    st.picker = field.zip(theme).map(|(f, t)| ColorPicker::new(f, t.get(f)));
                }
            }
            Message::PickerHsl(hsl) => {
                let Some(st) = &mut self.settings else { return Task::none() };
                let Some(p) = &mut st.picker else { return Task::none() };
                p.hsl = hsl;
                let field = p.field;
                // The text field shows the theme's color again.
                st.inputs.remove(&field);
                self.set_theme_color(field, hsl.to_hex());
            }
            Message::FontSize(size) => {
                self.prefs.font_size = size.round().clamp(8.0, 32.0);
                self.mark_prefs();
            }
            Message::ShellInput(v) => {
                if let Some(st) = &mut self.settings {
                    st.shell_input = v;
                }
            }
            Message::ShellCommit => self.commit_shell(),
            Message::RecordShortcut(action) => self.shortcut_edit = ShortcutEdit { recording: action, note: None },
            Message::RemoveShortcut(action, combo) => {
                let rest = self.keymap.combos(action).iter().copied().filter(|c| *c != combo).collect();
                self.set_shortcuts(action, rest);
                self.shortcut_edit.note = None;
            }
            Message::ResetShortcuts(None) => {
                self.prefs.shortcuts.clear();
                self.shortcuts_changed();
                self.shortcut_edit = ShortcutEdit::default();
            }
            Message::ResetShortcuts(Some(action)) => {
                let notes = self.set_shortcuts(action, action.defaults());
                self.shortcut_edit.note = (!notes.is_empty()).then(|| notes.join(" "));
            }
            Message::PaneSettings(pane) => {
                if let Some(p) = self.core.state().pane(pane) {
                    // Those of one with an API key are no good without it.
                    let agent = p.agent.as_ref().filter(|a| !a.asks_key);
                    let args = agent.map(|a| a.args.clone()).unwrap_or_default();
                    let resume = p.resume_command.clone().unwrap_or_default();
                    self.dialog = Some(Dialog::Pane { pane, resume, args, keep: p.keep_running });
                    return operation::focus(DIALOG_FIRST_INPUT);
                }
            }
            Message::AskDeleteProject(p) => self.dialog = Some(Dialog::ConfirmDeleteProject(p)),
            Message::AskDeleteGroup(g) => self.dialog = Some(Dialog::ConfirmDeleteGroup(g)),
            Message::AskDeleteTab(t) => self.dialog = Some(Dialog::ConfirmDeleteTab(t)),
            Message::AskCloseSessions(p) => return self.ask_close_sessions(p),
            Message::DialogName(v) => {
                if let Some(Dialog::Project { name, .. }) = &mut self.dialog {
                    *name = v;
                }
            }
            Message::DialogDir(v) => {
                if let Some(Dialog::Project { dir, .. }) = &mut self.dialog {
                    *dir = v;
                }
            }
            Message::DialogShell(v) => {
                if let Some(Dialog::Project { shell, .. }) = &mut self.dialog {
                    *shell = v;
                }
            }
            Message::DialogHost(v) => {
                if let Some(Dialog::Project { host, editing: None, error, .. }) = &mut self.dialog {
                    *host = v;
                    *error = None;
                }
            }
            Message::ProjectChecked(result) => {
                // Unless the dialog was closed meanwhile.
                if let Some(Dialog::Project { checking, error, .. }) = &mut self.dialog
                    && std::mem::take(checking)
                {
                    match result {
                        Ok(path) => {
                            let Some(Dialog::Project { editing, name, shell, host, .. }) = self.dialog.take() else {
                                return Task::none();
                            };
                            return self.save_project(editing, name, path, shell, Some(host));
                        }
                        Err(e) => *error = Some(e),
                    }
                }
            }
            Message::DialogResume(v) => {
                if let Some(Dialog::Pane { resume, .. }) = &mut self.dialog {
                    *resume = v;
                }
            }
            Message::DialogArgs(v) => {
                if let Some(Dialog::Pane { args, .. }) = &mut self.dialog {
                    *args = v;
                }
            }
            Message::DialogKeepRunning(on) => {
                if let Some(Dialog::Pane { keep, .. }) = &mut self.dialog {
                    *keep = on;
                }
            }
            Message::BrowseDir => {
                let start = match &self.dialog {
                    Some(Dialog::Project { dir, .. }) if !dir.is_empty() => Some(PathBuf::from(dir)),
                    _ => directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()),
                };
                return Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new().set_title("Project working directory");
                        if let Some(start) = start {
                            dlg = dlg.set_directory(start);
                        }
                        dlg.pick_folder().await.map(|h| h.path().to_path_buf())
                    },
                    Message::DirPicked,
                );
            }
            Message::DirPicked(path) => {
                if matches!(&self.dialog, Some(Dialog::Project { host, .. }) if !host.trim().is_empty()) {
                    return Task::none();
                }
                if let (Some(path), Some(Dialog::Project { dir, name, .. })) = (path, &mut self.dialog) {
                    *dir = path.display().to_string();
                    fill_name_from_dir(name, dir);
                }
            }
            Message::AskPass(prompt) => return self.ask(prompt),
            Message::AskPassInput(input) => self.ask_input(input),
            Message::AskPassAnswer(ok) => return self.answer_ask(ok),
            Message::Mcp(m) => return self.update_mcp(m),
            Message::DialogSubmit => return self.submit_dialog(),
            Message::DialogCancel => {
                // Asking before deleting branches: back to the list.
                if let Some(f) = self.branches_form()
                    && f.confirming
                {
                    f.confirming = false;
                    return Task::none();
                }
                match &self.dialog {
                    // git is making the worktree; the result moves the session.
                    Some(Dialog::Worktree(f)) if f.creating => return Task::none(),
                    Some(Dialog::Mythos(f)) if f.creating() => return Task::none(),
                    Some(Dialog::Remotes(f)) if f.busy.is_some() => return Task::none(),
                    Some(Dialog::RemoveWorktree(_)) => {
                        self.cancel_remove();
                        return self.focus_active();
                    }
                    Some(Dialog::CodexHook) => {
                        // "Not now": don't ask again; Settings → Integrations offers it.
                        self.prefs.codex_hook_asked = true;
                        self.mark_prefs();
                    }
                    Some(Dialog::CodexTrust(h)) => {
                        let pane = h.pane();
                        self.core.close_scratch_terminal(pane);
                        self.codex_hook = self.core.codex_hook_status();
                    }
                    // Not closing the notes after all: back to the popup.
                    Some(Dialog::CloseAllNotes { popup: true, .. }) => {
                        self.dialog = Some(Dialog::Notes);
                        return self.focus_note();
                    }
                    // Not deleting after all: back to the archive.
                    Some(Dialog::ConfirmDeleteArchived(_)) => {
                        return self.reopen_archive();
                    }
                    // A note being renamed goes with the popup.
                    Some(Dialog::Notes)
                        if self.rename.as_ref().is_some_and(|r| matches!(r.target, RenameTarget::Note(_))) =>
                    {
                        self.rename = None;
                    }
                    // So does a task being changed.
                    Some(Dialog::AllTasks) => self.task_edit = None,
                    // Its searches stay as they are, for when it comes back.
                    Some(Dialog::Search) => self.searches.closed(),
                    Some(Dialog::EditorShortcuts) => self.shortcut_edit = ShortcutEdit::default(),
                    _ => {}
                }
                self.dialog = None;
                return self.focus_active();
            }
            Message::DialogStartAgent(kind) => {
                if let Some(Dialog::Pane { pane, resume, args, keep }) = self.dialog.take() {
                    self.dispatch(Command::SetResumeCommand { pane, command: Some(resume) });
                    // First: it starts the terminal again, and the agent in the new one.
                    self.dispatch(Command::SetKeepRunning { pane, on: keep });
                    self.prefs.agent_args.insert(kind.as_str().to_owned(), args.trim().to_owned());
                    self.mark_prefs();
                    return self.start_agent(pane, kind, args);
                }
            }
            Message::DialogClearAgent => {
                if let Some(Dialog::Pane { pane, .. }) = &self.dialog {
                    let pane = *pane;
                    self.dispatch(Command::ClearAgent(pane));
                }
            }

            Message::StartRename(target) => {
                self.list_menu = None;
                let s = self.core.state();
                let value = match target {
                    RenameTarget::Project(p) => s.project(p).map(|p| p.name.clone()),
                    RenameTarget::Group(g) => s.group(g).map(|g| g.name.clone()),
                    RenameTarget::Tab(t) => s.tab(t).map(|t| t.title.clone()),
                    RenameTarget::Note(n) => s.note(n).map(|n| n.title.clone()),
                };
                if let Some(value) = value {
                    self.rename = Some(Rename { target, value });
                    return Task::batch([operation::focus(RENAME_INPUT), operation::select_all(RENAME_INPUT)]);
                }
            }
            Message::RenameInput(v) => {
                if let Some(r) = &mut self.rename {
                    r.value = v;
                }
            }
            Message::RenameCommit => {
                let Some(r) = self.rename.take() else { return self.focus_active() };
                let cmd = match r.target {
                    RenameTarget::Project(project) => Command::RenameProject { project, name: r.value },
                    RenameTarget::Group(group) => Command::RenameGroup { group, name: r.value },
                    RenameTarget::Tab(tab) => Command::RenameTab { tab, title: r.value },
                    RenameTarget::Note(note) => Command::RenameNote { note, title: r.value },
                };
                self.dispatch(cmd);
                return self.after_rename(r.target);
            }
            Message::RenameCancel => {
                let Some(r) = self.rename.take() else { return self.focus_active() };
                return self.after_rename(r.target);
            }

            Message::FocusPane(pane) => {
                self.dispatch(Command::FocusPane(pane));
                return self.focus_active();
            }
            Message::PaneClicked(gp) => {
                if let Some((_, pane)) = self.grid_pane(gp) {
                    return self.update(Message::FocusPane(pane));
                }
            }
            Message::PaneDragged(pane_grid::DragEvent::Dropped { pane, target }) => {
                if let Some(tab) = self.active_tab_id()
                    && let Some(grid) = self.grids.get_mut(&tab)
                {
                    grid.drop(pane, target);
                    if let Some(layout) = layout_conv::layout_of(grid) {
                        self.dispatch(Command::SetLayout { tab, layout });
                    }
                }
            }
            Message::PaneDragged(_) => {}
            Message::PaneResized(pane_grid::ResizeEvent { split, ratio }) => {
                if let Some(tab) = self.active_tab_id()
                    && let Some(grid) = self.grids.get_mut(&tab)
                {
                    grid.resize(split, ratio);
                    self.layout_dirty.insert(tab);
                }
            }
            Message::Split(pane, axis) => {
                self.flush_pending();
                if let Some(Outcome::Pane(_)) = self.dispatch(Command::SplitPane { pane, axis })
                    && let Some(tab) = self.core.state().pane(pane).map(|p| p.tab)
                {
                    self.rebuild_grid(tab);
                }
                return self.focus_active();
            }
            Message::ClosePane(pane) => {
                self.flush_pending();
                let tab = self.core.state().pane(pane).map(|p| p.tab);
                if self.dispatch(Command::ClosePane(pane)).is_some()
                    && let Some(tab) = tab
                {
                    self.rebuild_grid(tab);
                }
                return self.focus_active();
            }
            Message::RestartPane(pane) => {
                self.dispatch(Command::RestartPane(pane));
            }
            Message::OpenInWindow(pane) => {
                let s = self.core.state();
                let title = s
                    .pane(pane)
                    .and_then(|p| s.tab(p.tab))
                    .and_then(|t| s.project(t.project).map(|p| format!("{} · {}", p.name, t.title)))
                    .unwrap_or_else(|| crate::DISPLAY_NAME.to_owned());
                if let Some(host) = self.core.host_command()
                    && let Err(e) = crate::host_exe::open_window(host, pane, &title)
                {
                    tracing::warn!(%pane, error = %e, "could not open a window for the terminal");
                    self.error = Some(format!("Could not open a window: {e}"));
                }
            }
            Message::BringBack(pane) => self.core.bring_back(pane),
            Message::StartAgent(pane, kind) => {
                let args = self.prefs.agent_args.get(kind.as_str()).cloned().unwrap_or_default();
                self.dispatch(Command::FocusPane(pane));
                return self.start_agent(pane, kind, args);
            }

            Message::AgentChecked { request, pane, kind, args, install } => {
                return self.agent_checked(request, pane, kind, args, install);
            }
            Message::AgentCheckWaits { request, pane, kind } => {
                if self.agent_checks.get(&pane).is_some_and(|(latest, _)| *latest == request) {
                    self.notice = Some(looking_for(kind));
                }
            }
            Message::TogglePanel(tab) => {
                if self.prefs.panel_open && self.shown_side_tab() == tab {
                    return self.update(Message::ClosePanel);
                }
                return self.update(Message::ShowPanel(tab));
            }
            Message::ShowPanel(tab) => {
                self.prefs.panel_open = true;
                self.prefs.side_tab = tab;
                self.prefs.side_run = tab == SideTab::Run;
                self.mark_prefs();
                return match tab {
                    // What is there to run is read as it shows (see `update`).
                    SideTab::Run => self.focus_active(),
                    SideTab::Tasks => operation::focus(TASK_INPUT),
                    // Looking at the log or the files doesn't take the
                    // keyboard from the terminal.
                    SideTab::Git => Task::batch([self.refresh_log(), self.focus_active()]),
                    SideTab::Files => Task::batch([self.refresh_files(), self.focus_active()]),
                    SideTab::Usages => self.focus_active(),
                    // Opened to type or paste into.
                    SideTab::Notes => self.focus_note(),
                };
            }
            Message::ClosePanel => {
                self.prefs.panel_open = false;
                self.mark_prefs();
                return self.focus_active();
            }
            Message::Files(msg) => return self.update_files(msg),
            Message::Editor(msg) => return self.update_editor(msg),
            Message::Notes(msg) => return self.update_notes(msg),
            Message::Runs(msg) => return self.update_runs(msg),
            Message::Dictation(msg) => return self.update_dictation(msg),
            Message::FileEditor(editor) => {
                self.prefs.file_editor = editor;
                self.mark_prefs();
            }
            Message::EditorCommand(command) => {
                self.prefs.editor_command = command;
                self.mark_prefs();
            }
            Message::DiffEditor(app) => {
                self.prefs.diff_editor = app;
                self.mark_prefs();
            }
            Message::NvimSetup(on) => {
                self.prefs.nvim_setup = Some(on);
                self.nvim_setup_now = on;
                self.mark_prefs();
                if let Some(st) = &mut self.settings {
                    st.nvim_setup = on;
                }
            }
            Message::Usages(msg) => return self.update_usages(msg),
            Message::Languages(msg) => return self.update_languages(msg),
            Message::NewTaskInput(v) => self.new_task = v,
            Message::AddTask => {
                let title = std::mem::take(&mut self.new_task);
                if let Some(project) = self.core.state().selected_project
                    && !title.trim().is_empty()
                {
                    let tab = if self.prefs.tasks_this_tab_only { self.active_tab_id() } else { None };
                    self.dispatch(Command::CreateTask { project, title, tab });
                }
            }
            Message::TaskDone(task, done) => {
                self.dispatch(Command::SetTaskDone { task, done });
            }
            Message::TaskTab(task, choice) => {
                self.dispatch(Command::AssignTask { task, tab: choice.id });
            }
            Message::DeleteTask(task) => {
                if self.task_edit.as_ref().is_some_and(|e| e.task == task) {
                    self.task_edit = None;
                }
                self.dispatch(Command::DeleteTask(task));
            }
            Message::EditTask(task, list) => {
                if let Some(t) = self.core.state().task(task) {
                    self.task_edit = Some(TaskEdit::new(task, &t.title, list));
                    return operation::focus(TASK_EDIT_INPUT);
                }
            }
            Message::TaskEditAction(action) => {
                if let Some(edit) = &mut self.task_edit {
                    edit.content.perform(action);
                }
            }
            Message::TaskEditCommit => {
                if let Some(edit) = self.task_edit.take() {
                    let (task, title) = (edit.task, edit.text());
                    let notes = self.core.state().task(task).map(|t| t.notes.clone()).unwrap_or_default();
                    self.dispatch(Command::EditTask { task, title, notes });
                }
            }
            Message::TaskEditCancel => self.task_edit = None,
            Message::ShowDone(v) => {
                self.prefs.show_done = v;
                self.mark_prefs();
            }
            Message::ThisTabOnly(v) => {
                self.prefs.tasks_this_tab_only = v;
                self.mark_prefs();
            }
            Message::TaskGrab(task) => {
                self.task_drag = Some(TaskDrag { task, origin: None, cursor: None, moving: false, over: None });
            }
            Message::TaskDragMove(p) => {
                if let Some(d) = &mut self.task_drag {
                    let origin = *d.origin.get_or_insert(p);
                    d.cursor = Some(p);
                    d.moving |= origin.distance(p) >= TASK_DRAG_THRESHOLD;
                }
            }
            Message::TaskDragOver(target, on) => {
                if let Some(d) = &mut self.task_drag {
                    if on {
                        d.over = Some(target);
                    } else if d.over == Some(target) {
                        d.over = None;
                    }
                }
            }
            Message::TaskDrop(target) => {
                if let Some(drag) = self.task_drag.take().filter(|d| d.moving)
                    && let Some(tab) = self.drop_tab(target)
                    && self.core.state().task(drag.task).is_some_and(|t| t.tab != Some(tab))
                {
                    self.dispatch(Command::AssignTask { task: drag.task, tab: Some(tab) });
                }
            }
            Message::TaskDragEnd => self.task_drag = None,
            Message::AllTasks(msg) => return self.update_all_tasks(msg),
            Message::Search(msg) => return self.update_search(msg),
            Message::GitPoll => {
                // The changes on screen follow what agents do to the files.
                let changes = if self.window_focused { self.poll_changes() } else { Task::none() };
                if !self.git_polling {
                    self.git_polling = true;
                    return Task::batch([self.read_git(), changes]);
                }
                return changes;
            }
            Message::GitStatus { statuses, gone } => {
                self.git_polling = false;
                // Before the statuses: a worktree is told apart from a plain
                // folder by what git said before it went.
                self.folders_gone(gone);
                self.git.extend(statuses);
                self.forget_logs();
                // The session on screen may be in another repository now.
                return Task::batch([self.refresh_log(), self.read_ahead(), self.read_standings()]);
            }
            Message::Standings(reads) => return self.standings_read(reads),
            Message::Meter(msg) => return self.update_meter(msg),
            Message::Recent(msg) => self.update_recent(msg),
            Message::Worktree(msg) => return self.update_worktree(msg),
            Message::Mythos(msg) => return self.update_mythos(msg),
            Message::RemoveWorktree(msg) => return self.update_remove(msg),
            Message::LogRead(read) => return self.log_read(*read),
            Message::GitOp(op) => return self.git_op(op),
            Message::LogMenu(menu) => self.log_menu = menu,
            Message::AskRevert(id) => self.ask_revert(&id),
            Message::AskDropStash(id) => self.ask_drop_stash(&id),
            Message::GitOpDone(worktree, result) => return self.op_done(worktree, result),
            Message::PullRebase(on) => {
                self.prefs.pull_rebase = on;
                self.mark_prefs();
            }
            Message::DismissGitNote => self.git_run = None,
            Message::Remotes(msg) => return self.update_remotes(msg),
            Message::Branches(msg) => return self.update_branches(msg),
            Message::GitView(msg) => return self.update_git_view(msg),
            Message::Map(msg) => return self.update_map(msg),
            Message::LogAllBranches(all) => {
                self.prefs.log_all_branches = all;
                self.mark_prefs();
                // Every log kept was read with the other setting.
                self.git_logs.clear();
                return self.refresh_log();
            }
            Message::CopyText(text) => return iced::clipboard::write(text),
            Message::DismissError => self.error = None,
            Message::DismissNotice => self.notice = None,
        }
        Task::none()
    }

    /// Creates the project of the project dialog, or saves the one edited.
    /// `host`: the SSH host it is on (empty or `None`: this computer).
    fn save_project(
        &mut self,
        editing: Option<ProjectId>,
        name: String,
        path: PathBuf,
        shell: String,
        host: Option<String>,
    ) -> Task<Message> {
        let shell = Some(shell).filter(|s| !s.trim().is_empty());
        let host = host.filter(|h| !h.trim().is_empty());
        match editing {
            None => {
                self.dispatch(Command::CreateProject { name, working_dir: path, shell, host });
                self.after_select()
            }
            Some(project) => {
                self.dispatch(Command::RenameProject { project, name });
                self.dispatch(Command::SetProjectDir { project, working_dir: path });
                self.dispatch(Command::SetProjectShell { project, shell });
                Task::none()
            }
        }
    }

    /// The hosts of `~/.ssh/config`, then those of projects that aren't there.
    fn known_ssh_hosts(&self) -> Vec<String> {
        let mut hosts = termroost_core::remote::ssh_config_hosts();
        for p in &self.core.state().projects {
            if let Some(h) = &p.host
                && !hosts.contains(h)
            {
                hosts.push(h.clone());
            }
        }
        hosts
    }

    fn submit_dialog(&mut self) -> Task<Message> {
        let Some(dialog) = self.dialog.take() else { return Task::none() };
        match dialog {
            Dialog::Project { editing, name, dir, shell, host, checking, .. } => {
                let host = host.trim().to_owned();
                if checking {
                    self.dialog = Some(Dialog::Project { editing, name, dir, shell, host, checking, error: None });
                    return Task::none();
                }
                let path = expand_home(dir.trim());
                let problem = if name.trim().is_empty() {
                    Some("Give the project a name.".to_owned())
                } else if dir.trim().is_empty() && host.is_empty() {
                    Some("Choose a working directory.".to_owned())
                } else if let Err(e) = (!host.is_empty()).then(|| termroost_core::remote::check_host(&host)).transpose()
                {
                    Some(e)
                } else if host.is_empty() && !path.is_dir() {
                    Some("That directory does not exist.".to_owned())
                } else {
                    None
                };
                if let Some(problem) = problem {
                    self.dialog =
                        Some(Dialog::Project { editing, name, dir, shell, host, checking, error: Some(problem) });
                    return Task::none();
                }
                if host.is_empty() {
                    return self.save_project(editing, name, path, shell, None);
                }
                // The host says whether the folder is there (`~` is its home there).
                let machine = self.core.machine(Some(&host));
                let asked = PathBuf::from(dir.trim());
                self.dialog = Some(Dialog::Project { editing, name, dir, shell, host, checking: true, error: None });
                let (tx, rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    let _ = tx.send_blocking(machine.resolve_dir(&asked));
                });
                return Task::perform(
                    async move { rx.recv().await.unwrap_or_else(|_| Err("checking stopped".into())) },
                    Message::ProjectChecked,
                );
            }
            Dialog::ConfirmDeleteProject(project) => {
                let kept = self.kept_for(&[project]);
                if self.dispatch(Command::DeleteProject(project)).is_some() {
                    self.let_go(kept);
                    self.forget_prefs_of(&[project]);
                }
                return self.after_select();
            }
            Dialog::ConfirmDeleteGroup(group) => {
                let listed = self.listed_of(groups::Row::Group(group));
                let kept = self.kept_for(&listed);
                if self.dispatch(Command::DeleteGroup { group, archived: false }).is_some() {
                    self.let_go(kept);
                    self.forget_prefs_of(&listed);
                }
                return self.after_select();
            }
            Dialog::ConfirmArchive { item, .. } => return self.archive_now(item),
            Dialog::Archive { .. } => {}
            Dialog::ConfirmDeleteArchived(item) => return self.delete_archived(item),
            Dialog::ConfirmDeleteTab(tab) => {
                self.dispatch(Command::DeleteTab(tab));
                self.grids.remove(&tab);
                self.activity.remove(&tab);
                self.drop_session_files(tab);
                return self.after_select();
            }
            Dialog::CloseSessions { project, .. } => return self.close_sessions(project),
            Dialog::Pane { pane, resume, keep, .. } => {
                self.dispatch(Command::SetResumeCommand { pane, command: Some(resume) });
                self.dispatch(Command::SetKeepRunning { pane, on: keep });
            }
            Dialog::Command(form) => return self.submit_command(form),
            Dialog::InstallAgent { pane, kind, args, .. } => {
                self.dispatch(Command::InstallAgent { pane, kind, args });
                self.dispatch(Command::FocusPane(pane));
            }
            Dialog::CodexHook => return self.update(Message::AddCodexHook),
            Dialog::CodexTrust(h) => {
                self.dialog = Some(Dialog::CodexTrust(h));
                return self.update(Message::DialogCancel);
            }
            Dialog::Renamed(renamed) if renamed.codex_hook_updated => return self.update(Message::TrustCodexHook),
            Dialog::Renamed(_) => {}
            Dialog::Worktree(form) => {
                self.dialog = Some(Dialog::Worktree(form));
                return self.update_worktree(WorktreeMsg::Submit);
            }
            Dialog::Mythos(form) => {
                self.dialog = Some(Dialog::Mythos(form));
                return self.update_mythos(MythosMsg::Start);
            }
            Dialog::RemoveWorktree(form) => {
                self.dialog = Some(Dialog::RemoveWorktree(form));
                return self.update_remove(RemoveMsg::Confirm);
            }
            Dialog::Remotes(form) => {
                self.dialog = Some(Dialog::Remotes(form));
                return self.update_remotes(RemotesMsg::Add);
            }
            Dialog::Branches(form) => {
                let confirming = form.confirming;
                self.dialog = Some(Dialog::Branches(form));
                return if confirming { self.update_branches(BranchesMsg::Confirm) } else { Task::none() };
            }
            Dialog::CloseFiles { docs, .. } => {
                return Task::batch(docs.into_iter().map(|doc| self.save_doc(doc, true, false)).collect::<Vec<_>>());
            }
            Dialog::SaveConflict { doc, .. } => return self.update(Message::Editor(EditorMsg::SaveAnyway(doc))),
            // Copying is the main action: it loses nothing.
            dialog @ Dialog::DropFiles { .. } => {
                self.dialog = Some(dialog);
                return self.update(Message::Files(FilesMsg::Take(crate::file_moves::Op::Copy)));
            }
            Dialog::DeleteFile { path, is_dir, refused } => return self.delete_entry(path, is_dir, refused.is_some()),
            Dialog::CloseAllNotes { project, popup } => {
                if popup {
                    self.dialog = Some(Dialog::Notes);
                }
                return self.update(Message::Notes(NotesMsg::CloseAll(project)));
            }
            Dialog::Notes | Dialog::AllTasks | Dialog::EditorShortcuts => {}
            // Nothing in it submits it; it stays.
            Dialog::Search => {
                self.dialog = Some(Dialog::Search);
                return Task::none();
            }
            Dialog::DictationModel { pane } => {
                return Task::batch([self.update_dictation(DictationMsg::Download(pane)), self.focus_active()]);
            }
            // Where it was asked, whichever session is on screen now, if it
            // is still there.
            Dialog::ConfirmRevert(q) => {
                let RevertQuestion { repo, commit, .. } = *q;
                if self.still_there(&repo, "Not reverted") {
                    return Task::batch([self.run_op(repo, GitOp::Revert(commit.id)), self.focus_active()]);
                }
            }
            Dialog::ConfirmDropStash(q) => {
                let DropStashQuestion { repo, stash } = *q;
                if self.still_there(&repo, "Stash not deleted") {
                    return Task::batch([self.run_op(repo, GitOp::DropStash(stash.id)), self.focus_active()]);
                }
            }
            Dialog::ConfirmLeave(q) => {
                let LeaveQuestion { repo, op, .. } = *q;
                if self.still_there(&repo, "Not checked out") {
                    return Task::batch([self.run_op(repo, leaving_behind(op)), self.focus_active()]);
                }
            }
            Dialog::ConfirmQuit { dont_ask, .. } => {
                if dont_ask {
                    self.prefs.confirm_quit = false;
                    self.mark_prefs();
                }
                return self.quit();
            }
        }
        self.focus_active()
    }

    /// Starts `kind` in `pane`, or asks first when it has to be installed,
    /// which a thread finds out. Asked again before that, only the last one
    /// is started.
    fn start_agent(&mut self, pane: PaneId, kind: AgentKind, args: String) -> Task<Message> {
        self.agents_asked += 1;
        let request = self.agents_asked;
        self.agent_checks.insert(pane, (request, self.core.terminal(pane).map(|t| t.uses())));
        let check = self.core.agent_install_check(pane, kind);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(check());
        });
        let checked = Task::perform(async move { rx.recv().await.ok().flatten() }, move |install| {
            Message::AgentChecked { request, pane, kind, args: args.clone(), install }
        });
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            std::thread::sleep(AGENT_CHECK_SHOWN_AFTER);
            let _ = tx.send_blocking(());
        });
        let waits = Task::perform(async move { rx.recv().await.ok() }, move |_| Message::AgentCheckWaits {
            request,
            pane,
            kind,
        });
        Task::batch([checked, waits, self.focus_active()])
    }

    /// It is known whether `kind` has to be installed (`install`: how) to
    /// start in `pane`.
    fn agent_checked(
        &mut self,
        request: u64,
        pane: PaneId,
        kind: AgentKind,
        args: String,
        install: Option<String>,
    ) -> Task<Message> {
        // The answer for one asked for before says nothing of the last one.
        let Some((_, used)) = self.agent_checks.get(&pane).copied().filter(|(latest, _)| *latest == request) else {
            return Task::none();
        };
        self.agent_checks.remove(&pane);
        if self.notice.as_ref() == Some(&looking_for(kind)) {
            self.notice = None;
        }
        if self.core.state().pane(pane).is_none() {
            return Task::none();
        }
        if let Some(command) = install {
            if self.dialog.is_none() {
                self.dialog = Some(Dialog::InstallAgent { pane, kind, args, command });
            } else {
                // Not over what the user opened since.
                self.notice = Some(format!("{} isn't installed. Start it again to install it.", kind.label()));
            }
            return Task::none();
        }
        if self.core.terminal(pane).map(|t| t.uses()) != used {
            // Its command would land in what they are typing, or running.
            self.notice = Some(format!(
                "{} wasn't started: its terminal was used while it was looked for. Start it again if you still want it.",
                kind.label()
            ));
            return Task::none();
        }
        self.dispatch(Command::StartAgent { pane, kind, args });
        Task::none()
    }

    /// Saves everything, stops the terminals and exits.
    fn quit(&mut self) -> Task<Message> {
        // Agents can't reach it any more.
        self.mcp = None;
        self.playback = None;
        self.media_workers.shutdown();
        // A file half rewritten by the search dialog would be left cut short.
        search::wait_for_writing();
        self.flush_pending();
        self.lsp.hub.shutdown();
        self.core.shutdown();
        App::remove_usages_files();
        self.closing = true;
        iced::exit()
    }

    /// Terminals running programs, in sidebar order, for asking before quitting.
    pub(crate) fn running_terminals(&self) -> Vec<RunningTerminal> {
        let s = self.core.state();
        let mut out: Vec<(usize, RunningTerminal)> = self
            .core
            .running_programs()
            .into_iter()
            .filter_map(|(pane, found)| {
                let tab = s.pane(pane)?.tab;
                let rank = s.tabs.iter().position(|t| t.id == tab).unwrap_or(usize::MAX);
                let working = self.core.terminal(pane).is_some_and(|h| h.agent_working());
                let programs = found
                    .iter()
                    .map(|p| match (p.agent, p.started_by) {
                        (Some(_), _) if working => format!("{} (working)", p.name),
                        (None, Some(by)) => format!("{} (started by {by})", p.name),
                        _ => p.name.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let agent = found.iter().any(|p| p.agent.is_some());
                let users = found.iter().any(|p| p.agent.is_none() && p.started_by.is_none());
                Some((rank, RunningTerminal { pane, place: self.place_of(pane)?, programs, agent, users }))
            })
            .collect();
        out.sort_by_key(|(rank, t)| (*rank, t.pane));
        out.into_iter().map(|(_, t)| t).collect()
    }

    /// Where a terminal is, for notifications: "Session 2 · my-service".
    pub(crate) fn place_of(&self, pane: PaneId) -> Option<String> {
        let s = self.core.state();
        let tab = s.tab(s.pane(pane)?.tab)?;
        let project = s.project(tab.project)?;
        Some(format!("{} · {}", tab.title, project.name))
    }

    /// The terminal is on screen: in the visible session, settings closed, no
    /// file shown in place of the terminals.
    fn pane_visible(&self, pane: PaneId) -> bool {
        self.settings.is_none()
            && self.shown_doc().is_none()
            && self.core.state().pane(pane).map(|p| p.tab) == self.active_tab_id()
    }

    /// An alert from a terminal: mark it, and say so as loudly as the user chose.
    fn on_notice(&mut self, pane: PaneId, notice: Notice) -> Task<Message> {
        let level = self.prefs.level(notice.category);
        // Scratch terminals (the Codex window) are not in the state.
        let Some(place) = self.place_of(pane) else { return Task::none() };
        if level == Level::Off || self.attended == Some(pane) {
            return Task::none();
        }
        tracing::debug!(%pane, headline = %notice.headline, "notification");
        let category = notice.category;
        let notices = self.notices.entry(pane).or_default();
        if !notices.add(notice.clone()) {
            // Repeats an alert from a moment ago; keep its pop-up's text current.
            let detail = notices.iter().find(|n| n.category == category).and_then(|n| n.detail.clone());
            let about = About::Pane(pane);
            if let Some(t) = self.toasts.iter_mut().find(|t| t.about == about && t.notice.category == category) {
                t.notice.detail = detail.clone();
            }
            self.inbox.repeat(pane, category, detail);
            return Task::none();
        }
        let entry = self.inbox.push(pane, notice.clone(), chrono::Local::now().timestamp());
        self.project_used(pane);
        if level != Level::Prominent {
            return Task::none();
        }
        let in_view = self.pane_visible(pane);
        self.pop_up(Toast { about: About::Pane(pane), entry, notice, place, shown: Instant::now() }, in_view)
    }

    /// Says a prominent notification: on the desktop while the window is in
    /// the background, else as a pop-up in the window, unless what it is
    /// about is `in_view` there.
    fn pop_up(&mut self, toast: Toast, in_view: bool) -> Task<Message> {
        if !self.window_focused {
            let notice = &toast.notice;
            let body = notice.detail.iter().chain([&toast.place]).cloned().collect::<Vec<_>>().join(" · ");
            notify::desktop(notice.headline.clone(), body, toast.about, self.clicks.0.clone());
            if let Some(id) = self.window_id {
                return window::request_user_attention(id, Some(window::UserAttention::Informational));
            }
        } else if !in_view {
            // One for a terminal, and one for the tasks added to a project:
            // the latest.
            let place = |about: About| match about {
                About::Pane(pane) => (Some(pane), None),
                About::Task { project, .. } => (None, Some(project)),
            };
            let same = place(toast.about);
            self.toasts.retain(|t| place(t.about) != same);
            self.toasts.push(toast);
            if self.toasts.len() > 4 {
                self.toasts.remove(0);
            }
        }
        Task::none()
    }

    /// A task an agent (`agent`: its name, when known) added to a project's
    /// list: says so as loudly as the user chose for what agents do. It
    /// goes in the list under the bell, and pops up when that is prominent,
    /// wherever the user looks: the task is added at the list's end, which
    /// may be out of sight. `text`: the task's, as much as is shown.
    pub(crate) fn task_added(
        &mut self,
        project: ProjectId,
        task: TaskId,
        agent: Option<&str>,
        text: &str,
    ) -> Task<Message> {
        let level = self.prefs.level(Category::Agent);
        let about = About::Task { project, task };
        let Some(place) = self.place(about).filter(|_| level != Level::Off) else { return Task::none() };
        let notice = Notice::task_added(agent, text);
        tracing::debug!(%project, headline = %notice.headline, "notification");
        let entry = self.inbox.push(about, notice.clone(), chrono::Local::now().timestamp());
        if level != Level::Prominent {
            return Task::none();
        }
        self.pop_up(Toast { about, entry, notice, place, shown: Instant::now() }, false)
    }

    /// A session an agent (`agent`: its name, when known) opened in the
    /// worktree folder `folder`: says so as loudly as the user chose for
    /// what agents do, as of a task added (see `task_added`). It was
    /// opened out of view, so the pop-up's Show goes there.
    pub(crate) fn session_opened(&mut self, tab: TabId, agent: Option<&str>, folder: &str) -> Task<Message> {
        let level = self.prefs.level(Category::Agent);
        let Some(pane) = self.core.state().tab(tab).map(|t| t.layout.first_pane()) else { return Task::none() };
        let about = About::Pane(pane);
        let Some(place) = self.place(about).filter(|_| level != Level::Off) else { return Task::none() };
        let notice = Notice::session_opened(agent, folder);
        tracing::debug!(%tab, headline = %notice.headline, "notification");
        let entry = self.inbox.push(about, notice.clone(), chrono::Local::now().timestamp());
        if level != Level::Prominent {
            return Task::none();
        }
        self.pop_up(Toast { about, entry, notice, place, shown: Instant::now() }, false)
    }

    /// Where what a notification is about is: "Session 2 · my-service" for
    /// a terminal, "Tasks · my-service" for a task. `None` once it is gone.
    pub(crate) fn place(&self, about: About) -> Option<String> {
        match about {
            About::Pane(pane) => self.place_of(pane),
            About::Task { project, task } => {
                let s = self.core.state();
                s.task(task).filter(|t| t.project == project)?;
                Some(format!("Tasks · {}", s.project(project)?.name))
            }
        }
    }

    /// Brings the tasks of a project into view, for the task a notification
    /// is about, and the window too: the project, in the session the task
    /// is linked to if it is linked to one, and the Tasks tab, its list at
    /// the end, where new tasks go. The keyboard stays with the terminal.
    fn show_task(&mut self, project: ProjectId, task: TaskId) -> Task<Message> {
        let s = self.core.state();
        let Some(linked) = s.task(task).filter(|t| t.project == project).map(|t| t.tab) else { return Task::none() };
        if self.settings.is_some() {
            self.commit_shell();
            self.settings = None;
        }
        self.rename = None;
        let about = About::Task { project, task };
        self.toasts.retain(|t| t.about != about);
        self.inbox.seen_about(about);
        self.inbox.set_open(false);
        match linked {
            Some(session) => self.dispatch(Command::SelectTab(session)),
            None => self.dispatch(Command::SelectProject(project)),
        };
        // "This session only" lists the tasks of the session on screen: a
        // task of no session would not be among them.
        if linked.is_none() && self.prefs.tasks_this_tab_only {
            self.prefs.tasks_this_tab_only = false;
        }
        self.prefs.panel_open = true;
        self.prefs.side_tab = SideTab::Tasks;
        self.mark_prefs();
        let shown = Task::batch([self.after_select(), operation::snap_to_end(TASKS_LIST)]);
        match self.window_id {
            Some(id) => Task::batch([shown, window::gain_focus(id)]),
            None => shown,
        }
    }

    /// Brings a terminal into view and focuses it, and the window too.
    fn show_pane(&mut self, pane: PaneId) -> Task<Message> {
        let Some(tab) = self.core.state().pane(pane).map(|p| p.tab) else { return Task::none() };
        if self.settings.is_some() {
            self.commit_shell();
            self.settings = None;
        }
        self.rename = None;
        self.toasts.retain(|t| t.about != About::Pane(pane));
        self.inbox.set_open(false);
        self.dispatch(Command::SelectTab(tab));
        self.dispatch(Command::FocusPane(pane));
        self.show_terminals();
        let focus = self.after_select();
        match self.window_id {
            Some(id) => Task::batch([focus, window::gain_focus(id)]),
            None => focus,
        }
    }

    /// Works out which terminal the user is looking at (see `attended`): tells
    /// programs about focus changes, and clears that terminal's alerts.
    fn sync_attention(&mut self) {
        if self.closing {
            return;
        }
        // A file shown in place of the terminals hides them; a terminal
        // editor showing it is looked at instead (so Neovim hears of focus
        // and can pick up changes agents made meanwhile).
        let attended = match self.shown_doc() {
            Some(_) => self.shown_editor_pane(),
            None => self.core.state().active_tab().and_then(|t| t.focused_pane),
        }
        .filter(|_| self.window_focused && self.settings.is_none());
        if attended != self.attended {
            if let Some(h) = self.attended.and_then(|p| self.handle_of(p)) {
                h.focus_changed(false);
            }
            if let Some(h) = attended.and_then(|p| self.handle_of(p)) {
                h.focus_changed(true);
            }
            self.attended = attended;
        }
        if let Some(p) = attended {
            if self.notices.remove(&p).is_some() {
                self.toasts.retain(|t| t.about != About::Pane(p));
            }
            self.inbox.seen_pane(p);
        }
        let s = self.core.state();
        self.notices.retain(|p, n| s.pane(*p).is_some() && n.first().is_some());
        // A terminal that closed, a task that was deleted, or whose project
        // was deleted or archived.
        let there = |about: About| match about {
            About::Pane(pane) => s.pane(pane).is_some(),
            About::Task { project, task } => s.task(task).is_some_and(|t| t.project == project),
        };
        self.toasts.retain(|t| there(t.about));
        self.inbox.retain(|e| there(e.about));
    }

    fn commit_shell(&mut self) {
        let Some(st) = &self.settings else { return };
        let wanted = Some(st.shell_input.trim().to_owned()).filter(|s| !s.is_empty());
        if wanted != self.core.state().settings.default_shell {
            self.dispatch(Command::SetDefaultShell(wanted));
        }
    }

    /// Sets one color of the custom theme being edited, applying it right away if it's in use.
    fn set_theme_color(&mut self, field: ColorField, hex: Hex) {
        let Some(name) = self.settings.as_ref().and_then(|st| st.editing.clone()) else { return };
        let Some(t) = self.themes.custom_mut(&name) else { return };
        if t.get(field) == hex {
            return;
        }
        t.set(field, hex);
        self.themes_dirty = true;
        if self.active_theme().name == name || self.terminal_theme().name == name {
            self.apply_theme();
        }
    }

    /// Renames the edited custom theme when the new name is valid and free.
    fn rename_theme(&mut self, value: String) {
        let Some(st) = &mut self.settings else { return };
        st.name_input = value.clone();
        let Some(old) = st.editing.clone() else { return };
        let new = value.trim().to_owned();
        st.name_error = if new.is_empty() {
            Some("A theme needs a name.".into())
        } else if new != old && self.themes.find(&new).is_some() {
            Some("Another theme already has this name.".into())
        } else {
            None
        };
        if st.name_error.is_some() || new == old {
            return;
        }
        st.editing = Some(new.clone());
        if let Some(t) = self.themes.custom_mut(&old) {
            t.name = new.clone();
        }
        let p = &mut self.prefs;
        for slot in [&mut p.theme, &mut p.light_theme, &mut p.dark_theme] {
            if *slot == old {
                *slot = new.clone();
            }
        }
        if p.terminal_theme.as_deref() == Some(old.as_str()) {
            p.terminal_theme = Some(new);
        }
        self.themes_dirty = true;
        self.mark_prefs();
        self.apply_theme();
    }

    /// Adds the keys just pressed as a shortcut for `action` (from Settings,
    /// or the dialog of the editor's shortcuts).
    fn record_shortcut(&mut self, action: Action, combo: Combo) {
        let edit = &mut self.shortcut_edit;
        if !combo.leaves_typing_alone() {
            edit.note = Some(format!(
                "{combo} would get in the way of typing. Hold Ctrl, Alt or {} as well (for keys like Enter or the \
                 arrows, Shift is enough), or press Escape to cancel.",
                crate::keymap::LOGO
            ));
            return;
        }
        edit.recording = None;
        if self.keymap.owner(action.scope(), &combo) == Some(action) {
            edit.note = Some(format!("{combo} already does this."));
            return;
        }
        let mut combos = self.keymap.combos(action).to_vec();
        combos.push(combo);
        let mut notes = self.set_shortcuts(action, combos);
        // The same keys may do something else where this action doesn't apply.
        if let Some(other) = self.keymap.elsewhere(action, &combo) {
            notes.push(match action.scope() {
                Scope::Editor => format!("Outside the editor, {combo} still does “{}”.", other.label()),
                Scope::App => format!("In the editor, {combo} does “{}”.", other.label()),
            });
        }
        self.shortcut_edit.note = (!notes.is_empty()).then(|| notes.join(" "));
    }

    /// Gives `action` exactly these shortcuts, taking them away from any other
    /// action that had them. Returns a note for each one taken away.
    fn set_shortcuts(&mut self, action: Action, combos: Vec<Combo>) -> Vec<String> {
        let taken = self.keymap.assign(&mut self.prefs.shortcuts, action, combos);
        self.shortcuts_changed();
        taken.into_iter().map(|(c, other)| format!("{c} no longer does “{}”.", other.label())).collect()
    }

    fn shortcuts_changed(&mut self) {
        self.keymap = Arc::new(Keymap::new(&self.prefs.shortcuts));
        self.mark_prefs();
    }

    fn shortcut(&mut self, action: Action) -> Task<Message> {
        // The notes popup's shortcut closes it again.
        if action == Action::NotesPopup && matches!(self.dialog, Some(Dialog::Notes)) && !self.asks.open() {
            return self.update(Message::DialogCancel);
        }
        // So do the search dialog's; the one for replacing first shows its field.
        if matches!(action, Action::SearchFiles | Action::ReplaceInFiles)
            && matches!(self.dialog, Some(Dialog::Search))
            && !self.asks.open()
        {
            return self.update_search(SearchMsg::Open { replace: action == Action::ReplaceInFiles });
        }
        if self.dialog.is_some() || self.asks.open() || self.settings.is_some() {
            return Task::none();
        }
        // The list keeps keys from the terminals, and a shortcut may move to one.
        self.close_inbox();
        self.close_editor_popup();
        // With a file in place of the terminals, terminal shortcuts don't act
        // on terminals out of sight: closing closes the file, and splitting or
        // moving between terminals brings them back first.
        if let Some(doc) = self.shown_doc().map(|d| d.id) {
            match action {
                Action::CloseTerminal => return self.update(Message::Editor(EditorMsg::Close(doc))),
                Action::SplitRight
                | Action::SplitDown
                | Action::FocusLeft
                | Action::FocusRight
                | Action::FocusUp
                | Action::FocusDown => self.show_terminals(),
                _ => {}
            }
        }
        let s = self.core.state();
        let focused = s.active_tab().and_then(|t| t.focused_pane);
        match action {
            Action::NewProject => return self.update(Message::NewProject),
            Action::NewSession => return self.update(Message::NewTab),
            Action::SplitRight => {
                if let Some(p) = focused {
                    return self.update(Message::Split(p, Axis::Vertical));
                }
            }
            Action::SplitDown => {
                if let Some(p) = focused {
                    return self.update(Message::Split(p, Axis::Horizontal));
                }
            }
            Action::CloseTerminal => {
                if let Some(p) = focused {
                    return self.update(Message::ClosePane(p));
                }
            }
            Action::NextSession | Action::PrevSession => {
                if let Some(project) = s.selected_project {
                    let tabs: Vec<TabId> = s.tabs_of(project).map(|t| t.id).collect();
                    if let Some(next) = cycle(&tabs, self.active_tab_id(), action == Action::NextSession) {
                        return self.update(Message::SelectTab(next));
                    }
                }
            }
            Action::NextProject | Action::PrevProject => {
                // Through the projects the list shows: those found, while
                // searching, and the recent ones while the others are folded.
                let projects = self.walked_projects();
                if let Some(next) = cycle(&projects, s.selected_project, action == Action::NextProject) {
                    return self.update(Message::SelectProject(next));
                }
            }
            Action::SearchProjects => {
                self.rename = None;
                // Selected, so typing replaces the last search.
                return Task::batch([operation::focus(PROJECT_SEARCH), operation::select_all(PROJECT_SEARCH)]);
            }
            Action::MoveSessionUp | Action::MoveSessionDown => {
                if let Some(project) = s.selected_project
                    && let Some(tab) = self.active_tab_id()
                {
                    let tabs: Vec<TabId> = s.tabs_of(project).map(|t| t.id).collect();
                    if let Some(to) = step(&tabs, tab, action == Action::MoveSessionDown) {
                        return self.update(Message::MoveTab(tab, to));
                    }
                }
            }
            Action::MoveProjectUp | Action::MoveProjectDown => {
                if let Some(project) = s.selected_project {
                    // One place up or down among the projects shown: those
                    // found, while searching, and the recent ones while the
                    // others are folded (past those in between).
                    let all = groups::entries(&s.projects);
                    let shown = groups::entries(self.walked());
                    if let Some(cmd) = groups::step(&all, &shown, project, action == Action::MoveProjectDown) {
                        return self.update(Message::ArrangeProjects(cmd));
                    }
                }
            }
            Action::FocusLeft | Action::FocusRight | Action::FocusUp | Action::FocusDown => {
                let d = match action {
                    Action::FocusLeft => pane_grid::Direction::Left,
                    Action::FocusRight => pane_grid::Direction::Right,
                    Action::FocusUp => pane_grid::Direction::Up,
                    _ => pane_grid::Direction::Down,
                };
                let (Some(tab), Some(pane)) = (self.active_tab_id(), focused) else { return Task::none() };
                let Some(grid) = self.grids.get(&tab) else { return Task::none() };
                let Some(gp) = layout_conv::find(grid, pane) else { return Task::none() };
                if let Some(target) = grid.adjacent(gp, d).and_then(|g| grid.get(g)).copied() {
                    return self.update(Message::FocusPane(target));
                }
            }
            Action::ToggleTasks => return self.update(Message::TogglePanel(SideTab::Tasks)),
            Action::ToggleFiles => return self.update(Message::TogglePanel(SideTab::Files)),
            Action::ToggleNotes => return self.update(Message::TogglePanel(SideTab::Notes)),
            Action::ToggleRun => return self.update(Message::TogglePanel(SideTab::Run)),
            Action::NotesPopup => return self.update(Message::Notes(NotesMsg::OpenPopup)),
            Action::SearchFiles => return self.update_search(SearchMsg::Open { replace: false }),
            Action::CodeMap => return self.update_map(MapMsg::Open),
            Action::ReplaceInFiles => return self.update_search(SearchMsg::Open { replace: true }),
            Action::Dictate => return self.dictation_shortcut(focused),
            Action::FontBigger | Action::FontSmaller | Action::FontReset => {
                self.prefs.font_size = match action {
                    Action::FontBigger => (self.prefs.font_size + 1.0).min(32.0),
                    Action::FontSmaller => (self.prefs.font_size - 1.0).max(8.0),
                    _ => theme::DEFAULT_FONT_SIZE,
                };
                self.mark_prefs();
            }
            // Handled by the focused terminal.
            Action::Copy
            | Action::Paste
            | Action::ScrollPageUp
            | Action::ScrollPageDown
            | Action::ScrollTop
            | Action::ScrollBottom => {}
            // Handled by the built-in editor, while a file has the keyboard.
            Action::EditorSave
            | Action::EditorUndo
            | Action::EditorRedo
            | Action::EditorCut
            | Action::EditorCopy
            | Action::EditorPaste
            | Action::EditorSelectAll
            | Action::EditorFind
            | Action::FindNext
            | Action::FindPrevious
            | Action::EditorMenu
            | Action::GoToDefinition
            | Action::Complete
            | Action::ShowUsages
            | Action::GoBack
            | Action::GoForward
            | Action::ShowInfo
            | Action::RenameSymbol
            | Action::FormatFile
            | Action::NextProblem
            | Action::PrevProblem
            | Action::ToggleProblems => {}
        }
        Task::none()
    }

    pub fn view(&self) -> Element<'_, Message> {
        let base: Element<'_, Message> = if self.settings.is_some() {
            self.view_settings()
        } else {
            let terminals = self.drop_zone(self.view_main());
            let mut main =
                row![self.view_projects(), ui::vertical_divider(), self.view_tabs(), ui::vertical_divider(), terminals]
                    .height(Length::Fill);
            if self.prefs.panel_open && self.core.state().selected_project.is_some() {
                main = main.push(ui::vertical_divider()).push(self.view_side_panel());
            }
            // The second layer shows a dragged task next to the pointer.
            container(stack![main, self.view_task_drag()]).width(Length::Fill).height(Length::Fill).into()
        };
        let base: Element<'_, Message> =
            if self.toasts.is_empty() { base } else { stack![base, self.view_toasts()].into() };
        let base: Element<'_, Message> = match &self.dialog {
            Some(d) => stack![base, self.view_dialog(d)].into(),
            None => base,
        };
        match self.view_ask() {
            Some(ask) => stack![base, ask].into(),
            None => column![base].into(),
        }
    }

    /// Whether terminals take the keyboard: not while a dialog, one of git's
    /// questions or the list of notifications is open, so nothing typed
    /// there reaches a program (Escape, which closes them, would stop an agent).
    pub(crate) fn terminals_take_keys(&self) -> bool {
        self.dialog.is_none() && !self.asks.open() && !self.inbox.is_open()
    }
}

/// What the app hears of whatever happens in its window, also when a
/// widget took it: the keys that close, confirm and move through dialogs,
/// the mouse's back and forward buttons, and what becomes of the window.
/// How long finding out whether an agent is installed may take before that is said.
const AGENT_CHECK_SHOWN_AFTER: Duration = Duration::from_millis(700);

fn looking_for(kind: AgentKind) -> String {
    format!("Looking for {}…", kind.label())
}

pub(crate) fn window_event(event: iced::Event, _status: iced::event::Status, id: window::Id) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Escape),
            ..
        }) => Some(Message::Escape),
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Tab),
            modifiers,
            ..
        }) if !modifiers.control() && !modifiers.alt() => Some(Message::TabKey { shift: modifiers.shift() }),
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Enter),
            ..
        }) => Some(Message::Enter),
        iced::Event::Keyboard(keyboard::Event::ModifiersChanged(held)) => Some(Message::Modifiers(held)),
        iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Back)) => {
            Some(Message::BackButton { forward: false })
        }
        iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Forward)) => {
            Some(Message::BackButton { forward: true })
        }
        iced::Event::Window(window::Event::Moved(p)) => Some(Message::WindowMoved(p)),
        iced::Event::Window(window::Event::Resized(s)) => Some(Message::WindowResized(s)),
        iced::Event::Window(window::Event::CloseRequested) => Some(Message::CloseRequested),
        iced::Event::Window(window::Event::Focused) => Some(Message::WindowFocus(id, true)),
        iced::Event::Window(window::Event::Unfocused) => Some(Message::WindowFocus(id, false)),
        _ => None,
    }
}

/// Runs an install of TerminalRooster's own bash or Neovim (or a speech
/// model) on a thread, passing on its progress and then how it ended.
pub(crate) fn run_install(
    install: impl FnOnce(&dyn Fn(bundled_bash::Progress)) -> termroost_core::Result<PathBuf> + Send + 'static,
) -> async_channel::Receiver<InstallEvent> {
    let (tx, rx) = async_channel::unbounded();
    std::thread::spawn(move || {
        let report = tx.clone();
        let result = install(&move |p| {
            let _ = report.send_blocking(InstallEvent::Progress(p));
        });
        let _ = tx.send_blocking(InstallEvent::Done(result.map_err(|e| e.to_string())));
    });
    rx
}

/// Looks for installed shells on a thread (it may wait on `wsl.exe`).
fn detect_shells() -> Task<Message> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(shell::detect_shells());
    });
    Task::perform(async move { rx.recv().await.unwrap_or_default() }, Message::ShellsDetected)
}

/// Looks for installed editor apps on a thread (every folder on `PATH` is
/// looked into, and one may be slow to answer).
fn detect_editor_apps() -> Task<Message> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(EditorApp::installed());
    });
    Task::perform(async move { rx.recv().await.unwrap_or_default() }, Message::EditorAppsFound)
}

/// The entry of `shells` whose command line is `command`, for showing the
/// current choice in a shell picker.
pub(crate) fn shell_matching<'a>(shells: &'a [ShellOption], command: &str) -> Option<&'a ShellOption> {
    let wanted = shell::split_command_line(command)?;
    shells.iter().find(|o| shell::split_command_line(&o.command).as_ref() == Some(&wanted))
}

/// The item after (or before) `current`, wrapping around. When `current` isn't
/// in the list (say, a project the search hides), the first (or last) one.
fn cycle<T: Copy + PartialEq>(items: &[T], current: Option<T>, forward: bool) -> Option<T> {
    let n = items.len();
    let i = match current.and_then(|c| items.iter().position(|x| *x == c)) {
        Some(i) if forward => (i + 1) % n,
        Some(i) => (i + n - 1) % n,
        None if forward => 0,
        None => n.checked_sub(1)?,
    };
    items.get(i).copied()
}

/// The index `item` gets when moved one place down (or up); `None` at the end
/// of the list, where it stays.
fn step<T: PartialEq>(items: &[T], item: T, down: bool) -> Option<usize> {
    let i = items.iter().position(|x| *x == item)?;
    if down { (i + 1 < items.len()).then_some(i + 1) } else { i.checked_sub(1) }
}

pub(crate) fn expand_home(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~")
        && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\'))
        && let Some(home) = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf())
    {
        return home.join(rest.trim_start_matches(['/', '\\']));
    }
    PathBuf::from(p)
}

/// A folder, with the SSH host it is on (`None`: this computer): the same
/// path is a different folder on another computer.
pub(crate) type Place = (Option<String>, PathBuf);

/// Suggests the folder name as project name while the name is still empty.
fn fill_name_from_dir(name: &mut String, dir: &str) {
    if name.trim().is_empty()
        && let Some(base) = PathBuf::from(dir.trim_end_matches(['/', '\\'])).file_name()
    {
        *name = base.to_string_lossy().into_owned();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_is_started_once_and_not_into_what_is_being_typed() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = crate::editor::tests::app_with_a_project(dir.path(), dir.path());
        let pane = app.core.state().active_tab().unwrap().focused_pane.unwrap();
        let agent = |app: &App| app.core.state().pane(pane).unwrap().agent.clone();
        let found = |app: &App, request| {
            assert!(request <= app.agents_asked);
            let (kind, args) = (AgentKind::Claude, String::new());
            Message::AgentChecked { request, pane, kind, args, install: None }
        };

        let _ = app.update(Message::StartAgent(pane, AgentKind::Claude));
        app.core.terminal(pane).unwrap().text("git st");
        let _ = app.update(found(&app, 1));
        assert!(agent(&app).is_none(), "the user is typing");
        assert!(app.notice.take().unwrap().starts_with("Claude Code wasn't started"));

        // Picked twice: only the last one counts.
        let _ = app.update(Message::StartAgent(pane, AgentKind::Claude));
        let _ = app.update(Message::StartAgent(pane, AgentKind::Claude));
        let _ = app.update(found(&app, 2));
        assert!(agent(&app).is_none());
        let _ = app.update(Message::AgentCheckWaits { request: 3, pane, kind: AgentKind::Claude });
        assert_eq!(app.notice, Some(looking_for(AgentKind::Claude)));
        let _ = app.update(found(&app, 3));
        assert!(agent(&app).is_some() && app.notice.is_none());
        let _ = app.update(Message::AgentCheckWaits { request: 3, pane, kind: AgentKind::Claude });
        assert!(app.notice.is_none(), "it is known by now");

        // One to install is asked about, but not over another dialog.
        let _ = app.update(Message::StartAgent(pane, AgentKind::Codex));
        app.dialog = Some(Dialog::Notes);
        let (kind, args) = (AgentKind::Codex, String::new());
        let _ = app.update(Message::AgentChecked { request: 4, pane, kind, args, install: Some("get it".into()) });
        assert!(matches!(app.dialog, Some(Dialog::Notes)));
        assert!(app.notice.as_ref().unwrap().starts_with("Codex isn't installed"));
    }

    #[test]
    fn moving_one_place_stops_at_the_ends() {
        let items = ['a', 'b', 'c'];
        assert_eq!(step(&items, 'a', true), Some(1));
        assert_eq!(step(&items, 'b', true), Some(2));
        assert_eq!(step(&items, 'c', true), None);
        assert_eq!(step(&items, 'c', false), Some(1));
        assert_eq!(step(&items, 'a', false), None);
        assert_eq!(step(&items, 'x', false), None);
    }

    #[test]
    fn cycling_wraps_and_starts_at_an_end() {
        let items = ['a', 'b', 'c'];
        assert_eq!(cycle(&items, Some('a'), true), Some('b'));
        assert_eq!(cycle(&items, Some('c'), true), Some('a'));
        assert_eq!(cycle(&items, Some('a'), false), Some('c'));
        assert_eq!(cycle(&items, Some('x'), true), Some('a'), "not listed: the first");
        assert_eq!(cycle(&items, None, false), Some('c'), "not listed: the last");
        assert_eq!(cycle(&[] as &[char], None, true), None);
        assert_eq!(cycle(&[] as &[char], None, false), None);
    }

    #[test]
    fn prefs_keep_worktree_bases_per_project() {
        let mut prefs = Prefs::default();
        prefs.worktree_base.insert(ProjectId(7), "origin/main".into());
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(json.contains(r#""worktree_base":{"7":"origin/main"}"#), "{json}");
        let back: Prefs = serde_json::from_str(&json).unwrap();
        assert_eq!(back.worktree_base, prefs.worktree_base);
        let old: Prefs = serde_json::from_str(r#"{"font_size":14.0}"#).unwrap();
        assert!(old.worktree_base.is_empty(), "prefs saved before it existed");
    }

    #[test]
    fn prefs_keep_the_shown_note_per_project() {
        let mut prefs = Prefs::default();
        prefs.shown_notes.insert(ProjectId(7), NoteId(40));
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(json.contains(r#""shown_notes":{"7":40}"#), "{json}");
        assert_eq!(serde_json::from_str::<Prefs>(&json).unwrap().shown_notes, prefs.shown_notes);
        // Saved while notes were global: the rest still reads.
        let old: Prefs = serde_json::from_str(r#"{"font_size":15.0,"note":40}"#).unwrap();
        assert_eq!(old.font_size, 15.0);
        assert!(old.shown_notes.is_empty());
    }

    #[test]
    fn a_preference_this_build_cant_read_leaves_the_others() {
        // Choices of a later build, and a value of another kind, among
        // ones that read.
        let saved = r#"{"font_size":20.0,"toast_position":"middle","shortcuts":{"next_session":["F2"]},
            "diff_editor":"some-later-app","code_theme":"some-later-theme","notify_errors":7,"confirm_quit":false}"#;
        assert!(serde_json::from_str::<Prefs>(saved).is_err());
        let prefs = Prefs::read(saved);
        assert_eq!(prefs.font_size, 20.0);
        assert_eq!(prefs.shortcuts.get("next_session"), Some(&vec!["F2".to_owned()]));
        assert!(!prefs.confirm_quit);
        let defaults = Prefs::default();
        assert_eq!(prefs.toast_position, defaults.toast_position);
        assert_eq!(prefs.notify_errors, defaults.notify_errors);
        assert_eq!(prefs.diff_editor, None);
        assert_eq!(prefs.code_theme, None);

        // Read whole when all of it reads, and nothing of what isn't preferences.
        let whole = serde_json::to_string(&Prefs { font_size: 11.0, confirm_quit: false, ..Prefs::default() }).unwrap();
        assert_eq!(Prefs::read(&whole).font_size, 11.0);
        assert!(!Prefs::read(&whole).confirm_quit);
        assert!(Prefs::read("not json").confirm_quit && Prefs::read("[1, 2]").confirm_quit);
    }
}
