//! Files opened from the Files tab. Each session has its own open files, and
//! one of them can be shown in place of the session's terminals. A commit
//! picked in the Git tab opens among them too (see `git_view`). Pictures
//! open in a viewer instead of the editor; an SVG can be switched between
//! the two. Audio and video open in the player.

pub(crate) mod apps;
mod changes;
pub(crate) mod code;
pub(crate) mod code_theme;
mod completion;
pub(crate) mod disk;
mod edits;
mod external;
mod find;
pub(crate) mod highlight;
pub(crate) mod history;
mod info;
mod keys;
mod language;
mod markdown;
pub(crate) mod media;
mod menu;
mod minimap;
mod occurrences;
pub(crate) mod picture;
mod problems;
mod saved;
#[cfg(test)]
mod scroll_bench;
mod strip;
mod text;
mod usages;
mod view;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use iced::Task;
use iced::widget::operation;
use iced::widget::text_editor::{self, Action, Cursor, Edit, Position};
use serde::{Deserialize, Serialize};
use termroost_core::git::{Committed, LineChange};
use termroost_core::{GridSize, PaneId, RemoteStatus, TabId, TerminalHandle, lsp};

use crate::app::{App, Dialog, Message, RunningTerminal};
use crate::code_map::MapDoc;
use crate::git_view::{ChangesDoc, CommitDoc};
pub use apps::EditorApp;
use disk::{FileText, OnDisk, Reaction, SaveError, Stamp};
pub use find::Finder;
use history::{History, Snapshot};
pub use language::Lsp;
pub use markdown::is_markdown;
use markdown::{FileMarkdown, MarkdownDoc};
pub use menu::{Popup, PopupKind};
use picture::{FilePicture, PictureDoc, Zoom};
pub use text::{Format, Indent};

/// What files open in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileEditor {
    /// TerminalRooster's own editor.
    #[default]
    Builtin,
    /// Neovim or Vim (or the editor command set), in a terminal.
    Terminal,
}

/// Widget id of the file editor, for focusing it.
pub const FILE_EDITOR: &str = "file-editor";

/// An open file, unique across sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DocId(u64);

#[cfg(test)]
impl DocId {
    /// For tests elsewhere: any id.
    pub fn of(n: u64) -> DocId {
        DocId(n)
    }
}

/// Lines the built-in editor shows above a line it goes to.
const LINES_ABOVE: usize = 5;
/// How far past a line the built-in editor first goes, to go back up to it:
/// more lines than any window shows.
const LINES_PAST: usize = 400;

/// How the built-in editor goes to a line. It only scrolls as far as it
/// must to show the cursor, so going straight down to a line would leave it
/// at the bottom. Instead the cursor goes past it, then back up to a few
/// lines above it (which the view then starts at), then onto it; each step
/// once the editor has laid out the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoStep {
    Past,
    Above,
    On,
}

/// The tab of the strip of open files whose menu is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuOf {
    Terminals,
    Doc(DocId),
}

/// Which tabs beside a tab of the strip its menu closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Both,
}

/// The files a session has open.
#[derive(Debug, Default)]
pub struct SessionFiles {
    pub open: Vec<OpenFile>,
    /// The file shown in place of the terminals; `None` shows the terminals.
    pub shown: Option<DocId>,
}

#[derive(Debug)]
pub struct OpenFile {
    pub id: DocId,
    pub path: PathBuf,
    pub kind: DocKind,
}

impl OpenFile {
    /// It has changes not written to disk yet.
    pub fn modified(&self) -> bool {
        matches!(&self.kind, DocKind::Text(t) if t.modified())
    }

    /// Its name in the strip of open files.
    pub fn label(&self) -> String {
        match &self.kind {
            DocKind::Commit(c) => format!("Commit {}", c.short()),
            DocKind::Changes(_) => "Changes".to_owned(),
            DocKind::Map(_) => "Map".to_owned(),
            _ => self.path.file_name().map_or_else(|| self.path.display().to_string(), |n| n.to_string_lossy().into()),
        }
    }

    /// It is a file (not a commit, the changes or a map), so it is opened again
    /// after a restart.
    pub fn is_file(&self) -> bool {
        !matches!(self.kind, DocKind::Commit(_) | DocKind::Changes(_) | DocKind::Map(_))
    }

    /// Whether there is nothing of it to see yet: it is being read, or its
    /// terminal editor started, which may have failed.
    pub fn is_unopened(&self) -> bool {
        match &self.kind {
            DocKind::Loading => true,
            DocKind::Terminal { handle, .. } => handle.starting_since().is_some() || handle.start_error().is_some(),
            _ => false,
        }
    }

    /// Whether it goes to a line it is sent to (see `App::go_to_line`):
    /// text does, in the built-in editor, Neovim or Vim.
    pub fn goes_to_lines(&self) -> bool {
        match &self.kind {
            DocKind::Text(_) | DocKind::Restored(OpenAs::Text | OpenAs::Terminal) => true,
            DocKind::Loading => picture::kind_of(&self.path).is_none() && media::kind_of(&self.path).is_none(),
            DocKind::Terminal { name, .. } => external::is_vim(name),
            DocKind::Picture(_)
            | DocKind::Media(_)
            | DocKind::Markdown(_)
            | DocKind::Restored(OpenAs::Picture | OpenAs::Media | OpenAs::Markdown)
            | DocKind::Commit(_)
            | DocKind::Changes(_)
            | DocKind::Map(_) => false,
        }
    }
}

#[derive(Debug)]
pub enum DocKind {
    /// Being read.
    Loading,
    Text(Box<TextDoc>),
    Picture(Box<PictureDoc>),
    Media(Box<media::MediaDoc>),
    /// A Markdown file, shown formatted.
    Markdown(Box<MarkdownDoc>),
    /// Open before a restart, not read (or its editor not started) yet.
    Restored(OpenAs),
    /// A terminal editor (Neovim, Vim) has it open.
    Terminal {
        handle: TerminalHandle,
        /// The editor's name, e.g. `nvim`.
        name: String,
        /// What serves the file's languages, in Terminal Rooster's setup.
        languages: Vec<lsp::Package>,
        /// The file a Neovim with Terminal Rooster's setup writes usages to,
        /// for the right panel (see `usages`).
        usages: Option<PathBuf>,
    },
    /// A commit of the repository at `path`.
    Commit(Box<CommitDoc>),
    /// The uncommitted changes of the repository at `path`.
    Changes(Box<ChangesDoc>),
    /// The map of the project at `path`.
    Map(Box<MapDoc>),
}

/// What a file was shown in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenAs {
    /// The built-in editor.
    Text,
    /// Neovim or Vim (or the editor command set).
    Terminal,
    Picture,
    Media,
    /// Formatted, as a Markdown file is read.
    Markdown,
}

/// A text file in the built-in editor.
pub struct TextDoc {
    pub content: code::Content,
    pub format: Format,
    pub indent: Indent,
    /// Changes the text so far, as a number unique to this state of it.
    pub version: u64,
    /// The `version` on disk.
    pub saved_version: u64,
    /// Being written now.
    pub saving: bool,
    /// Close it once it is written (Save in the close dialog).
    close_after_save: bool,
    pub history: History,
    /// The file on disk when it was last read or written.
    disk: Stamp,
    /// The file changed on disk in a way that needs the user to choose.
    pub conflict: Option<Conflict>,
    /// What differs from the last commit.
    pub compared: changes::Compared,
    /// The `version` its language server last heard of; `None` until it has
    /// heard of the file at all.
    synced: Option<u64>,
    /// What its language server finds wrong in it.
    pub problems: problems::Problems,
    /// Where else it names what the cursor is on.
    occurrences: Option<occurrences::Occurrences>,
}

/// How the file on disk went its own way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// It changed while there are unsaved changes here (its new stamp).
    Changed(Stamp),
    Deleted,
}

impl TextDoc {
    pub fn modified(&self) -> bool {
        self.version != self.saved_version
    }

    /// Before an edit of `kind`: keeps the text for undo if the edit starts a new step.
    fn keep_for_undo(&mut self, kind: history::Kind) {
        self.history.before_edit(kind, &self.content, self.version);
    }

    /// Shows `file` as read from disk now, with nothing left unsaved. The
    /// text before can be had back with undo.
    fn replace_text(&mut self, file: FileText, version: u64) {
        self.history.push(Snapshot::of(&self.content, self.version));
        self.history.close_step();
        let at = self.content.cursor().position;
        let text = file.decoded.text;
        let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
        Snapshot { text: lines.join("\n"), cursor: (at.line, at.column), version }.restore(&mut self.content);
        self.format = file.decoded.format;
        self.indent = text::detect_indent(&text);
        self.disk = file.stamp;
        self.version = version;
        self.saved_version = version;
        self.conflict = None;
    }
}

impl std::fmt::Debug for TextDoc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Not the text: logs must not show what is in people's files.
        f.debug_struct("TextDoc")
            .field("lines", &self.content.line_count())
            .field("format", &self.format)
            .field("version", &self.version)
            .field("saved_version", &self.saved_version)
            .finish()
    }
}

#[derive(Clone, Debug)]
pub enum EditorMsg {
    /// Show one of the visible session's files, or its terminals (`None`).
    Show(Option<DocId>),
    /// Close a file, asking first if it has unsaved changes. Neovim or Vim
    /// is asked to quit instead, and the file closes when it does.
    Close(DocId),
    /// Close the files on one side of a tab of the strip, or on both (the
    /// terminals' tab, `None`, has them all on its right), as `Close` would,
    /// asking once about all those with unsaved changes. The tab is shown
    /// if the file shown is closed.
    CloseBeside(Option<DocId>, Side),
    /// Move a document tab to the position currently occupied by another.
    MoveTab {
        id: DocId,
        to: DocId,
    },
    /// Open the menu of a tab of the strip, or close it (`None`).
    Menu(Option<MenuOf>),
    /// Neovim or Vim was asked to quit a moment ago: if it hasn't (it has
    /// changes not saved, and says so), show it.
    QuitCheck(DocId),
    /// Close files without saving their changes.
    Discard(Vec<DocId>),
    /// A file was read (or can't be edited, and why).
    Loaded(DocId, Result<FileText, String>),
    /// A terminal editor for a file was looked for (see `App::find_editor`).
    EditorFound(DocId, Result<Option<Box<FoundEditor>>, String>),
    /// The language servers for a file just read were looked for.
    ServersFound(DocId, Box<lsp::client::LookedUp>),
    /// Something done in the editor: typing, moving, selecting, scrolling.
    Action(DocId, text_editor::Action),
    /// Move the cursor of a file in the built-in editor to a line (from
    /// 0), a step at a time.
    GoTo(DocId, usize, GoStep),
    /// Tab (`false`) or Shift+Tab (`true`).
    Indent(DocId, bool),
    Undo(DocId),
    Redo(DocId),
    Save(DocId),
    /// Save over a file that changed on disk, or write a deleted one again.
    SaveAnyway(DocId),
    /// A file was written as it was at that version.
    Saved(DocId, u64, Result<Stamp, SaveError>),
    /// Time to look at the open files on disk.
    DiskPoll,
    /// How each file looked on disk, compared to the stamp it had then.
    DiskChecked(Vec<(DocId, Stamp, OnDisk)>),
    /// Show what is on disk instead of the unsaved changes here.
    Reload(DocId),
    Reloaded(DocId, Result<FileText, String>),
    /// Keep the changes here over what changed on disk (until saved).
    KeepMine(DocId),
    /// A picture was read (or can't be shown, and why).
    PictureLoaded(DocId, Result<FilePicture, String>),
    /// A picture that changed on disk was read again.
    PictureReloaded(DocId, Result<FilePicture, String>),
    MediaLoaded(DocId, Result<media::Info, String>),
    Media(DocId, media::Action),
    MediaTick,
    /// A picture was zoomed or moved.
    Zoom(DocId, Zoom),
    /// Show an SVG's text instead of its picture.
    AsText(DocId),
    /// Show an SVG's picture instead of its text.
    AsPicture(DocId),
    /// A Markdown file was read and laid out (or can't be shown, and why).
    MarkdownLoaded(DocId, Result<FileMarkdown, String>),
    /// A Markdown file shown formatted changed on disk, and was read again.
    MarkdownReloaded(DocId, Result<FileMarkdown, String>),
    /// Show a Markdown file formatted instead of its text.
    AsMarkdown(DocId),
    /// A link was clicked in a Markdown file shown formatted.
    MarkdownLink(DocId, String),
    /// The browser was asked to open a link (or couldn't be, and why).
    LinkOpened(Result<(), String>),
    /// Number the lines of files, or don't (from Settings).
    LineNumbers(bool),
    /// Show files in miniature beside their text, or don't (from Settings).
    Minimap(bool),
    /// Color code in this theme (from Settings); none: in the one for the
    /// interface's tone.
    Theme(Option<code_theme::CodeTheme>),
    /// What a language server sent.
    Server(Vec<termroost_core::lsp::client::Incoming>),
    /// Time to tell the language servers of what was typed.
    SyncServers,
    CompleteAfterTyping(DocId, u64),
    StepCompletion(DocId, isize),
    AcceptCompletion(DocId, Option<usize>),
    /// Time to end the language servers no file needs any more.
    ServersTick,
    /// Go to one of the places a menu lists, by its number.
    JumpTo(DocId, usize),
    /// The lines of the usages a file's language server listed were read:
    /// what refers to what was at `at` when that was `asked`.
    UsagesRead {
        doc: DocId,
        at: Position,
        asked: u64,
        usages: lsp::usages::Usages,
        places: Vec<lsp::client::Location>,
    },
    /// Go to one of a file's problems, by its number.
    GoToProblem(DocId, usize),
    /// Show the list of problems under the text, or hide it.
    ToggleProblems,
    /// A symbol's new name, as typed so far.
    RenameInput(String),
    /// The new name is typed: rename.
    RenameSubmit,
    /// Say something under the text of a file.
    Said(DocId, String),
    /// The text of a file was right-clicked.
    RightPress(DocId, code::Pointed),
    /// Close what floats over the text.
    ClosePopup,
    /// Do one of the editor's actions, from its menu or a shortcut.
    Run(DocId, crate::keymap::Action),
    /// What the clipboard holds, to go in at a file's cursor.
    Pasted(DocId, Option<String>),
    /// Something done with the find box over a file's text.
    Find(find::FindMsg),
    /// Open the dialog of the editor's shortcuts.
    Shortcuts,
    /// Files were read as the last commit has them (`None` outside a
    /// repository).
    Bases(Vec<(DocId, Option<Committed>)>),
    /// The lines of a file that differ from a commit, for its text at a
    /// version.
    Compared(DocId, u64, String, Vec<(usize, LineChange)>),
}

/// A terminal editor of this computer, ready to open a file.
#[derive(Clone, Debug)]
pub struct FoundEditor {
    launch: external::Launch,
    /// Neovim runs with Terminal Rooster's setup.
    use_setup: bool,
    /// The languages of the file, if the setup gives it support for them.
    languages: Vec<lsp::Package>,
    /// Where Neovim lists usages for the panel.
    usages: Option<PathBuf>,
}

/// Whether Neovim runs with Terminal Rooster's setup, by the setting for it
/// (see [`App::nvim_setup_on`]). Looks for a configuration on the disk.
fn setup_on(setting: Option<bool>) -> bool {
    setting.unwrap_or_else(|| lsp::nvim::own_config().is_none())
}

impl EditorMsg {
    /// Whether the message may be logged: some carry what is in a file or
    /// what the user types. Zooming isn't, as it comes with every move of
    /// the pointer while a picture is dragged.
    pub fn loggable(&self) -> bool {
        !matches!(
            self,
            EditorMsg::Loaded(..)
                | EditorMsg::EditorFound(..)
                | EditorMsg::ServersFound(..)
                | EditorMsg::Action(..)
                | EditorMsg::Reloaded(..)
                | EditorMsg::PictureLoaded(..)
                | EditorMsg::PictureReloaded(..)
                | EditorMsg::MarkdownLoaded(..)
                | EditorMsg::MarkdownReloaded(..)
                | EditorMsg::MediaLoaded(..)
                | EditorMsg::Media(..)
                | EditorMsg::MediaTick
                | EditorMsg::Zoom(..)
                | EditorMsg::Bases(..)
                | EditorMsg::Compared(..)
                | EditorMsg::Pasted(..)
                | EditorMsg::Find(..)
                | EditorMsg::Server(..)
                | EditorMsg::SyncServers
                | EditorMsg::CompleteAfterTyping(..)
                | EditorMsg::RenameInput(..)
                | EditorMsg::Said(..)
                | EditorMsg::UsagesRead { .. }
        )
    }
}

impl App {
    /// The open files of the visible session.
    pub(crate) fn session_files(&self) -> Option<&SessionFiles> {
        self.editors.get(&self.active_tab_id()?)
    }

    pub(crate) fn session_files_mut(&mut self) -> Option<&mut SessionFiles> {
        let tab = self.active_tab_id()?;
        self.editors.get_mut(&tab)
    }

    /// The file shown in place of the visible session's terminals.
    pub(crate) fn shown_doc(&self) -> Option<&OpenFile> {
        let files = self.session_files()?;
        let id = files.shown?;
        files.open.iter().find(|d| d.id == id)
    }

    /// How a file of session `tab` is named to the user: its path inside the
    /// session's folder, else its whole path.
    pub(crate) fn file_label(&self, tab: Option<TabId>, path: &Path) -> String {
        let s = self.core.state();
        let root = tab.and_then(|t| s.tab(t)).map(|t| s.tab_working_dir(t));
        match root.and_then(|root| path.strip_prefix(root).ok().map(Path::to_path_buf)) {
            Some(rel) => rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"),
            None => crate::sidebar::display_dir(path),
        }
    }

    /// [`App::file_label`] for a file of the visible session.
    pub(crate) fn doc_label(&self, path: &Path) -> String {
        self.file_label(self.active_tab_id(), path)
    }

    /// A file or folder moved from `from` to `to` in the Files tab: the files
    /// open from it go with it. Not those in a terminal editor, which keeps
    /// the file it opened.
    pub(crate) fn follow_moved_docs(&mut self, from: &Path, to: &Path) -> Task<Message> {
        let mut moved = Vec::new();
        for doc in self.editors.values_mut().flat_map(|f| &mut f.open) {
            if !doc.is_file() || matches!(doc.kind, DocKind::Terminal { .. }) {
                continue;
            }
            if let Some(path) = crate::file_moves::moved_path(&doc.path, from, to) {
                let old = std::mem::replace(&mut doc.path, path);
                self.open_files_dirty = true;
                if matches!(doc.kind, DocKind::Text(_)) {
                    moved.push((doc.id, old));
                }
            }
        }
        // Its language server knows a file by where it is: as one closed,
        // and another opened.
        Task::batch(moved.into_iter().map(|(id, old)| {
            self.lsp.hub.close(&old);
            self.lsp_open(id)
        }))
    }

    /// A file or folder was deleted in the Files tab: the files open from it
    /// close. Not those with changes that aren't saved, which can still be
    /// saved (the file is written again), nor those in a terminal editor,
    /// which keeps the file it opened. Returns whether the file on screen
    /// closed, which had the keyboard.
    pub(crate) fn close_deleted_docs(&mut self, path: &Path) -> bool {
        let kept = |doc: &OpenFile| match &doc.kind {
            DocKind::Text(text) => text.modified() || text.saving,
            DocKind::Terminal { .. } => true,
            _ => !doc.is_file(),
        };
        let gone: Vec<DocId> = self
            .editors
            .values()
            .flat_map(|files| &files.open)
            .filter(|doc| doc.path.starts_with(path) && !kept(doc))
            .map(|doc| doc.id)
            .collect();
        let on_screen = self.shown_doc().is_some_and(|shown| gone.contains(&shown.id));
        for id in gone {
            self.close_doc(id);
        }
        on_screen
    }

    /// Shows the visible session's terminals instead of a file.
    pub(crate) fn show_terminals(&mut self) {
        if let Some(files) = self.session_files_mut() {
            files.shown = None;
            self.open_files_dirty = true;
        }
    }

    /// Brings back the files that were open before the last restart.
    pub(crate) fn restore_open_files(&mut self) {
        let Some(saved) =
            self.core.state().gui_value(saved::KEY).and_then(|v| serde_json::from_str::<saved::Saved>(v).ok())
        else {
            return;
        };
        let mut next = self.next_doc;
        let state = self.core.state();
        let restored = saved.restore(
            |tab| state.tab(tab).is_some(),
            || {
                next += 1;
                DocId(next)
            },
        );
        self.next_doc = next;
        self.editors.extend(restored);
    }

    /// The open files to keep across a restart, as stored, if they changed.
    pub(crate) fn take_open_files_value(&mut self) -> Option<String> {
        if !std::mem::take(&mut self.open_files_dirty) {
            return None;
        }
        serde_json::to_string(&saved::Saved::of(&self.editors, |id| self.finding_editors.contains_key(&id))).ok()
    }

    /// The key [`App::take_open_files_value`] is stored under.
    pub(crate) const OPEN_FILES_KEY: &str = saved::KEY;

    /// A file brought back from before a restart is read, or its terminal
    /// editor started, once it is shown; and one sent to a line while it was
    /// off screen goes there. Called after every update, so no way of showing
    /// a file misses it.
    pub(crate) fn revive_shown(&mut self) -> Task<Message> {
        let Some(tab) = self.active_tab_id() else { return Task::none() };
        let Some(doc) = self.shown_doc() else { return Task::none() };
        let id = doc.id;
        let how = match doc.kind {
            DocKind::Restored(how) => how,
            DocKind::Text(_) => {
                return self.go_to.remove(&id).map_or_else(Task::none, |line| self.go_to_line(id, line));
            }
            _ => return Task::none(),
        };
        let path = doc.path.clone();
        if how != OpenAs::Terminal {
            if let Some(doc) = self.doc_mut(id) {
                doc.kind = DocKind::Loading;
            }
            return match how {
                OpenAs::Picture => self.read_picture(id, path),
                OpenAs::Media => self.read_media(id, path),
                OpenAs::Markdown => self.read_markdown(id, path, EditorMsg::MarkdownLoaded),
                _ => self.read_doc(id, path),
            };
        }
        if let Some(doc) = self.doc_mut(id) {
            doc.kind = DocKind::Loading;
        }
        self.find_editor(id, tab, &path)
    }

    pub(crate) fn doc(&self, id: DocId) -> Option<(TabId, &OpenFile)> {
        self.editors.iter().find_map(|(tab, f)| Some((*tab, f.open.iter().find(|d| d.id == id)?)))
    }

    /// The computer an open file is on: its session's.
    /// Whether `machine` can be asked now: this computer, or a host that is
    /// connected (one that isn't is not connected to for a look).
    pub(crate) fn machine_up(&self, machine: &termroost_core::Machine) -> bool {
        machine.host().is_none_or(|h| self.core.remote_status(h) == RemoteStatus::Connected)
    }

    pub(crate) fn doc_machine(&self, id: DocId) -> termroost_core::Machine {
        self.doc(id).map(|(tab, _)| self.core.tab_machine(tab)).unwrap_or_default()
    }

    pub(crate) fn doc_mut(&mut self, id: DocId) -> Option<&mut OpenFile> {
        self.editors.values_mut().flat_map(|f| f.open.iter_mut()).find(|d| d.id == id)
    }

    fn text_mut(&mut self, id: DocId) -> Option<&mut TextDoc> {
        match &mut self.doc_mut(id)?.kind {
            DocKind::Text(t) => Some(t),
            DocKind::Loading
            | DocKind::Picture(_)
            | DocKind::Media(_)
            | DocKind::Markdown(_)
            | DocKind::Restored(_)
            | DocKind::Terminal { .. }
            | DocKind::Commit(_)
            | DocKind::Changes(_)
            | DocKind::Map(_) => None,
        }
    }

    fn markdown_mut(&mut self, id: DocId) -> Option<&mut MarkdownDoc> {
        match &mut self.doc_mut(id)?.kind {
            DocKind::Markdown(m) => Some(m),
            _ => None,
        }
    }

    fn picture_mut(&mut self, id: DocId) -> Option<&mut PictureDoc> {
        match &mut self.doc_mut(id)?.kind {
            DocKind::Picture(p) => Some(p),
            _ => None,
        }
    }

    /// The terminal of a terminal editor, or of a session (see `Core::terminal`).
    pub(crate) fn handle_of(&self, pane: PaneId) -> Option<TerminalHandle> {
        self.core.terminal(pane).or_else(|| {
            self.editors.values().flat_map(|f| &f.open).find_map(|d| match &d.kind {
                DocKind::Terminal { handle, .. } if handle.pane() == pane => Some(handle.clone()),
                _ => None,
            })
        })
    }

    /// The open file a terminal editor in `pane` has.
    fn editor_in(&self, pane: PaneId) -> Option<DocId> {
        self.editors.values().flat_map(|f| &f.open).find_map(|d| match &d.kind {
            DocKind::Terminal { handle, .. } if handle.pane() == pane => Some(d.id),
            _ => None,
        })
    }

    /// The pane of the terminal editor shown in place of the visible session's terminals.
    pub(crate) fn shown_editor_pane(&self) -> Option<PaneId> {
        match &self.shown_doc()?.kind {
            DocKind::Terminal { handle, .. } => Some(handle.pane()),
            _ => None,
        }
    }

    /// Running terminal editors of the sessions `of` picks, for asking
    /// before quitting: "nvim (src/main.rs)".
    pub(crate) fn running_editors(&self, of: impl Fn(TabId) -> bool) -> Vec<RunningTerminal> {
        let s = self.core.state();
        s.tabs
            .iter()
            .filter(|t| of(t.id))
            .filter_map(|t| Some((t, self.editors.get(&t.id)?)))
            .flat_map(|(t, files)| {
                files.open.iter().filter_map(move |d| match &d.kind {
                    DocKind::Terminal { handle, name, .. } if handle.exit_status().is_none() => {
                        let project = s.project(t.project).map_or("", |p| p.name.as_str());
                        Some(RunningTerminal {
                            pane: handle.pane(),
                            place: format!("{} · {project}", t.title),
                            programs: format!("{name} ({})", self.file_label(Some(t.id), &d.path)),
                            agent: false,
                            // Its buffers may not be saved.
                            users: true,
                        })
                    }
                    _ => None,
                })
            })
            .collect()
    }

    /// A terminal editor ended (`:q`): its file closes. An editor that ends
    /// at once with an error probably couldn't start; the banner says so.
    pub(crate) fn editor_exited(&mut self, pane: PaneId, code: Option<i32>) -> Option<Task<Message>> {
        let id = self.editor_in(pane)?;
        let Some((tab, OpenFile { path, kind: DocKind::Terminal { name, handle, .. }, .. })) = self.doc(id) else {
            return None;
        };
        if let Some(why) = handle.start_error() {
            // However long that took: it was never there.
            self.error = Some(format!("Can't open {} in an editor: {why}.", self.file_label(Some(tab), path)));
            self.close_unstarted(id);
            return Some(self.focus_active());
        }
        let at_once = handle.ran_at().is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(3));
        if at_once && code != Some(0) {
            self.error = Some(match code {
                Some(code) => format!("{name} ended right away (exit code {code})."),
                None => format!("{name} ended right away."),
            });
        }
        self.close_doc(id);
        Some(self.focus_active())
    }

    /// Closes the files of a session that is going away, ending their terminal
    /// editors. Returns the editors' process ids, to wait for when their
    /// folder is being deleted.
    pub(crate) fn drop_session_files(&mut self, tab: TabId) -> Vec<u32> {
        self.open_files_dirty = true;
        self.usages.remove(&tab);
        let mut ended = Vec::new();
        for doc in self.editors.remove(&tab).map(|f| f.open).unwrap_or_default() {
            self.lsp.forget(doc.id);
            self.go_to.remove(&doc.id);
            self.shown_before.remove(&doc.id);
            match doc.kind {
                DocKind::Terminal { handle, usages, .. } => {
                    ended.extend(handle.shell_pid());
                    self.core.close_scratch_terminal(handle.pane());
                    self.forget_usages(doc.id, usages.as_deref());
                }
                DocKind::Text(_) => self.lsp_close(&doc.path),
                DocKind::Map(mut map) => self.map_closed(&mut map),
                _ => {}
            }
        }
        ended
    }

    /// Files with unsaved changes, named for the quit dialog: "src/main.rs (agents)".
    pub(crate) fn unsaved_files(&self) -> Vec<String> {
        let s = self.core.state();
        // In the order of the sessions list.
        s.tabs
            .iter()
            .filter_map(|t| Some((t, self.editors.get(&t.id)?)))
            .flat_map(|(t, files)| {
                files
                    .open
                    .iter()
                    .filter(|d| d.modified())
                    .map(|d| format!("{} ({})", self.file_label(Some(t.id), &d.path), t.title))
            })
            .collect()
    }

    /// How many files of session `tab` have unsaved changes.
    pub(crate) fn unsaved_in(&self, tab: TabId) -> usize {
        self.editors.get(&tab).map_or(0, |f| f.open.iter().filter(|d| d.modified()).count())
    }

    /// Moves the keyboard to the shown file, if there is one. `None` when
    /// the terminals are shown.
    pub(crate) fn focus_doc(&self) -> Option<Task<Message>> {
        Some(match &self.shown_doc()?.kind {
            DocKind::Text(_) => operation::focus(FILE_EDITOR),
            DocKind::Terminal { handle, .. } => operation::focus(crate::terminal_view::widget_id(handle.pane())),
            DocKind::Loading
            | DocKind::Picture(_)
            | DocKind::Media(_)
            | DocKind::Markdown(_)
            | DocKind::Restored(_)
            | DocKind::Commit(_)
            | DocKind::Changes(_)
            | DocKind::Map(_) => Task::none(),
        })
    }

    /// Opens a file in the visible session (or shows it, if it is open
    /// already), reading it on a thread.
    pub(crate) fn open_file(&mut self, path: PathBuf) -> Task<Message> {
        self.open_file_at(path, None)
    }

    /// [`App::open_file`], at `line` (from 1) if given: the built-in editor,
    /// Neovim and Vim go there, also when the file is open already.
    pub(crate) fn open_file_at(&mut self, path: PathBuf, line: Option<u32>) -> Task<Message> {
        self.open_in_active_session(path, line).1
    }

    pub(crate) fn open_in_active_session(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
    ) -> (Option<DocId>, Task<Message>) {
        let Some(tab) = self.active_tab_id() else {
            self.error = Some("Files open in place of a session's terminals: start a session first.".into());
            return (None, Task::none());
        };
        match self.open_file_in(tab, path, line) {
            // The keyboard goes to it: now, or once it is read.
            (Some(id), opened) => (Some(id), Task::batch([self.focus_active(), opened])),
            other => other,
        }
    }

    /// Opens a file as [`App::open_file_at`] does, in session `tab`, which
    /// need not be the visible one: the file is then shown once the session
    /// is. The keyboard stays where it is. Returns the open file too.
    pub(crate) fn open_file_in(
        &mut self,
        tab: TabId,
        path: PathBuf,
        line: Option<u32>,
    ) -> (Option<DocId>, Task<Message>) {
        self.open_files_dirty = true;
        let files = self.editors.entry(tab).or_default();
        if let Some(doc) = files.open.iter().find(|d| d.path == path) {
            let id = doc.id;
            files.shown = Some(id);
            let go = line.map_or_else(Task::none, |line| self.go_to_line(id, line));
            return (Some(id), go);
        }
        let id = self.new_doc_id();
        // The viewer and player are independent of the choice of editor.
        let picture = picture::kind_of(&path).is_some();
        let media = media::kind_of(&path).is_some();
        let files = self.editors.entry(tab).or_default();
        let before = files.shown.replace(id);
        files.open.push(OpenFile { id, path: path.clone(), kind: DocKind::Loading });
        self.shown_before.insert(id, before);
        if picture {
            return (Some(id), self.read_picture(id, path));
        }
        if media {
            return (Some(id), self.read_media(id, path));
        }
        if let Some(line) = line {
            self.go_to.insert(id, line);
        }
        if self.prefs.file_editor == FileEditor::Terminal {
            return (Some(id), self.find_editor(id, tab, &path));
        }
        (Some(id), self.read_doc(id, path))
    }

    /// Whether an open file is the one on screen, in place of the visible
    /// session's terminals. Settings take the sessions' place.
    fn on_screen(&self, id: DocId) -> bool {
        self.settings.is_none() && self.session_files().is_some_and(|files| files.shown == Some(id))
    }

    /// Moves the keyboard to an open file if it is the one on screen. A
    /// file of another session leaves the keyboard where the user has it.
    fn focus_shown(&self, id: DocId) -> Task<Message> {
        if self.on_screen(id) { self.focus_active() } else { Task::none() }
    }

    /// Closes a file whose editor didn't start. The banner says why, and so
    /// does the answer to an agent that asked for the file.
    fn close_unstarted(&mut self, id: DocId) {
        self.close_doc(id);
        let why = self.error.clone().unwrap_or_default();
        self.tell_unopened(id, &why);
    }

    /// Moves an open file to `line` (from 1): its cursor in the built-in
    /// editor, Neovim and Vim by typing into them. A file not read yet goes
    /// there once it is, and one in the built-in editor once it is on
    /// screen: it is led to the line as it lays its text out (see
    /// [`GoStep`]).
    fn go_to_line(&mut self, id: DocId, line: u32) -> Task<Message> {
        let Some((_, doc)) = self.doc(id) else { return Task::none() };
        match &doc.kind {
            DocKind::Text(_) if !self.on_screen(id) => {
                self.go_to.insert(id, line);
            }
            DocKind::Text(_) => {
                // A line it waited to go to is not where it is sent now.
                self.go_to.remove(&id);
                let line = (line as usize).saturating_sub(1);
                return Task::done(Message::Editor(EditorMsg::GoTo(id, line, GoStep::Past)));
            }
            DocKind::Terminal { handle, name, .. } => {
                if let Some(keys) = external::line_keys(name, line) {
                    handle.write(keys);
                }
            }
            DocKind::Loading | DocKind::Restored(OpenAs::Text | OpenAs::Terminal) if doc.goes_to_lines() => {
                self.go_to.insert(id, line);
            }
            _ => {}
        }
        Task::none()
    }

    /// Reads a file for the built-in editor, on a thread.
    fn read_doc(&self, id: DocId, path: PathBuf) -> Task<Message> {
        let machine = self.doc_machine(id);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(disk::read(&machine, &path));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|_| Err("reading it stopped".into())) }, move |r| {
            Message::Editor(EditorMsg::Loaded(id, r))
        })
    }

    /// Reads and decodes a picture, on a thread.
    fn read_picture(&self, id: DocId, path: PathBuf) -> Task<Message> {
        self.read_picture_as(id, path, EditorMsg::PictureLoaded)
    }

    /// [`App::read_picture`], answered with `done`.
    fn read_picture_as(
        &self,
        id: DocId,
        path: PathBuf,
        done: fn(DocId, Result<FilePicture, String>) -> EditorMsg,
    ) -> Task<Message> {
        let machine = self.doc_machine(id);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(picture::read(&machine, &path));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|_| Err("reading it stopped".into())) }, move |r| {
            Message::Editor(done(id, r))
        })
    }

    /// Shows an open SVG's text, or a Markdown file's, in the editor files open in.
    fn show_as_text(&mut self, id: DocId) -> Task<Message> {
        if !matches!(self.doc(id), Some((_, d)) if matches!(d.kind, DocKind::Picture(_) | DocKind::Markdown(_))) {
            return Task::none();
        }
        self.open_as_text(id)
    }

    /// Opens an open file's text in place of what it shows now.
    fn open_as_text(&mut self, id: DocId) -> Task<Message> {
        let Some((tab, doc)) = self.doc(id) else { return Task::none() };
        let path = doc.path.clone();
        self.open_files_dirty = true;
        if self.prefs.file_editor == FileEditor::Terminal {
            // What it shows stays until the editor takes its place.
            return self.find_editor(id, tab, &path);
        }
        if let Some(doc) = self.doc_mut(id) {
            doc.kind = DocKind::Loading;
        }
        self.read_doc(id, path)
    }

    /// Shows an open SVG's picture instead of its text, once the text is saved.
    fn show_as_picture(&mut self, id: DocId) -> Task<Message> {
        let Some(doc) = self.doc_mut(id) else { return Task::none() };
        if !matches!(&doc.kind, DocKind::Text(t) if !t.modified() && !t.saving) {
            return Task::none();
        }
        doc.kind = DocKind::Loading;
        let path = doc.path.clone();
        self.open_files_dirty = true;
        self.read_picture(id, path)
    }

    /// Reads a Markdown file and lays it out, on a thread; answered with `done`.
    fn read_markdown(
        &self,
        id: DocId,
        path: PathBuf,
        done: fn(DocId, Result<FileMarkdown, String>) -> EditorMsg,
    ) -> Task<Message> {
        let machine = self.doc_machine(id);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(markdown::read(&machine, &path));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|_| Err("reading it stopped".into())) }, move |r| {
            Message::Editor(done(id, r))
        })
    }

    /// Opens a Markdown file formatted in the visible session, or shows it
    /// formatted if it is open already. Its text, if that has changes not
    /// saved, stays: those would not show.
    pub(crate) fn open_formatted(&mut self, path: PathBuf) -> Task<Message> {
        let Some(tab) = self.active_tab_id() else {
            self.error = Some("Files open in place of a session's terminals: start a session first.".into());
            return Task::none();
        };
        self.open_files_dirty = true;
        let files = self.editors.entry(tab).or_default();
        if let Some(doc) = files.open.iter().find(|d| d.path == path) {
            let id = doc.id;
            files.shown = Some(id);
            // Why it stays as it is, if it does.
            let stays = match &doc.kind {
                DocKind::Markdown(_) => return Task::none(),
                DocKind::Text(t) if t.modified() || t.saving => {
                    Some("has changes that aren't saved: save it".to_owned())
                }
                DocKind::Terminal { name, .. } => Some(format!("is open in {name}: close it there")),
                DocKind::Loading if self.finding_editors.contains_key(&id) => {
                    Some("is opening in a terminal editor: close it there".to_owned())
                }
                // Being read, as text or formatted already: formatted once read.
                DocKind::Loading => {
                    self.format_when_read.insert(id);
                    return Task::none();
                }
                _ => None,
            };
            let Some(why) = stays else { return self.show_formatted(id) };
            let file = self.file_label(Some(tab), &path);
            self.error = Some(format!("{file} {why} to read it formatted."));
            return self.focus_active();
        }
        let id = self.new_doc_id();
        let files = self.editors.entry(tab).or_default();
        let before = files.shown.replace(id);
        files.open.push(OpenFile { id, path: path.clone(), kind: DocKind::Loading });
        self.shown_before.insert(id, before);
        self.read_markdown(id, path, EditorMsg::MarkdownLoaded)
    }

    /// Shows an open Markdown file formatted in place of its text, which
    /// has to be saved for that (a terminal editor's is its own business).
    fn show_formatted(&mut self, id: DocId) -> Task<Message> {
        let Some(doc) = self.doc_mut(id) else { return Task::none() };
        match &doc.kind {
            DocKind::Text(t) if !t.modified() && !t.saving => {}
            DocKind::Restored(_) => {}
            _ => return Task::none(),
        }
        doc.kind = DocKind::Loading;
        let path = doc.path.clone();
        self.open_files_dirty = true;
        self.read_markdown(id, path, EditorMsg::MarkdownLoaded)
    }

    /// Follows a link clicked in a Markdown file shown formatted: a web page
    /// opens in the browser, another Markdown file formatted, any other file
    /// as files open, and a folder in the Files tab.
    fn follow_markdown_link(&mut self, id: DocId, url: &str) -> Task<Message> {
        let Some((_, doc)) = self.doc(id) else { return Task::none() };
        // A file that isn't there says so as it is read, off this thread.
        match markdown::link(&doc.path, url) {
            markdown::Link::Web(url) => {
                crate::reveal::open_link_in_background(url).map(|r| Message::Editor(EditorMsg::LinkOpened(r)))
            }
            markdown::Link::File(path) if markdown::is_markdown(&path) => self.open_formatted(path),
            markdown::Link::File(path) => self.open_file(path),
            markdown::Link::Folder(dir) => self.show_folder_in_files(dir),
            markdown::Link::Nowhere => Task::none(),
        }
    }

    /// Whether Neovim runs with Terminal Rooster's setup: as the settings
    /// say, else unless the user has a configuration of their own.
    pub(crate) fn nvim_setup_on(&self) -> bool {
        setup_on(self.prefs.nvim_setup)
    }

    /// Has Neovim or Vim (or the editor command set) open file `id`, in a
    /// terminal in session `tab`'s folder. Finding it and writing its setup
    /// waits for the disk, so a thread does that, and looks at whether the
    /// file's languages have support; then [`App::editor_found`] starts it.
    fn find_editor(&mut self, id: DocId, tab: TabId, path: &Path) -> Task<Message> {
        let s = self.core.state();
        let Some(root) = s.tab(tab).map(|t| s.tab_working_dir(t)) else { return Task::none() };
        // Asked again while it is looked for: one editor is enough.
        if self.finding_editors.contains_key(&id) {
            return Task::none();
        }
        self.finding_editors.insert(id, (path.to_path_buf(), root.clone()));
        let found = move |found| Message::Editor(EditorMsg::EditorFound(id, found));
        if self.core.tab_machine(tab).is_remote() {
            // The host's own, over SSH.
            return Task::done(found(Ok(None)));
        }
        let (path, setting, setup) = (path.to_path_buf(), self.prefs.editor_command.clone(), self.prefs.nvim_setup);
        let usages = self.new_usages_file();
        lsp::nvim::want(self.nvim_settings(), self.nvim_colors());
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let use_setup = setup_on(setup);
            let mut with_setup = false;
            let write_setup = || {
                if !use_setup {
                    return None;
                }
                match lsp::nvim::prepare() {
                    Ok(init) => {
                        with_setup = true;
                        Some(init)
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "could not write Terminal Rooster's Neovim setup");
                        None
                    }
                }
            };
            let launch = external::launch_here(&setting, &path, &root, write_setup);
            let found = launch.map(|launch| {
                // Language support is the setup's: Neovim with another
                // configuration has none of it.
                let languages = if with_setup { lsp::for_file(&path) } else { Vec::new() };
                let folder = |file: &PathBuf| file.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok());
                let usages = usages.filter(|file| with_setup && folder(file));
                Some(Box::new(FoundEditor { launch, use_setup, languages, usages }))
            });
            let _ = tx.send_blocking(found);
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|_| Err("finding it stopped".into())) }, found)
    }

    /// The editor for file `id` was found (`None`: the one on its host), or
    /// can't be started: the banner says why.
    fn editor_found(&mut self, id: DocId, found: Result<Option<Box<FoundEditor>>, String>) -> Task<Message> {
        let Some(sought) = self.finding_editors.remove(&id) else { return Task::none() };
        let Some((tab, doc)) = self.doc(id) else { return Task::none() };
        let (path, unread) = (doc.path.clone(), matches!(doc.kind, DocKind::Loading));
        let s = self.core.state();
        let Some(root) = s.tab(tab).map(|t| s.tab_working_dir(t)) else { return Task::none() };
        if sought != (path.clone(), root.clone()) {
            // The file was renamed or its session moved meanwhile: what was
            // found would open the wrong one.
            return self.find_editor(id, tab, &path);
        }
        let found = match found {
            Ok(found) => found,
            Err(e) => {
                self.error = Some(format!("Can't open {} in an editor: {e}.", self.file_label(Some(tab), &path)));
                // It has nothing to show.
                if unread {
                    self.close_unstarted(id);
                }
                return Task::none();
            }
        };
        let line = self.go_to.remove(&id);
        let machine = self.core.tab_machine(tab);
        // A remote session's folder isn't here: ssh starts in this one's home.
        let home = || directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()).unwrap_or_default();
        let (mut launch, here, languages, usages) = match (found, &machine) {
            (Some(found), _) => {
                self.nvim_setup_now = found.use_setup;
                let launch = match line {
                    Some(line) => found.launch.at_line(line),
                    None => found.launch,
                };
                (launch, root, found.languages, found.usages)
            }
            (None, termroost_core::Machine::Remote(host)) => {
                let launch = external::launch_over_ssh(host.name(), &path, &root, line, host.is_windows());
                (launch, home(), Vec::new(), None)
            }
            (None, termroost_core::Machine::Local) => return Task::none(),
        };
        if let Some(file) = &usages {
            launch.env.push((lsp::usages::FILE_ENV.to_owned(), file.display().to_string()));
        }
        let handle = self.core.open_program_terminal(&here, launch.command, launch.env, GridSize::default());
        let wanted = self.languages_wanted(&languages);
        if let Some(doc) = self.doc_mut(id) {
            doc.kind = DocKind::Terminal { handle, name: launch.name, languages, usages };
        }
        // Saved as open in one from now on.
        self.open_files_dirty = true;
        // A file an agent asked for leaves the keyboard where the user has it.
        let focus = if self.agent_asked_for(id) { Task::none() } else { self.focus_shown(id) };
        Task::batch([focus, wanted])
    }

    /// Reads an open file again, to show what is on disk now.
    fn reload_doc(&mut self, id: DocId) -> Task<Message> {
        let Some((_, doc)) = self.doc(id) else { return Task::none() };
        let path = doc.path.clone();
        let machine = self.doc_machine(id);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(disk::read(&machine, &path));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|_| Err("reading it stopped".into())) }, move |r| {
            Message::Editor(EditorMsg::Reloaded(id, r))
        })
    }

    /// Whether any open file is shown in the built-in editor, as a picture
    /// or formatted (and so is compared with the disk now and then).
    pub(crate) fn has_files_to_check(&self) -> bool {
        let checked = |d: &&OpenFile| matches!(d.kind, DocKind::Text(_) | DocKind::Picture(_) | DocKind::Markdown(_));
        self.editors.values().flat_map(|f| &f.open).any(|d| checked(&d))
    }

    /// Looks at every open file on disk, on a thread.
    fn poll_disk(&mut self) -> Task<Message> {
        if self.disk_polling {
            return Task::none();
        }
        let files: Vec<(DocId, termroost_core::Machine, PathBuf, Stamp)> = self
            .editors
            .iter()
            .map(|(tab, f)| (self.core.tab_machine(*tab), f))
            // A host that isn't connected isn't asked (nor connected to) for this.
            .filter(|(machine, _)| self.machine_up(machine))
            .flat_map(|(machine, f)| f.open.iter().map(move |d| (machine.clone(), d)))
            .filter_map(|(machine, d)| match &d.kind {
                DocKind::Text(t) if !t.saving => Some((d.id, machine, d.path.clone(), t.disk)),
                DocKind::Picture(p) => Some((d.id, machine, d.path.clone(), p.file.stamp)),
                DocKind::Markdown(m) => Some((d.id, machine, d.path.clone(), m.file.stamp)),
                _ => None,
            })
            .collect();
        if files.is_empty() {
            return Task::none();
        }
        self.disk_polling = true;
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let checked = files.into_iter().map(|(id, machine, path, known)| {
                let now = disk::check(&machine, &path, &known);
                (id, known, now)
            });
            let _ = tx.send_blocking(checked.collect());
        });
        let checked = Task::perform(async move { rx.recv().await.unwrap_or_default() }, |c| {
            Message::Editor(EditorMsg::DiskChecked(c))
        });
        Task::batch([checked, self.poll_bases()])
    }

    /// The text of a file in the built-in editor changed, in whatever way.
    fn text_changed(&mut self, id: DocId) -> Task<Message> {
        if matches!(&self.editor_popup, Some(Popup { doc, kind: PopupKind::Completion(_), .. }) if *doc == id) {
            self.editor_popup = None;
        }
        self.refind(id);
        self.compare(id)
    }

    /// Closes a file; its session shows the file next to it, else its terminals.
    /// One never read (it could not be) gives the screen back to what it
    /// took it from. A terminal editor is ended.
    pub(crate) fn close_doc(&mut self, id: DocId) {
        self.open_files_dirty = true;
        if self.strip_menu == Some(MenuOf::Doc(id)) {
            self.strip_menu = None;
        }
        self.go_to.remove(&id);
        self.format_when_read.remove(&id);
        self.forget_find(id);
        let before = self.shown_before.remove(&id);
        if self.line_menu.as_ref().is_some_and(|m| m.place.doc == id) {
            self.line_menu = None;
        }
        if self.editor_popup.as_ref().is_some_and(|p| p.doc == id) {
            self.editor_popup = None;
        }
        let mut closed = None;
        for files in self.editors.values_mut() {
            let Some(i) = files.open.iter().position(|d| d.id == id) else { continue };
            let doc = files.open.remove(i);
            if files.shown == Some(id) {
                files.shown = match before.filter(|_| doc.is_unopened()) {
                    Some(before) => before.filter(|shown| files.open.iter().any(|d| d.id == *shown)),
                    None => files.open.get(i).or_else(|| files.open.last()).map(|d| d.id),
                };
            }
            closed = Some(doc);
            break;
        }
        self.lsp.forget(id);
        match closed {
            Some(OpenFile { kind: DocKind::Terminal { handle, usages, .. }, .. }) => {
                self.core.close_scratch_terminal(handle.pane());
                self.forget_usages(id, usages.as_deref());
            }
            Some(OpenFile { path, kind: DocKind::Text(_), .. }) => self.lsp_close(&path),
            Some(OpenFile { kind: DocKind::Map(mut map), .. }) => self.map_closed(&mut map),
            _ => {}
        }
    }

    /// Closes files, or starts to: Neovim and Vim are asked to quit, and
    /// one question asks what to do with all the files with unsaved changes.
    fn close_docs(&mut self, ids: Vec<DocId>) -> Task<Message> {
        let mut tasks = Vec::new();
        let mut unsaved = Vec::new();
        for id in ids {
            let Some((tab, doc)) = self.doc(id) else { continue };
            match &doc.kind {
                // Nothing to quit yet.
                DocKind::Terminal { handle, .. } if handle.starting_since().is_some() => {}
                DocKind::Terminal { handle, name, .. } if handle.exit_status().is_none() => {
                    // Its own `:qa`, so changes not saved in it keep it open
                    // (it says why); the file closes when it ends. Other
                    // editors are just ended.
                    if let Some(keys) = external::quit_keys(name) {
                        handle.write(keys);
                        tasks.push(quit_check(id));
                        continue;
                    }
                }
                _ if doc.modified() => {
                    unsaved.push((id, self.file_label(Some(tab), &doc.path)));
                    continue;
                }
                _ => {}
            }
            self.close_doc(id);
        }
        if unsaved.is_empty() {
            tasks.push(self.focus_active());
        } else {
            let (docs, names) = unsaved.into_iter().unzip();
            self.dialog = Some(Dialog::CloseFiles { docs, names });
        }
        Task::batch(tasks)
    }

    /// Closes the menu of a tab of the strip of open files, if one is open.
    pub(crate) fn close_strip_menu(&mut self) -> bool {
        self.strip_menu.take().is_some()
    }

    /// Writes a file with changes on a thread; `then_close` closes it after.
    /// Unless `force`, a file that changed on disk is not written over, and
    /// one without changes is not written at all.
    pub(crate) fn save_doc(&mut self, id: DocId, then_close: bool, force: bool) -> Task<Message> {
        let machine = self.doc_machine(id);
        let Some(OpenFile { path, kind: DocKind::Text(doc), .. }) = self.doc_mut(id) else { return Task::none() };
        doc.close_after_save |= then_close;
        if doc.saving {
            return Task::none();
        }
        if !doc.modified() && !force {
            if doc.close_after_save {
                self.close_doc(id);
                return self.focus_active();
            }
            return Task::none();
        }
        doc.saving = true;
        let bytes = text::encode(doc.content.lines().map(|l| l.text), doc.format);
        let version = doc.version;
        let known = doc.disk;
        let path = path.clone();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(disk::write(&machine, &path, &bytes, Some(&known), force));
        });
        Task::perform(
            async move { rx.recv().await.unwrap_or_else(|_| Err(SaveError::Io("writing it stopped".into()))) },
            move |r| Message::Editor(EditorMsg::Saved(id, version, r)),
        )
    }

    /// An id for a new open file.
    pub(crate) fn new_doc_id(&mut self) -> DocId {
        self.next_doc += 1;
        DocId(self.next_doc)
    }

    fn next_version(&mut self) -> u64 {
        self.next_version += 1;
        self.next_version
    }

    pub(crate) fn update_editor(&mut self, msg: EditorMsg) -> Task<Message> {
        match msg {
            EditorMsg::Show(id) => {
                self.editor_popup = None;
                if let Some(files) = self.session_files_mut() {
                    files.shown = id.filter(|id| files.open.iter().any(|d| d.id == *id));
                    self.open_files_dirty = true;
                }
                self.focus_active()
            }
            EditorMsg::Close(id) => {
                self.strip_menu = None;
                self.close_docs(vec![id])
            }
            EditorMsg::MoveTab { id, to } => {
                self.strip_menu = None;
                let Some(files) = self.session_files_mut() else { return Task::none() };
                let position = |id| files.open.iter().position(|doc| doc.id == id);
                if let (Some(from), Some(to)) = (position(id), position(to))
                    && from != to
                {
                    let doc = files.open.remove(from);
                    files.open.insert(to, doc);
                    self.open_files_dirty = true;
                    return self.focus_active();
                }
                Task::none()
            }
            EditorMsg::CloseBeside(tab, side) => {
                self.strip_menu = None;
                let Some(files) = self.session_files_mut() else { return Task::none() };
                let open: Vec<DocId> = files.open.iter().map(|d| d.id).collect();
                let Some(closing) = beside(&open, tab, side) else { return Task::none() };
                if files.shown.is_some_and(|id| closing.contains(&id)) {
                    files.shown = tab;
                    self.open_files_dirty = true;
                }
                self.close_docs(closing)
            }
            EditorMsg::Menu(menu) => {
                self.strip_menu = menu;
                Task::none()
            }
            EditorMsg::QuitCheck(id) => {
                let running = |d: &OpenFile| matches!(&d.kind, DocKind::Terminal { handle, .. } if handle.exit_status().is_none());
                let Some((tab, _)) = self.doc(id).filter(|(_, d)| running(d)) else { return Task::none() };
                if let Some(files) = self.editors.get_mut(&tab) {
                    files.shown = Some(id);
                    self.open_files_dirty = true;
                }
                if Some(tab) == self.active_tab_id() { self.focus_active() } else { Task::none() }
            }
            EditorMsg::Discard(ids) => {
                self.dialog = None;
                for id in ids {
                    self.close_doc(id);
                }
                self.focus_active()
            }
            EditorMsg::EditorFound(id, found) => self.editor_found(id, found),
            EditorMsg::ServersFound(id, found) => self.lsp_found(id, &found),
            EditorMsg::Loaded(id, Ok(FileText { decoded, stamp })) => {
                let version = self.next_version();
                if let Some(doc) = self.doc_mut(id) {
                    let mut content = code::Content::with_text(&decoded.text);
                    // It starts at the end of the text; files are read from the top.
                    code::to_start(&mut content);
                    doc.kind = DocKind::Text(Box::new(TextDoc {
                        content,
                        format: decoded.format,
                        indent: text::detect_indent(&decoded.text),
                        version,
                        saved_version: version,
                        saving: false,
                        close_after_save: false,
                        history: History::default(),
                        disk: stamp,
                        conflict: None,
                        compared: changes::Compared::default(),
                        synced: None,
                        problems: problems::Problems::default(),
                        occurrences: None,
                    }));
                }
                self.shown_before.remove(&id);
                let go = self.go_to.remove(&id).map_or_else(Task::none, |line| self.go_to_line(id, line));
                // A file an agent asked for leaves the keyboard where the
                // user has it: they may be typing.
                let focus = if self.agent_asked_for(id) { Task::none() } else { self.focus_shown(id) };
                // Asked meanwhile to be read formatted.
                let formatted = if self.format_when_read.remove(&id) { self.show_formatted(id) } else { Task::none() };
                Task::batch([focus, go, self.read_base(id), self.lsp_open(id), formatted])
            }
            EditorMsg::Loaded(id, Err(e)) => {
                let name = self.doc(id).map(|(tab, d)| self.file_label(Some(tab), &d.path));
                let refocus = self.on_screen(id) && !self.agent_asked_for(id);
                self.close_doc(id);
                if let Some(name) = name {
                    let why = format!("Can't open {name}: {e}.");
                    // An agent may have asked for it.
                    self.tell_unopened(id, &why);
                    self.error = Some(why);
                }
                if refocus { self.focus_active() } else { Task::none() }
            }
            EditorMsg::Action(id, action) => {
                // Whatever floats over the text is about where the cursor was,
                // and so is what is said under it.
                let completing = self.completion_for(id).is_some();
                self.editor_popup = None;
                if !matches!(action, Action::Scroll { .. }) {
                    self.lsp.note = None;
                }
                let version = self.next_version();
                let Some(doc) = self.text_mut(id) else { return Task::none() };
                match &action {
                    Action::Edit(edit) => {
                        let trigger = match edit {
                            Edit::Insert(c) => Some(Some(*c)),
                            Edit::Backspace if completing => Some(None),
                            _ => None,
                        };
                        let kind = history::Kind::of(edit);
                        doc.keep_for_undo(kind);
                        doc.content.perform(action);
                        doc.version = version;
                        let changed = self.text_changed(id);
                        if let Some(typed) = trigger {
                            self.queue_completion(id, typed, false);
                        }
                        return changed;
                    }
                    // Scrolling doesn't end what is being typed; moving the cursor does.
                    Action::Scroll { .. } => doc.content.perform(action),
                    _ => {
                        doc.history.close_step();
                        doc.content.perform(action);
                        self.follow_cursor(id);
                    }
                }
                Task::none()
            }
            EditorMsg::GoTo(id, line, step) => {
                let Some(doc) = self.text_mut(id) else { return Task::none() };
                let last = doc.content.line_count().saturating_sub(1);
                let line = line.min(last);
                let (at, next) = match step {
                    GoStep::Past => ((line + LINES_PAST).min(last), Some(GoStep::Above)),
                    GoStep::Above => (line.saturating_sub(LINES_ABOVE), Some(GoStep::On)),
                    GoStep::On => (line, None),
                };
                // On it: where a language server said, else at the start of
                // its text, past the indent.
                let column = match next {
                    None => {
                        let text = self.text_mut(id).and_then(|d| d.content.line(at)).map(|l| l.text.into_owned());
                        let text = text.unwrap_or_default();
                        let named = self.lsp.take_column(id, &text);
                        named.unwrap_or(text.len() - text.trim_start().len())
                    }
                    Some(_) => 0,
                };
                let Some(doc) = self.text_mut(id) else { return Task::none() };
                doc.history.close_step();
                doc.content.set_cursor(Position { line: at, column });
                // The next step once this one is laid out, which happens
                // before the next message.
                match next {
                    Some(next) => Task::done(Message::Editor(EditorMsg::GoTo(id, line, next))),
                    None => {
                        self.follow_cursor(id);
                        Task::none()
                    }
                }
            }
            EditorMsg::Indent(id, back) => {
                let version = self.next_version();
                if let Some(doc) = self.text_mut(id) {
                    let before = Snapshot::of(&doc.content, doc.version);
                    if indent(doc, back) {
                        doc.history.push(before);
                        doc.history.edited(history::Kind::Single, Instant::now());
                        doc.version = version;
                    }
                }
                self.text_changed(id)
            }
            EditorMsg::Undo(id) | EditorMsg::Redo(id) => {
                let undo = matches!(msg, EditorMsg::Undo(_));
                if let Some(doc) = self.text_mut(id) {
                    let current = Snapshot::of(&doc.content, doc.version);
                    let target = if undo { doc.history.undo(current) } else { doc.history.redo(current) };
                    if let Some(target) = target {
                        target.restore(&mut doc.content);
                        // Back at the saved text, the file shows as unchanged again.
                        doc.version = target.version;
                    }
                }
                self.text_changed(id)
            }
            EditorMsg::Save(id) | EditorMsg::SaveAnyway(id) => {
                let force = matches!(msg, EditorMsg::SaveAnyway(_));
                if force {
                    self.dialog = None;
                }
                if let Some(doc) = self.text_mut(id) {
                    doc.history.close_step();
                }
                Task::batch([self.save_doc(id, false, force), self.focus_active()])
            }
            EditorMsg::Saved(id, version, result) => {
                let name = self.doc(id).map(|(tab, d)| self.file_label(Some(tab), &d.path)).unwrap_or_default();
                let Some(doc) = self.text_mut(id) else { return Task::none() };
                doc.saving = false;
                match result {
                    Ok(stamp) => {
                        doc.saved_version = version;
                        doc.disk = stamp;
                        doc.conflict = None;
                        let close = doc.close_after_save;
                        self.lsp_saved(id);
                        if close {
                            self.close_doc(id);
                            return self.focus_active();
                        }
                    }
                    Err(SaveError::Conflict) => {
                        doc.close_after_save = false;
                        self.dialog = Some(Dialog::SaveConflict { doc: id, name });
                    }
                    Err(SaveError::Io(e)) => {
                        doc.close_after_save = false;
                        self.error = Some(format!("Could not save {name}: {e}"));
                    }
                }
                Task::none()
            }
            EditorMsg::DiskPoll => self.poll_disk(),
            EditorMsg::DiskChecked(checked) => {
                self.disk_polling = false;
                let mut reload = Vec::new();
                let mut reload_pictures = Vec::new();
                let mut reload_markdown = Vec::new();
                for (id, known, now) in checked {
                    if let Some(m) = self.markdown_mut(id) {
                        if m.file.stamp != known {
                            continue;
                        }
                        match now {
                            OnDisk::Same(stamp) => {
                                m.file.stamp = stamp;
                                m.deleted = false;
                            }
                            OnDisk::Changed(stamp) => {
                                // Read once per change.
                                m.file.stamp = stamp;
                                m.deleted = false;
                                reload_markdown.push(id);
                            }
                            OnDisk::Deleted => m.deleted = true,
                            OnDisk::Unreadable => {}
                        }
                        continue;
                    }
                    if let Some(p) = self.picture_mut(id) {
                        if p.file.stamp != known {
                            continue;
                        }
                        match now {
                            OnDisk::Same(stamp) => {
                                p.file.stamp = stamp;
                                p.deleted = false;
                            }
                            OnDisk::Changed(stamp) => {
                                // Read once per change, however long decoding takes.
                                p.file.stamp = stamp;
                                p.deleted = false;
                                reload_pictures.push(id);
                            }
                            OnDisk::Deleted => p.deleted = true,
                            OnDisk::Unreadable => {}
                        }
                        continue;
                    }
                    let Some(doc) = self.text_mut(id) else { continue };
                    // Saved or reloaded meanwhile: this look is out of date.
                    if doc.saving || doc.disk != known {
                        continue;
                    }
                    match disk::react(doc.modified(), now) {
                        Reaction::Keep(stamp) => {
                            doc.disk = stamp;
                            // Back after being deleted, unchanged.
                            if doc.conflict == Some(Conflict::Deleted) {
                                doc.conflict = None;
                            }
                        }
                        Reaction::Reload => reload.push(id),
                        Reaction::Ask(stamp) => doc.conflict = Some(Conflict::Changed(stamp)),
                        Reaction::Deleted => doc.conflict = Some(Conflict::Deleted),
                        Reaction::Nothing => {}
                    }
                }
                let pictures: Vec<_> = reload_pictures
                    .into_iter()
                    .filter_map(|id| Some((id, self.doc(id)?.1.path.clone())))
                    .map(|(id, path)| self.read_picture_as(id, path, EditorMsg::PictureReloaded))
                    .collect();
                let markdown: Vec<_> = reload_markdown
                    .into_iter()
                    .filter_map(|id| Some((id, self.doc(id)?.1.path.clone())))
                    .map(|(id, path)| self.read_markdown(id, path, EditorMsg::MarkdownReloaded))
                    .collect();
                Task::batch(reload.into_iter().map(|id| self.reload_doc(id)).chain(pictures).chain(markdown))
            }
            EditorMsg::Reload(id) => {
                self.dialog = None;
                Task::batch([self.reload_doc(id), self.focus_active()])
            }
            EditorMsg::Reloaded(id, Ok(file)) => {
                let version = self.next_version();
                if let Some(doc) = self.text_mut(id) {
                    doc.replace_text(file, version);
                }
                self.text_changed(id)
            }
            EditorMsg::Reloaded(id, Err(e)) => {
                let name = self.doc(id).map(|(tab, d)| self.file_label(Some(tab), &d.path)).unwrap_or_default();
                self.error = Some(format!("Can't read {name} again: {e}."));
                Task::none()
            }
            EditorMsg::KeepMine(id) => {
                if let Some(doc) = self.text_mut(id)
                    && let Some(Conflict::Changed(stamp)) = doc.conflict.take()
                {
                    // Asked again only if it changes again.
                    doc.disk = stamp;
                }
                self.focus_active()
            }
            EditorMsg::PictureLoaded(id, Ok(file)) => {
                self.shown_before.remove(&id);
                if let Some(doc) = self.doc_mut(id).filter(|d| matches!(d.kind, DocKind::Loading)) {
                    doc.kind = DocKind::Picture(Box::new(PictureDoc { file, zoom: Zoom::default(), deleted: false }));
                    // Kept as a picture across a restart, even if it was kept while being read.
                    self.open_files_dirty = true;
                }
                Task::none()
            }
            EditorMsg::MediaLoaded(id, Ok(info)) => return self.media_loaded(id, info),
            EditorMsg::Media(id, action) => self.update_media(id, action),
            EditorMsg::MediaTick => self.media_tick(),
            EditorMsg::PictureLoaded(id, Err(e)) | EditorMsg::MediaLoaded(id, Err(e)) => {
                let Some((tab, doc)) = self.doc(id) else { return Task::none() };
                let name = self.file_label(Some(tab), &doc.path);
                // An SVG that can't be drawn opens as text, to be put right.
                if picture::has_text(&doc.path) {
                    self.error = Some(format!("Can't show {name} as a picture: {e}."));
                    return self.open_as_text(id);
                }
                let refocus = self.on_screen(id) && !self.agent_asked_for(id);
                self.close_doc(id);
                let why = format!("Can't open {name}: {e}.");
                self.tell_unopened(id, &why);
                self.error = Some(why);
                if refocus { self.focus_active() } else { Task::none() }
            }
            EditorMsg::PictureReloaded(id, result) => {
                match (self.picture_mut(id), result) {
                    // Same zoom, so a picture an agent keeps changing can be watched.
                    (Some(p), Ok(file)) => p.file = file,
                    // Likely read while still being written: the change that
                    // finishes it is read too, and until then the last good
                    // picture is better than an error.
                    (Some(_), Err(e)) => tracing::debug!("picture not read again: {e}"),
                    (None, _) => {}
                }
                Task::none()
            }
            EditorMsg::Zoom(id, zoom) => {
                if let Some(p) = self.picture_mut(id) {
                    p.zoom = zoom;
                }
                Task::none()
            }
            EditorMsg::AsText(id) => self.show_as_text(id),
            EditorMsg::AsPicture(id) => self.show_as_picture(id),
            EditorMsg::MarkdownLoaded(id, Ok(file)) => {
                self.shown_before.remove(&id);
                self.format_when_read.remove(&id);
                // Formatted, it has no lines to go to.
                self.go_to.remove(&id);
                if let Some(doc) = self.doc_mut(id).filter(|d| matches!(d.kind, DocKind::Loading)) {
                    doc.kind = DocKind::Markdown(Box::new(MarkdownDoc { file, deleted: false }));
                    // Kept formatted across a restart, even if it was kept while being read.
                    self.open_files_dirty = true;
                }
                Task::none()
            }
            EditorMsg::MarkdownLoaded(id, Err(e)) => {
                self.format_when_read.remove(&id);
                let Some((tab, doc)) = self.doc(id) else { return Task::none() };
                let name = self.file_label(Some(tab), &doc.path);
                // It was open before (as text, or before a restart): it
                // stays, as text, which says for itself whether it can be read.
                if !self.shown_before.contains_key(&id) {
                    self.error = Some(format!("Can't read {name} formatted: {e}."));
                    return self.open_as_text(id);
                }
                let why = format!("Can't open {name}: {e}.");
                let refocus = self.on_screen(id) && !self.agent_asked_for(id);
                self.close_doc(id);
                self.tell_unopened(id, &why);
                self.error = Some(why);
                if refocus { self.focus_active() } else { Task::none() }
            }
            EditorMsg::MarkdownReloaded(id, result) => {
                match (self.markdown_mut(id), result) {
                    // Where it is scrolled to stays, so it can be read as it is written.
                    (Some(m), Ok(file)) => m.file = file,
                    // Likely read while still being written: the change that
                    // finishes it is read too.
                    (Some(_), Err(e)) => tracing::debug!("markdown not read again: {e}"),
                    (None, _) => {}
                }
                Task::none()
            }
            EditorMsg::AsMarkdown(id) => self.show_formatted(id),
            EditorMsg::MarkdownLink(id, url) => self.follow_markdown_link(id, &url),
            EditorMsg::LinkOpened(Ok(())) => Task::none(),
            EditorMsg::LinkOpened(Err(e)) => {
                self.error = Some(format!("Could not open the link: {e}"));
                Task::none()
            }
            EditorMsg::LineNumbers(on) => {
                self.prefs.line_numbers = on;
                self.mark_prefs();
                Task::none()
            }
            EditorMsg::Minimap(on) => {
                self.prefs.minimap = on;
                self.mark_prefs();
                Task::none()
            }
            EditorMsg::Theme(theme) => {
                self.prefs.code_theme = theme;
                self.mark_prefs();
                self.sync_nvim_setup();
                Task::none()
            }
            EditorMsg::Server(incoming) => self.lsp_incoming(incoming),
            EditorMsg::CompleteAfterTyping(id, version) => {
                self.request_completion(id, version);
                Task::none()
            }
            EditorMsg::StepCompletion(id, rows) => {
                self.step_completion(id, rows);
                Task::none()
            }
            EditorMsg::AcceptCompletion(id, index) => self.accept_completion(id, index),
            EditorMsg::SyncServers => {
                self.lsp_sync();
                Task::none()
            }
            EditorMsg::ServersTick => {
                self.lsp.hub.tick();
                Task::none()
            }
            EditorMsg::JumpTo(id, index) => {
                let place = match &self.editor_popup {
                    Some(Popup { doc, kind: menu::PopupKind::Places(places), .. }) if *doc == id => {
                        places.get(index).cloned()
                    }
                    _ => None,
                };
                place.map_or_else(Task::none, |place| self.jump_to(id, place))
            }
            EditorMsg::RenameInput(typed) => {
                if let Some(Popup { kind: menu::PopupKind::Rename { name, .. }, .. }) = &mut self.editor_popup {
                    *name = typed;
                }
                Task::none()
            }
            EditorMsg::RenameSubmit => self.submit_rename(),
            EditorMsg::UsagesRead { doc, at, asked, usages, places } => {
                self.usages_read(doc, at, asked, usages, places)
            }
            EditorMsg::GoToProblem(id, index) => Task::batch([self.go_to_problem(id, index), self.focus_active()]),
            EditorMsg::ToggleProblems => self.toggle_problems(),
            EditorMsg::Said(id, said) => {
                if self.doc(id).is_some() {
                    self.lsp.note = Some((id, said));
                }
                Task::none()
            }
            EditorMsg::RightPress(id, pointed) => self.editor_right_press(id, pointed),
            EditorMsg::ClosePopup => {
                self.editor_popup = None;
                Task::none()
            }
            EditorMsg::Run(id, action) => self.run_editor_action(id, action),
            EditorMsg::Pasted(id, text) => self.editor_pasted(id, text),
            EditorMsg::Find(m) => self.update_find(m),
            EditorMsg::Shortcuts => self.open_editor_shortcuts(),
            EditorMsg::Bases(bases) => {
                Task::batch(bases.into_iter().map(|(id, base)| self.set_base(id, base)).collect::<Vec<_>>())
            }
            EditorMsg::Compared(id, version, commit, lines) => self.compared(id, version, commit, lines),
        }
    }
}

/// How long Neovim or Vim gets to quit before the refusal is shown.
const QUIT_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// [`EditorMsg::QuitCheck`] once Neovim or Vim had time to quit.
/// The tabs on `side` of tab `tab` among the `open` files, in order (the
/// terminals' tab, `None`, is left of them all); `None` if `tab` is closed.
fn beside(open: &[DocId], tab: Option<DocId>, side: Side) -> Option<Vec<DocId>> {
    let at = match tab {
        Some(id) => Some(open.iter().position(|d| *d == id)?),
        None => None,
    };
    let keep = |i: usize| match (side, at) {
        (Side::Left, None) => true,
        (_, None) => false,
        (Side::Left, Some(at)) => i >= at,
        (Side::Right, Some(at)) => i <= at,
        (Side::Both, Some(at)) => i == at,
    };
    Some(open.iter().enumerate().filter(|&(i, _)| !keep(i)).map(|(_, d)| *d).collect())
}

fn quit_check(id: DocId) -> Task<Message> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        std::thread::sleep(QUIT_WAIT);
        let _ = tx.send_blocking(());
    });
    Task::perform(async move { rx.recv().await.ok() }, move |_| Message::Editor(EditorMsg::QuitCheck(id)))
}

/// Tab inserts the file's indent at the cursor (replacing a selection);
/// Shift+Tab takes one level off the start of the cursor's line. Whether
/// the text changed.
fn indent(doc: &mut TextDoc, back: bool) -> bool {
    let at = doc.content.cursor().position;
    let line = doc.content.line(at.line).map(|l| l.text.into_owned()).unwrap_or_default();
    if !back {
        let unit = doc.indent.unit(text::char_column(&line, at.column));
        doc.content.perform(Action::Edit(Edit::Paste(Arc::new(unit))));
        return true;
    }
    let n = doc.indent.outdent_len(&line);
    if n == 0 {
        return false;
    }
    let start = Position { line: at.line, column: 0 };
    doc.content.move_to(Cursor { position: start, selection: Some(Position { line: at.line, column: n }) });
    doc.content.perform(Action::Edit(Edit::Delete));
    doc.content
        .move_to(Cursor { position: Position { line: at.line, column: at.column.saturating_sub(n) }, selection: None });
    true
}

#[cfg(test)]
pub(crate) mod tests {
    use termroost_core::{Command, Outcome};

    use super::*;
    use crate::files::FilesMsg;

    /// An app on a database of its own in `dir`, with one project selected,
    /// in the folder `root`, whose terminal runs a program that only waits.
    pub(crate) fn app_with_a_project(dir: &Path, root: &Path) -> App {
        let agents = dir.join("agent-homes");
        let config = termroost_core::Config {
            data_dir: Some(dir.join("data")),
            agent_homes: termroost_core::AgentHomes {
                claude: agents.join("claude"),
                codex: agents.join("codex"),
                grok: agents.join("grok"),
                antigravity: agents.join("antigravity"),
                vibe: agents.join("vibe"),
            },
            ..Default::default()
        };
        let mut core = termroost_core::Core::open(config).unwrap();
        let waits = if cfg!(windows) { "cmd /c more" } else { "sh -c \"exec cat\"" };
        core.dispatch(Command::SetDefaultShell(Some(waits.into()))).unwrap();
        let created = Command::CreateProject { name: "p".into(), working_dir: root.into(), shell: None, host: None };
        let Ok(Outcome::Project(_)) = core.dispatch(created) else { panic!("no project") };
        App::new(core, None).0
    }

    /// A terminal editor that says which file it was given, and stays.
    #[cfg(unix)]
    fn app_with_a_saying_editor(dir: &Path, root: &Path) -> App {
        let mut app = app_with_a_project(dir, root);
        app.prefs.file_editor = FileEditor::Terminal;
        app.prefs.editor_command = "sh -c \"echo given $0; exec cat\"".into();
        app
    }

    /// What the terminal editor shown says it was given.
    #[cfg(unix)]
    fn given(app: &App) -> String {
        let pane = app.shown_editor_pane().expect("a terminal editor is shown");
        let until = Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let text = app.handle_of(pane).unwrap().with_content(|c| c.text());
            if let Some(line) = text.lines().find_map(|l| l.trim().strip_prefix("given ")) {
                return line.to_owned();
            }
            assert!(Instant::now() < until, "nothing said:\n{text}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_renamed_or_left_behind_while_its_editor_is_looked_for_opens_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let mut app = app_with_a_saying_editor(dir.path(), &root);

        let finding = app.open_file(root.join("a.txt"));
        let _ = app.follow_moved_docs(&root.join("a.txt"), &root.join("b.txt"));
        crate::run_task(&mut app, finding);
        assert_eq!(given(&app), "b.txt");

        // The file isn't in the folder the session is in by then.
        let finding = app.open_file(root.join("c.txt"));
        let tab = app.active_tab_id().unwrap();
        app.dispatch(Command::RelocateTab { tab, working_dir: elsewhere }).unwrap();
        crate::run_task(&mut app, finding);
        assert_eq!(given(&app), root.join("c.txt").display().to_string());
        assert!(app.finding_editors.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_asked_for_twice_gets_one_terminal_editor_and_is_saved_as_open_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with_a_saying_editor(dir.path(), dir.path());
        let drawing = dir.path().join("drawing.svg");
        std::fs::write(&drawing, r#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"/>"#).unwrap();
        let reading = app.open_file(drawing);
        crate::run_task(&mut app, reading);
        let id = app.shown_doc().unwrap().id;
        assert!(matches!(app.shown_doc().unwrap().kind, DocKind::Picture(_)));

        let first = app.update(Message::Editor(EditorMsg::AsText(id)));
        let second = app.update(Message::Editor(EditorMsg::AsText(id)));
        // Saved in between: as it will be.
        assert!(app.take_open_files_value().unwrap().contains(r#""terminal":true"#));
        crate::run_task(&mut app, first);
        let pane = app.shown_editor_pane().unwrap();
        crate::run_task(&mut app, second);
        assert_eq!(app.shown_editor_pane(), Some(pane), "the same one");
        let other = app.core.open_scratch_terminal(dir.path(), None).pane();
        assert_eq!(other.0, pane.0 - 1, "no terminal was made in between");
        assert!(app.take_open_files_value().unwrap().contains(r#""terminal":true"#));
    }

    #[test]
    fn a_chosen_theme_colors_the_editor_and_the_diffs_of_its_tone() {
        use super::code_theme::CodeTheme;

        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with_a_project(dir.path(), dir.path());
        let dark = app.theme().extended_palette().is_dark;
        let usual = CodeTheme::default_for(dark);
        assert_eq!((app.code_theme(), app.code_page(), app.diff_theme()), (usual, None, usual));

        let (same, other) = (CodeTheme::Dracula, CodeTheme::SolarizedLight);
        let (same, other) = if dark { (same, other) } else { (other, same) };
        let _ = app.update(Message::Editor(EditorMsg::Theme(Some(same))));
        assert_eq!((app.code_theme(), app.code_page(), app.diff_theme()), (same, Some(same.page()), same));
        let _ = app.update(Message::Editor(EditorMsg::Theme(Some(other))));
        assert_eq!((app.code_theme(), app.code_page()), (other, Some(other.page())));
        assert_eq!(app.diff_theme(), usual, "diffs are on the interface's background");

        let saved = serde_json::to_string(&app.prefs).unwrap();
        assert!(saved.contains(&format!(r#""code_theme":"{}""#, other.id())), "{saved}");
        assert_eq!(serde_json::from_str::<crate::app::Prefs>(&saved).unwrap().code_theme, Some(other));
        let _ = app.update(Message::Editor(EditorMsg::Theme(None)));
        assert_eq!((app.code_theme(), app.code_page()), (usual, None));
    }

    #[test]
    fn the_minimap_is_on_until_the_settings_turn_it_off() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with_a_project(dir.path(), dir.path());
        assert!(app.prefs.minimap);
        assert!(serde_json::from_str::<crate::app::Prefs>("{}").unwrap().minimap, "also for settings saved before it");

        // The settings have a switch for it.
        let _ = app.update(Message::OpenSettings);
        let fonts = crate::theme::FONTS.iter().map(|font| std::borrow::Cow::Borrowed(*font)).collect();
        let settings = iced::Settings { default_font: crate::theme::UI, fonts, ..iced::Settings::default() };
        let mut ui = iced_test::Simulator::with_size(settings, iced::Size::new(1250.0, 1500.0), app.view());
        assert!(ui.find("Minimap").is_ok());
        drop(ui);

        let _ = app.update(Message::Editor(EditorMsg::Minimap(false)));
        assert!(!app.prefs.minimap);
        let saved = serde_json::to_string(&app.prefs).unwrap();
        assert!(saved.contains(r#""minimap":false"#), "{saved}");
    }

    #[test]
    fn neovim_gets_the_chosen_theme_or_the_terminals_page() {
        use super::code_theme::CodeTheme;

        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with_a_project(dir.path(), dir.path());
        // None chosen: the terminal's page, under the code colors for its tone.
        let terminal = app.terminal_theme().terminal;
        let colors = app.nvim_colors()();
        assert!(!colors.page && colors.plugin.is_none());
        assert_eq!(
            (colors.background, colors.foreground),
            (terminal.background.to_string(), terminal.foreground.to_string())
        );
        assert_eq!(colors.name, CodeTheme::default_for(colors.dark).name());

        let _ = app.update(Message::Editor(EditorMsg::Theme(Some(CodeTheme::SolarizedLight))));
        let colors = app.nvim_colors()();
        assert_eq!(colors, CodeTheme::SolarizedLight.for_neovim(None));
        assert!(colors.page && !colors.dark);

        // A colorscheme no plugin has is none, and the editor's colors stay.
        let _ = app.update(Message::NvimTheme(Some("no-such-colorscheme".into())));
        assert_eq!(app.prefs.nvim_theme.as_deref(), Some("no-such-colorscheme"));
        assert_eq!(app.nvim_colors()(), CodeTheme::SolarizedLight.for_neovim(None));
        let _ = app.update(Message::NvimTheme(None));
        assert_eq!(app.prefs.nvim_theme, None);
    }

    #[test]
    fn a_markdown_file_is_read_formatted_edited_as_text_and_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        let readme = root.join("README.md");
        std::fs::write(&readme, "# Title\n\nSee [the guide](docs/guide.md).\n").unwrap();
        std::fs::write(root.join("docs/guide.md"), "# Guide\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let local = termroost_core::Machine::Local;
        let read = |p: &Path| markdown::read(&termroost_core::Machine::Local, p);
        let kind = |app: &App, id| match &app.doc(id).unwrap().1.kind {
            DocKind::Loading => "loading",
            DocKind::Markdown(_) => "formatted",
            DocKind::Text(_) => "text",
            _ => "other",
        };
        let blocks = |app: &App, id| match &app.doc(id).unwrap().1.kind {
            DocKind::Markdown(m) => m.file.items.len(),
            _ => panic!("not formatted"),
        };

        // From the file's menu; kept formatted across a restart.
        let _ = app.update(Message::Files(FilesMsg::ReadFormatted(readme.clone())));
        let id = app.session_files().unwrap().shown.unwrap();
        assert_eq!(kind(&app, id), "loading");
        let _ = app.update(Message::Editor(EditorMsg::MarkdownLoaded(id, read(&readme))));
        assert_eq!((kind(&app, id), blocks(&app, id)), ("formatted", 2));
        assert!(app.take_open_files_value().unwrap().contains(r#""markdown":true"#));
        assert!(!app.shown_doc().unwrap().goes_to_lines());

        // Edited as text, and read formatted again once saved.
        let _ = app.update(Message::Editor(EditorMsg::AsText(id)));
        assert_eq!(kind(&app, id), "loading");
        let _ = app.update(Message::Editor(EditorMsg::Loaded(id, disk::read(&local, &readme))));
        assert_eq!(kind(&app, id), "text");
        let _ = app.update(Message::Editor(EditorMsg::Action(id, Action::Edit(Edit::Insert('x')))));
        let _ = app.update(Message::Editor(EditorMsg::AsMarkdown(id)));
        let _ = app.update(Message::Files(FilesMsg::ReadFormatted(readme.clone())));
        assert_eq!(kind(&app, id), "text", "its changes would not show");
        assert!(app.error.take().is_some_and(|e| e.contains("save it")));
        // The changes are let go: what is on disk again.
        let _ = app.update(Message::Editor(EditorMsg::Reloaded(id, disk::read(&local, &readme))));
        let _ = app.update(Message::Files(FilesMsg::ReadFormatted(readme.clone())));
        assert_eq!(kind(&app, id), "loading");
        let _ = app.update(Message::Editor(EditorMsg::MarkdownLoaded(id, read(&readme))));
        assert_eq!(app.session_files().unwrap().open.len(), 1, "the same tab, not another");

        // Written to on disk: read again; deleted: said so.
        let DocKind::Markdown(m) = &app.doc(id).unwrap().1.kind else { panic!() };
        let known = m.file.stamp;
        std::fs::write(&readme, "# Title\n\nMore.\n\n- a\n- b\n").unwrap();
        let now = disk::check(&local, &readme, &known);
        let _ = app.update(Message::Editor(EditorMsg::DiskChecked(vec![(id, known, now)])));
        let _ = app.update(Message::Editor(EditorMsg::MarkdownReloaded(id, read(&readme))));
        assert_eq!(blocks(&app, id), 3);
        let DocKind::Markdown(m) = &app.doc(id).unwrap().1.kind else { panic!() };
        let known = m.file.stamp;
        std::fs::remove_file(&readme).unwrap();
        let now = disk::check(&local, &readme, &known);
        let _ = app.update(Message::Editor(EditorMsg::DiskChecked(vec![(id, known, now)])));
        assert!(matches!(&app.doc(id).unwrap().1.kind, DocKind::Markdown(m) if m.deleted));

        // Its links: within the page nowhere, to another Markdown file formatted.
        let _ = app.update(Message::Editor(EditorMsg::MarkdownLink(id, "#title".into())));
        assert_eq!(app.session_files().unwrap().shown, Some(id));
        let _ = app.update(Message::Editor(EditorMsg::MarkdownLink(id, "docs/guide.md".into())));
        let guide = app.session_files().unwrap().shown.unwrap();
        assert_eq!(app.doc(guide).unwrap().1.path, root.join("docs/guide.md"));
        assert_eq!(kind(&app, guide), "loading");
        let _ = app.update(Message::Editor(EditorMsg::MarkdownLoaded(guide, Err("gone".into()))));
        assert!(app.doc(guide).is_none(), "one that can't be read closes");
        assert!(app.error.take().is_some_and(|e| e.contains("Can't open") && e.contains("gone")));
    }

    #[test]
    fn reading_formatted_waits_for_a_file_being_read_and_never_loses_its_tab() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let readme = root.join("README.md");
        std::fs::write(&readme, "# Title\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let local = termroost_core::Machine::Local;
        let kind = |app: &App, id| match &app.doc(id).map(|(_, d)| &d.kind) {
            None => "closed",
            Some(DocKind::Loading) => "loading",
            Some(DocKind::Markdown(_)) => "formatted",
            Some(DocKind::Text(_)) => "text",
            Some(_) => "other",
        };

        // Asked while it is still being read as text, at a line: formatted
        // once read, and the line forgotten.
        let _ = app.open_file_at(readme.clone(), Some(3));
        let id = app.session_files().unwrap().shown.unwrap();
        let _ = app.update(Message::Files(FilesMsg::ReadFormatted(readme.clone())));
        assert_eq!(kind(&app, id), "loading");
        let _ = app.update(Message::Editor(EditorMsg::Loaded(id, disk::read(&local, &readme))));
        assert_eq!(kind(&app, id), "loading", "read again, formatted");
        let _ = app.update(Message::Editor(EditorMsg::MarkdownLoaded(id, markdown::read(&local, &readme))));
        assert_eq!(kind(&app, id), "formatted");
        assert!(!app.go_to.contains_key(&id) && app.format_when_read.is_empty());

        // Open as text, it can't be read formatted after all: it stays, as text.
        let _ = app.update(Message::Editor(EditorMsg::AsText(id)));
        let _ = app.update(Message::Editor(EditorMsg::Loaded(id, disk::read(&local, &readme))));
        let _ = app.update(Message::Editor(EditorMsg::AsMarkdown(id)));
        let _ = app.update(Message::Editor(EditorMsg::MarkdownLoaded(id, Err("the host went away".into()))));
        assert_eq!(kind(&app, id), "loading", "read as text again");
        assert!(app.error.take().is_some_and(|e| e.contains("formatted") && e.contains("the host went away")));
        let _ = app.update(Message::Editor(EditorMsg::Loaded(id, disk::read(&local, &readme))));
        assert_eq!(kind(&app, id), "text");

        // One opened to be read formatted that can't be read closes, as files do.
        let _ = app.update(Message::Files(FilesMsg::ReadFormatted(root.join("gone.md"))));
        let gone = app.session_files().unwrap().shown.unwrap();
        let _ = app.update(Message::Editor(EditorMsg::MarkdownLoaded(gone, Err("not found".into()))));
        assert_eq!(kind(&app, gone), "closed");
        assert_eq!(app.session_files().unwrap().shown, Some(id), "what was shown before shows again");
    }

    #[test]
    fn a_link_with_dots_shows_the_file_open_already() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        let readme = root.join("README.md");
        std::fs::write(&readme, "# Title\n").unwrap();
        std::fs::write(root.join("docs/guide.md"), "[back](../README.md)\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let readme_id = open(&mut app, &readme);
        let _ = app.update(Message::Files(FilesMsg::ReadFormatted(root.join("docs/guide.md"))));
        let guide = app.session_files().unwrap().shown.unwrap();
        let _ = app.update(Message::Editor(EditorMsg::MarkdownLink(guide, "../README.md".into())));
        assert_eq!(app.session_files().unwrap().shown, Some(readme_id));
        assert_eq!(app.session_files().unwrap().open.len(), 2, "no second README");
    }

    /// Opens file `path` in the visible session, read as from the Files tab.
    pub(crate) fn open(app: &mut App, path: &Path) -> DocId {
        let _ = app.open_file(path.to_path_buf());
        let id = app.session_files().unwrap().shown.unwrap();
        let _ = app.update(Message::Editor(EditorMsg::Loaded(id, disk::read(&termroost_core::Machine::Local, path))));
        let servers = app.lsp.hub.look_up()(path);
        let _ = app.update(Message::Editor(EditorMsg::ServersFound(id, Box::new(servers))));
        id
    }

    /// The file on screen once it is read and its cursor has gone to `line`
    /// (which tests have to name: the steps there are sent as tasks, and
    /// tests run none), a step at a time as the editor lays out each.
    pub(crate) fn arrive(app: &mut App, line: usize) -> (PathBuf, Position) {
        let shown = app.shown_doc().unwrap();
        let (id, path) = (shown.id, shown.path.clone());
        if matches!(shown.kind, DocKind::Loading) {
            assert_eq!(app.go_to.get(&id), Some(&(line as u32 + 1)), "the line waits for the file to be read");
            let _ =
                app.update(Message::Editor(EditorMsg::Loaded(id, disk::read(&termroost_core::Machine::Local, &path))));
        }
        for step in [GoStep::Past, GoStep::Above, GoStep::On] {
            let _ = app.update(Message::Editor(EditorMsg::GoTo(id, line, step)));
        }
        (path, app.text_mut(id).unwrap().content.cursor().position)
    }

    #[test]
    fn files_of_a_deleted_folder_close_unless_they_have_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(root.join("src")).unwrap();
        for file in ["src/a.rs", "src/b.rs", "notes.md"] {
            std::fs::write(root.join(file), "x\n").unwrap();
        }
        let mut app = app_with_a_project(dir.path(), &root);
        // Opened and read, as from the Files tab.
        let mut open = |file: &str| {
            let path = root.join(file);
            let _ = app.open_file(path.clone());
            let id = app.session_files().unwrap().shown.unwrap();
            let _ =
                app.update(Message::Editor(EditorMsg::Loaded(id, disk::read(&termroost_core::Machine::Local, &path))));
            id
        };
        let (_a, b, notes) = (open("src/a.rs"), open("src/b.rs"), open("notes.md"));
        let _ = app.update(Message::Editor(EditorMsg::Action(b, Action::Edit(Edit::Insert('y')))));

        let src = root.join("src");
        // A name being typed is let go: Enter is the question's.
        let _ = app.update(Message::Files(FilesMsg::Rename { path: root.join("notes.md"), is_dir: false }));
        let _ = app.update(Message::Files(FilesMsg::AskDelete { path: src.clone(), is_dir: true }));
        assert!(matches!(&app.dialog, Some(Dialog::DeleteFile { path, .. }) if *path == src), "asked first");
        assert!(!app.cancel_naming(), "no name is being typed any more");
        let _ = app.update(Message::DialogCancel);
        assert!(app.dialog.is_none());
        assert_eq!(app.session_files().unwrap().open.len(), 3, "nothing is deleted");

        // As when the system's bin has taken the folder.
        let gone = Ok(crate::file_delete::Gone::Binned);
        let binned = FilesMsg::Deleted { path: src, is_dir: true, for_good: false, result: gone };
        let _ = app.update(Message::Files(binned));
        let left: Vec<DocId> = app.session_files().unwrap().open.iter().map(|d| d.id).collect();
        assert_eq!(left, [b, notes], "a.rs closed; b.rs has changes that can be saved back");

        // As when a file couldn't be deleted at all: there is no more to ask.
        use crate::file_delete::Kept;
        let file = root.join("notes.md");
        let kept = |why| FilesMsg::Deleted { path: file.clone(), is_dir: false, for_good: false, result: Err(why) };
        let _ = app.update(Message::Files(kept(Kept::Failed("in use".into()))));
        assert!(app.dialog.is_none(), "deleting it for good would fail too");
        assert!(app.error.as_deref().is_some_and(|e| e.ends_with("in use")), "{:?}", app.error);

        // As when the bin can't take it: deleting it for good is asked about.
        let _ = app.update(Message::Files(kept(Kept::NoBin("no".into()))));
        assert!(matches!(&app.dialog, Some(Dialog::DeleteFile { refused: Some(why), .. }) if why == "no"));
        let _ = app.update(Message::Enter);
        assert!(app.dialog.is_some() && file.exists(), "a yes to that is clicked, not typed");
        let _ = app.update(Message::DialogSubmit);
        assert!(app.dialog.is_none());
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while file.exists() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!file.exists(), "deleted for good");

        // Its tab is the one on screen: the keyboard has to go elsewhere.
        assert!(!app.close_deleted_docs(&root.join("src")), "b.rs stays, and isn't on screen");
        assert!(app.close_deleted_docs(&file));
    }

    #[test]
    fn a_tab_menu_closes_the_tabs_on_its_side() {
        let [a, b, c] = [DocId(1), DocId(2), DocId(3)];
        let open = [a, b, c];
        assert_eq!(beside(&open, Some(b), Side::Left), Some(vec![a]));
        assert_eq!(beside(&open, Some(b), Side::Right), Some(vec![c]));
        assert_eq!(beside(&open, Some(b), Side::Both), Some(vec![a, c]));
        assert_eq!(beside(&open, Some(a), Side::Left), Some(vec![]));
        assert_eq!(beside(&open, Some(c), Side::Right), Some(vec![]));
        // The terminals' tab is left of every file.
        assert_eq!(beside(&open, None, Side::Both), Some(vec![a, b, c]));
        assert_eq!(beside(&open, None, Side::Right), Some(vec![a, b, c]));
        assert_eq!(beside(&open, None, Side::Left), Some(vec![]));
        // A tab closed since its menu opened closes nothing.
        assert_eq!(beside(&open, Some(DocId(9)), Side::Both), None);
    }

    /// The app is started by the task, which nothing runs here.
    #[test]
    fn a_line_of_a_diff_opens_in_the_app_set_for_it_or_as_files_do() {
        use crate::git_view::GitViewMsg;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("a.rs");
        std::fs::write(&file, "x\ny\nz\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let found = || Message::GitView(GitViewMsg::LineFound(file.clone(), Some(3)));
        let open = |app: &App| app.session_files().map_or(0, |f| f.open.len());

        let _ = app.update(Message::DiffEditor(Some(EditorApp::Notepad)));
        let _ = app.update(found());
        assert_eq!(open(&app), 0, "not opened here");
        // An app that is gone, or doesn't start, says so.
        let failed = GitViewMsg::AppStarted("a.rs".into(), Err("Notepad was not found.".into()));
        let _ = app.update(Message::GitView(failed));
        assert_eq!(app.error.take().as_deref(), Some("Can't open a.rs: Notepad was not found."));

        let _ = app.update(Message::DiffEditor(None));
        let _ = app.update(found());
        assert_eq!(open(&app), 1);
        let id = app.session_files().unwrap().shown.unwrap();
        assert_eq!(app.go_to.get(&id), Some(&3), "at the line, once it is read");
    }
}
