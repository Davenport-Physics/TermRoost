//! The Files tab of the right panel: a tree of the visible session's folder.
//!
//! Folders are read when they are opened, on a thread (the folder may be on a
//! slow network drive), and kept by their full path, so sessions in the same
//! folder share what was read.
//!
//! While the tab is on screen, the folders shown are watched (see
//! [`folder_watch`]) and read again when they change, since agents add and
//! remove files all the time. Folders that can't be watched are read again
//! every few seconds instead.
//!
//! Right-clicking an entry (or the folder at the top) opens a small menu that
//! floats under it, for a new file or folder there, to rename or delete the
//! entry, or to show it in the system's file manager. Right-clicking empty
//! space opens the menu of the folder it is in, at the pointer.
//!
//! An entry is renamed where it is shown: its name becomes a field. A
//! deleted entry goes to the system's bin (see [`file_delete`]), after a
//! question; the files open from it close, unless they have changes that
//! aren't saved. What the bin doesn't take is deleted for good only after
//! another question.
//!
//! Entries are moved by dragging them into another folder (see
//! [`crate::file_drag`]). Folders open inside a moved folder stay open, and
//! files open from it stay open. Files dropped on a folder from another app
//! (a file manager) are moved or copied there, as the user picks.
//!
//! What git leaves out (`.gitignore`, `.git/info/exclude`, the global
//! excludes file) is dimmed, along with everything inside it.
//!
//! What is not committed is marked at the end of its line: a file that
//! changed with a letter for how, its name in the letter's color, and a
//! folder with how many changes wait in it, however deep, so a closed folder
//! shows there is work in it. The marks come from what is read of the
//! working tree on screen for the sessions list (see [`crate::standing`]).
//!
//! Each entry has an icon for its kind of file (see [`file_icons`]).
//!
//! A remote project's folders are read on its host (see [`Machine`]), and
//! read again every few seconds rather than watched.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use iced::widget::{Column, button, column, container, mouse_area, operation, row, space, text, text_input, tooltip};
use iced::{Alignment, Element, Length, Padding, Task};
use termroost_core::Machine;
pub use termroost_core::files::FolderRead;
use termroost_core::files::new_file_path;
#[cfg(test)]
use termroost_core::files::{create_file, create_folder, list_dir};
use termroost_core::git::{self, Change, Changed, FileStatus};

use crate::app::{App, Dialog, Message};
use crate::code_map::MapMsg;
use crate::context_menu::context_menu;
use crate::drag_pointer::follow;
use crate::file_delete::{self, BIN, Gone, Kept};
use crate::file_drag::{RowId, Slot, file_tree};
use crate::file_icons::{self, Hues};
use crate::file_moves::{self, Op};
use crate::folder_watch::{self, Changes, FolderWatch};
use crate::git_view::status_tone;
use crate::icons::{Icon, icon};
use crate::keymap::Action;
use crate::reveal;
use crate::search::SearchMsg;
use crate::side_panel::SideTab;
use crate::sidebar::{muted_text, place_line, standing_mark};
use crate::standing::uncommitted_label;
use crate::theme::{self, SEMIBOLD, Tone};
use crate::ui::{self, icon_button, tip};

/// Entries shown per folder; the rest are counted.
const MAX_ENTRIES: usize = 1000;
/// Indent per folder level, in pixels.
const INDENT: f32 = 14.0;
/// The width of a folder's chevron, and the space files leave for it.
const CHEVRON: f32 = 12.0;
/// The size of an entry's icon.
const ICON: f32 = 14.0;
/// The space between a chevron, an icon and a name.
const GAP: f32 = 4.0;
/// The room for the letter that marks a changed file, so the letters of the
/// lines are one above the other.
const LETTER: f32 = 12.0;
/// The space after a line's mark, which keeps it clear of the scrollbar over
/// the lines' right edge.
const MARK_MARGIN: f32 = 6.0;
/// How often the folders shown are read again when they can't be watched.
pub const POLL: Duration = Duration::from_secs(3);

pub use termroost_core::files::Entry;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listing {
    Ready(Vec<Entry>),
    Failed(String),
}

#[derive(Debug, Default)]
pub struct FilesState {
    /// The host the folders below are on (`None`: this computer). When the
    /// session shown is on another, they are forgotten: the same path can
    /// be a different folder there.
    host: Option<String>,
    /// Root last read for display. A folder can change while another root is watched.
    root: Option<PathBuf>,
    /// Folders shown open, by full path. The root is always open.
    expanded: HashSet<PathBuf>,
    /// What was read of each folder.
    listings: HashMap<PathBuf, Listing>,
    /// The folders read that have a `.git` of their own: each is the top of
    /// a repository or working tree, whose files are that one's to commit.
    own_git: HashSet<PathBuf>,
    /// Folders being read right now.
    reading: HashSet<PathBuf>,
    /// Folders that changed while being read: read again once that's done.
    again: HashSet<PathBuf>,
    /// The menu that is open.
    menu: Option<Menu>,
    /// A file or folder being named, shown at the top of its folder.
    new_file: Option<NewFile>,
    /// An entry being renamed, in place of its line.
    rename: Option<Rename>,
    /// Entries being deleted, which can take a while for a big folder.
    deleting: HashSet<PathBuf>,
    /// Hears of changes in the folders shown.
    pub(crate) watch: FolderWatch,
}

impl FilesState {
    /// `path` is being deleted, itself or with a folder it is in.
    fn leaving(&self, path: &Path) -> bool {
        self.deleting.iter().any(|going| path.starts_with(going))
    }

    /// The entry at `path` was a link when its folder was read.
    fn is_link(&self, path: &Path) -> bool {
        let listed = path.parent().and_then(|dir| self.listings.get(dir));
        matches!(listed, Some(Listing::Ready(entries)) if entries.iter().any(|e| e.link && e.path == path))
    }

    /// Git's rules left out the entry at `path`, or a folder it is in, when
    /// their folders were read (as the tree dims them).
    pub(crate) fn is_ignored(&self, path: &Path) -> bool {
        path.ancestors().any(|at| {
            let listed = at.parent().and_then(|dir| self.listings.get(dir));
            matches!(listed, Some(Listing::Ready(entries)) if entries.iter().any(|e| e.ignored && e.path == at))
        })
    }
}

/// Whose menu is open, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Menu {
    /// An entry's (or the folder's, at the top), under it.
    Entry(PathBuf),
    /// A folder's, at the pointer: empty space in it was right-clicked.
    Space(PathBuf),
}

/// A new file, until it has a name.
#[derive(Debug, PartialEq, Eq)]
pub struct NewFile {
    /// The folder it goes in.
    dir: PathBuf,
    name: String,
    /// Why it could not be created.
    error: Option<String>,
    /// It is being created.
    creating: bool,
    /// It is a folder.
    folder: bool,
}

/// An entry, until it has its new name.
#[derive(Debug, PartialEq, Eq)]
pub struct Rename {
    path: PathBuf,
    /// The name as typed so far.
    name: String,
    /// Why it could not be renamed.
    error: Option<String>,
    /// It is being renamed.
    renaming: bool,
}

#[derive(Clone, Debug)]
pub enum FilesMsg {
    /// Open or close a folder.
    Toggle(PathBuf),
    /// Open a file in place of the terminals.
    Open(PathBuf),
    /// Open a Markdown file formatted, to be read.
    ReadFormatted(PathBuf),
    /// Folders of `host` (`None`: this computer) were read.
    Listed {
        host: Option<String>,
        listed: Vec<FolderRead>,
    },
    /// Something changed in the folders watched.
    Changed(Changes),
    /// Time to read the folders shown again (they can't all be watched).
    Poll,
    /// An entry was right-clicked: open its menu.
    Menu(PathBuf),
    /// Empty space in a folder was right-clicked: open the folder's menu there.
    SpaceMenu(PathBuf),
    /// Something else was clicked, or the wheel turned, while the menu was open.
    CloseMenu,
    /// Show a file, or open a folder, in the system's file manager.
    Reveal {
        path: PathBuf,
        is_dir: bool,
    },
    /// The file manager was started, or why not.
    Revealed(Result<(), String>),
    /// Name a new file in this folder.
    NewFile(PathBuf),
    /// Name a new folder in this folder.
    NewFolder(PathBuf),
    NewFileName(String),
    /// Enter in the name.
    CreateFile,
    /// The file was created in `dir` (and opens), or the `folder` was, or
    /// why not.
    Created {
        dir: PathBuf,
        path: PathBuf,
        folder: bool,
        result: Result<(), String>,
    },
    /// Type a new name for an entry, where it is shown.
    Rename {
        path: PathBuf,
        is_dir: bool,
    },
    RenameName(String),
    /// Enter in the new name.
    RenameNow,
    /// The entry that was at `from` has its new name (where it is now), or
    /// why not.
    Renamed {
        from: PathBuf,
        result: Result<PathBuf, String>,
    },
    /// Ask whether to delete an entry.
    AskDelete {
        path: PathBuf,
        is_dir: bool,
    },
    /// The entry is gone, into the system's bin or for good (which
    /// `for_good` asked for), or why not.
    Deleted {
        path: PathBuf,
        is_dir: bool,
        for_good: bool,
        result: Result<Gone, Kept>,
    },
    /// An entry was dragged into a folder.
    Move {
        from: PathBuf,
        into: PathBuf,
    },
    /// Entries were moved into `into` (`(from, to)`), and why others weren't.
    Moved {
        into: PathBuf,
        moved: Vec<(PathBuf, PathBuf)>,
        errors: Vec<String>,
    },
    /// Another app dropped a file on a folder: ask whether to move or copy it.
    Dropped {
        file: PathBuf,
        into: PathBuf,
    },
    /// The answer: move or copy the dropped files.
    Take(Op),
    /// Copies were made in `into`, and why others weren't.
    Copied {
        into: PathBuf,
        copies: Vec<PathBuf>,
        errors: Vec<String>,
    },
}

/// The name field of a new file.
const NEW_FILE_INPUT: &str = "new-file-input";
/// The name field of an entry being renamed.
const RENAME_FILE_INPUT: &str = "rename-file-input";

/// What a line says of the changes that are not committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The entry is one itself: how it changed.
    Changed(Change),
    /// A folder with this many of them in it, however deep.
    Holds(usize),
}

/// A line of the tree as shown.
#[derive(Debug, PartialEq, Eq)]
pub enum Row<'a> {
    Entry {
        entry: &'a Entry,
        depth: usize,
        open: bool,
        /// Ignored by git, itself or as part of an ignored folder.
        dim: bool,
        /// What is not committed of it, or in it.
        mark: Option<Mark>,
        /// Its menu is open.
        menu: bool,
        /// It is being deleted, itself or as part of a folder: nothing can
        /// be done with it.
        leaving: bool,
    },
    /// "Loading…", an error, or how many entries are not shown, in `dir`.
    Note { text: String, depth: usize, dir: PathBuf },
    /// The name of a new file, at the top of its folder.
    NewFile { new: &'a NewFile, depth: usize },
    /// An entry being renamed: its new name is typed where the old one was.
    Rename { entry: &'a Entry, rename: &'a Rename, depth: usize, open: bool },
}

/// The tree under `root` as lines: each open folder's listing below it.
/// `changed`: what is not committed there, which the lines are marked with.
pub fn rows<'a>(root: &Path, state: &'a FilesState, changed: Option<&Changed>) -> Vec<Row<'a>> {
    let mut out = Vec::new();
    // The folder shown may be in a new folder itself.
    let new = changed.is_some_and(|c| root.ancestors().any(|dir| is_new(c.at(dir))));
    push_rows(root, 0, Above { new, ..Above::default() }, state, changed, &mut out);
    out
}

/// What the entries of a folder take from the folders they are in.
#[derive(Clone, Copy, Default)]
struct Above {
    /// Ignored by git. Its rules don't say so of the things inside an
    /// ignored folder (`target/` doesn't match `target/debug`).
    dim: bool,
    /// Being deleted, and all in it with it.
    leaving: bool,
    /// New to git, which names a new folder and nothing of what is in it.
    new: bool,
}

/// The change is a file or folder git has never had.
fn is_new(change: Option<Change>) -> bool {
    change.is_some_and(|c| c.status == FileStatus::Untracked)
}

/// How `entry` is marked. `dim`: git leaves it out. `new`: it is in a new
/// folder, and new with it unless git leaves it out.
fn mark_of(entry: &Entry, dim: bool, new: bool, changed: Option<&Changed>) -> Option<Mark> {
    let changed = changed?;
    if let Some(change) = changed.at(&entry.path) {
        return Some(Mark::Changed(change));
    }
    if new {
        return (!dim).then_some(Mark::Changed(Change { status: FileStatus::Untracked, ignored: false }));
    }
    let held = if entry.is_dir { changed.within(&entry.path) } else { 0 };
    (held > 0).then_some(Mark::Holds(held))
}

/// What `work` returns, from a thread: folders may be on a slow network
/// drive, and copies (moves to another drive copy too) take a while.
fn on_thread<T: Default + Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Task<T> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(work());
    });
    Task::future(async move { rx.recv().await.unwrap_or_default() })
}

/// [`on_thread`] for work that can fail: a thread that ends without saying
/// how it went failed too.
pub(crate) fn try_on_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Task<Result<T, String>> {
    on_thread(move || Some(work())).map(|done| done.unwrap_or_else(|| Err("it stopped".into())))
}

/// How many characters of a name are selected when it is about to be
/// renamed: a file's up to its extension, to type over; all of a folder's.
fn name_to_type_over(path: &Path, is_dir: bool) -> usize {
    let part = if is_dir { path.file_name() } else { path.file_stem() };
    // Counted as the field counts them.
    text_input::Value::new(&part.unwrap_or_default().to_string_lossy()).len()
}

/// Moves `paths` into the folder `into`, on `machine`. `dropped`: they are
/// files of this computer another app dropped, which go to `machine`.
fn move_files(machine: Machine, paths: Vec<PathBuf>, into: PathBuf, dropped: bool) -> Task<Message> {
    let dir = into.clone();
    on_thread(move || if dropped { machine.move_in(&paths, &dir) } else { machine.move_all(&paths, &dir) })
        .map(move |(moved, errors)| Message::Files(FilesMsg::Moved { into: into.clone(), moved, errors }))
}

/// What a line is for dragging: the entry it shows, and the folder an entry
/// let go over it goes into.
fn slot(row: &Row<'_>) -> Slot {
    let folder_of = |entry: &Entry| {
        let folder = if entry.is_dir { Some(entry.path.as_path()) } else { entry.path.parent() };
        folder.unwrap_or(&entry.path).to_path_buf()
    };
    let id = match row {
        Row::Entry { entry, .. } | Row::Rename { entry, .. } => RowId::Entry(entry.path.clone()),
        Row::Note { dir, .. } => RowId::Note(dir.clone()),
        Row::NewFile { new, .. } => RowId::New(new.dir.clone()),
    };
    match row {
        Row::Entry { entry, leaving, .. } => {
            Slot { id, entry: (!leaving).then(|| entry.path.clone()), folder: folder_of(entry) }
        }
        Row::Note { dir, .. } => Slot { id, entry: None, folder: dir.clone() },
        Row::NewFile { new, .. } => Slot { id, entry: None, folder: new.dir.clone() },
        // Not dragged while its name is typed: a press there is the field's.
        Row::Rename { entry, .. } => Slot { id, entry: None, folder: folder_of(entry) },
    }
}

/// `dir` and the open folders shown below it, which are what a refresh reads.
pub fn shown_dirs(dir: &Path, state: &FilesState) -> Vec<PathBuf> {
    let mut out = Vec::new();
    push_shown(dir, state, &mut out);
    out
}

fn push_shown(dir: &Path, state: &FilesState, out: &mut Vec<PathBuf>) {
    out.push(dir.to_path_buf());
    if let Some(Listing::Ready(entries)) = state.listings.get(dir) {
        for entry in entries.iter().take(MAX_ENTRIES) {
            if entry.is_dir && state.expanded.contains(&entry.path) {
                push_shown(&entry.path, state, out);
            }
        }
    }
}

/// The open folders in `new` that `old` (the folder's listing before) didn't
/// have: what they hold was never read, or is from before they went away.
fn appeared(old: Option<&Listing>, new: &[Entry], expanded: &HashSet<PathBuf>) -> Vec<PathBuf> {
    let before = match old {
        Some(Listing::Ready(entries)) => entries.as_slice(),
        _ => &[],
    };
    new.iter()
        .filter(|e| e.is_dir && expanded.contains(&e.path) && !before.iter().any(|b| b.path == e.path))
        .map(|e| e.path.clone())
        .collect()
}

/// The lines of `dir`, whose entries take `above` from it.
fn push_rows<'a>(
    dir: &Path,
    depth: usize,
    above: Above,
    state: &'a FilesState,
    changed: Option<&Changed>,
    out: &mut Vec<Row<'a>>,
) {
    let new = state.new_file.as_ref().filter(|n| n.dir == dir);
    if let Some(new) = new {
        out.push(Row::NewFile { new, depth });
    }
    let note = |text: String| Row::Note { text, depth, dir: dir.to_path_buf() };
    match state.listings.get(dir) {
        None => out.push(note("Loading…".into())),
        Some(Listing::Failed(e)) => out.push(note(format!("Can't read this folder: {e}"))),
        Some(Listing::Ready(entries)) => {
            if entries.is_empty() && depth == 0 && new.is_none() {
                out.push(note("This folder is empty.".into()));
            }
            for entry in entries.iter().take(MAX_ENTRIES) {
                let open = entry.is_dir && state.expanded.contains(&entry.path);
                let dim = above.dim || entry.ignored;
                let menu = matches!(&state.menu, Some(Menu::Entry(p)) if *p == entry.path);
                let leaving = above.leaving || state.deleting.contains(&entry.path);
                let mark = mark_of(entry, dim, above.new, changed);
                match state.rename.as_ref().filter(|r| r.path == entry.path) {
                    Some(rename) => out.push(Row::Rename { entry, rename, depth, open }),
                    None => out.push(Row::Entry { entry, depth, open, dim, mark, menu, leaving }),
                }
                if open {
                    // Not through a link: what it shows is new where it
                    // really is, if it is. Nor into another repository or
                    // working tree, which git would take as one thing.
                    let apart = entry.link || state.own_git.contains(&entry.path);
                    let new = !apart && matches!(mark, Some(Mark::Changed(c)) if is_new(Some(c)));
                    push_rows(&entry.path, depth + 1, Above { dim, leaving, new }, state, changed, out);
                }
            }
            if entries.len() > MAX_ENTRIES {
                out.push(note(format!("… {} more", entries.len() - MAX_ENTRIES)));
            }
        }
    }
}

impl App {
    /// The session's starting folder, or the focused terminal's folder when it leaves that tree.
    pub(crate) fn files_root(&self) -> Option<PathBuf> {
        let s = self.core.state();
        match s.active_tab() {
            Some(tab) => {
                let start = s.tab_working_dir(tab);
                let cwd = tab.focused_pane.and_then(|id| s.pane(id)).and_then(|pane| pane.cwd.as_ref());
                Some(cwd.filter(|dir| !git::is_within(dir, &start)).cloned().unwrap_or(start))
            }
            None => s.selected_project.and_then(|p| s.project(p)).map(|p| p.working_dir.clone()),
        }
    }

    /// The computer the Files tab's folder is on.
    pub(crate) fn files_machine(&self) -> Machine {
        let s = self.core.state();
        match s.active_tab() {
            Some(tab) => self.core.tab_machine(tab.id),
            None => s.selected_project.map(|p| self.core.project_machine(p)).unwrap_or_default(),
        }
    }

    /// Forgets what was read when the folder shown is on another computer now.
    fn check_files_host(&mut self, machine: &Machine) {
        let host = machine.host().map(str::to_owned);
        if self.files.host != host {
            let watch = std::mem::take(&mut self.files.watch);
            self.files = FilesState { host, watch, ..FilesState::default() };
        }
    }

    /// The Files tab is on screen.
    pub(crate) fn files_shown(&self) -> bool {
        self.prefs.panel_open && self.prefs.side_tab == SideTab::Files && self.settings.is_none()
    }

    /// Reads newly shown folders, including cached ones that weren't being watched.
    pub(crate) fn ensure_files_root(&mut self) -> Option<Task<Message>> {
        if !self.files_shown() {
            return None;
        }
        let root = self.files_root()?;
        self.check_files_host(&self.files_machine());
        if self.files.root.as_ref() == Some(&root)
            && (self.files.listings.contains_key(&root) || self.files.reading.contains(&root))
        {
            return None;
        }
        Some(self.read_files_tree(root))
    }

    /// Closes the menu of an entry, if one is open.
    pub(crate) fn close_files_menu(&mut self) -> bool {
        self.files.menu.take().is_some()
    }

    /// Reads the folders the Files tab shows again, if it is on screen, and
    /// tries again to watch those that couldn't be.
    pub(crate) fn refresh_files(&mut self) -> Task<Message> {
        self.files.watch.retry();
        match self.files_root().filter(|_| self.files_shown()) {
            Some(root) => self.read_files_tree(root),
            None => Task::none(),
        }
    }

    fn read_files_tree(&mut self, root: PathBuf) -> Task<Message> {
        self.check_files_host(&self.files_machine());
        let dirs = shown_dirs(&root, &self.files);
        self.files.root = Some(root);
        self.read_dirs(dirs)
    }

    /// Watches what the Files tab shows, or nothing when it is not on screen.
    pub(crate) fn watch_files(&mut self) {
        let wanted = match self.files_root().filter(|_| self.files_shown()) {
            Some(root) if self.files_machine().is_remote() => {
                self.files.watch.poll_only(shown_dirs(&root, &self.files).into_iter().collect());
                return;
            }
            Some(root) if folder_watch::WHOLE_TREE => HashSet::from([root]),
            Some(root) => shown_dirs(&root, &self.files).into_iter().collect(),
            None => HashSet::new(),
        };
        self.files.watch.set(wanted);
    }

    /// Reads folders on a thread. Those being read already are read again
    /// once that's done, as they may have changed since it started.
    fn read_dirs(&mut self, dirs: Vec<PathBuf>) -> Task<Message> {
        let machine = self.files_machine();
        self.check_files_host(&machine);
        // Watched before they're read, so no change falls in between.
        self.watch_files();
        let watched = self.files.watch.settled();
        let (dirs, busy): (Vec<PathBuf>, Vec<PathBuf>) =
            dirs.into_iter().partition(|d| self.files.reading.insert(d.clone()));
        self.files.again.extend(busy);
        if dirs.is_empty() {
            return Task::none();
        }
        let (tx, rx) = async_channel::bounded(1);
        let host = machine.host().map(str::to_owned);
        std::thread::spawn(move || {
            watched.wait();
            let _ = tx.send_blocking(machine.list_dirs(dirs));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_default() }, move |listed| {
            Message::Files(FilesMsg::Listed { host: host.clone(), listed })
        })
    }

    pub(crate) fn update_files(&mut self, msg: FilesMsg) -> Task<Message> {
        // Nothing is made in, named in, moved into or asked of what is being
        // deleted: its lines offer none of it, but a folder's still take
        // what is let go over them.
        let about = match &msg {
            FilesMsg::NewFile(path) | FilesMsg::NewFolder(path) => Some(path),
            FilesMsg::Rename { path, .. } | FilesMsg::AskDelete { path, .. } => Some(path),
            FilesMsg::Move { into, .. } | FilesMsg::Dropped { into, .. } => Some(into),
            _ => None,
        };
        if about.is_some_and(|path| self.files.leaving(path)) {
            self.files.menu = None;
            return Task::none();
        }
        match msg {
            FilesMsg::Toggle(dir) => {
                self.files.menu = None;
                let read = if self.files.expanded.remove(&dir) {
                    Task::none()
                } else {
                    self.files.expanded.insert(dir.clone());
                    // What was read before may be old: read it again, with the
                    // folders inside it that are still open.
                    self.read_dirs(shown_dirs(&dir, &self.files))
                };
                // The click took the keyboard from the terminal.
                Task::batch([read, self.focus_active()])
            }
            FilesMsg::Listed { host, listed } => {
                // Read before the session shown moved to another computer.
                if host != self.files.host {
                    return Task::none();
                }
                let mut next = Vec::new();
                for FolderRead { dir, entries, own_git } in listed {
                    self.files.reading.remove(&dir);
                    if self.files.again.remove(&dir) {
                        next.push(dir.clone());
                    }
                    if own_git {
                        self.files.own_git.insert(dir.clone());
                    } else {
                        self.files.own_git.remove(&dir);
                    }
                    let listing = match entries {
                        Ok(entries) => {
                            next.extend(appeared(self.files.listings.get(&dir), &entries, &self.files.expanded));
                            // What was being renamed is gone: nothing to name.
                            // (Once it is being renamed, it is gone by its old name.)
                            let gone = |r: &Rename| {
                                !r.renaming
                                    && r.path.parent() == Some(&dir)
                                    && !entries.iter().any(|e| e.path == r.path)
                            };
                            if self.files.rename.as_ref().is_some_and(gone) {
                                self.files.rename = None;
                            }
                            Listing::Ready(entries)
                        }
                        Err(e) => Listing::Failed(e),
                    };
                    self.files.listings.insert(dir, listing);
                }
                self.read_dirs(next)
            }
            FilesMsg::Changed(changes) => match self.files_root().filter(|_| self.files_shown()) {
                Some(root) => {
                    let dirs = shown_dirs(&root, &self.files).into_iter().filter(|d| changes.touches(d)).collect();
                    self.read_dirs(dirs)
                }
                None => Task::none(),
            },
            FilesMsg::Open(path) => {
                self.files.menu = None;
                let (id, opened) = self.open_in_active_session(path, None);
                if let Some(id) = id {
                    self.play_opened_media(id);
                }
                opened
            }
            FilesMsg::ReadFormatted(path) => {
                self.files.menu = None;
                Task::batch([self.open_formatted(path), self.focus_active()])
            }
            FilesMsg::Poll => self.refresh_files(),
            FilesMsg::Menu(path) => {
                self.files.menu = Some(Menu::Entry(path));
                Task::none()
            }
            FilesMsg::SpaceMenu(dir) => {
                self.files.menu = Some(Menu::Space(dir));
                Task::none()
            }
            FilesMsg::CloseMenu => {
                self.files.menu = None;
                Task::none()
            }
            FilesMsg::Reveal { path, is_dir } => {
                self.files.menu = None;
                let revealed = reveal::in_background(path, is_dir).map(|r| Message::Files(FilesMsg::Revealed(r)));
                Task::batch([revealed, self.focus_active()])
            }
            FilesMsg::Revealed(Ok(())) => Task::none(),
            FilesMsg::Revealed(Err(e)) => {
                self.error = Some(format!("Could not open the file manager: {e}"));
                Task::none()
            }
            FilesMsg::NewFile(dir) => self.name_new(dir, false),
            FilesMsg::NewFolder(dir) => self.name_new(dir, true),
            FilesMsg::NewFileName(name) => {
                if let Some(new) = &mut self.files.new_file {
                    new.name = name;
                    new.error = None;
                }
                Task::none()
            }
            FilesMsg::CreateFile => {
                let Some(new) = self.files.new_file.as_mut().filter(|n| !n.creating && !n.name.trim().is_empty())
                else {
                    return Task::none();
                };
                let folder = new.folder;
                let path = match new_file_path(&new.dir, &new.name) {
                    Ok(path) => path,
                    Err(e) => {
                        new.error = Some(if folder { "Not a folder name".into() } else { e });
                        return Task::none();
                    }
                };
                new.creating = true;
                let dir = new.dir.clone();
                // On a thread: the folder may be on a slow network drive, or another computer.
                let (tx, rx) = async_channel::bounded(1);
                let machine = self.files_machine();
                let path = machine.native(path);
                let target = path.clone();
                std::thread::spawn(move || {
                    let made = if folder { machine.create_folder(&target) } else { machine.create_file(&target) };
                    let _ = tx.send_blocking(made);
                });
                Task::perform(
                    async move {
                        let result = rx.recv().await.unwrap_or_else(|_| Err("creating it stopped".into()));
                        (dir, path, result)
                    },
                    move |(dir, path, result)| Message::Files(FilesMsg::Created { dir, path, folder, result }),
                )
            }
            FilesMsg::Created { dir, path, folder, result: Ok(()) } => {
                self.files.new_file = None;
                // Folders made on the way to it (`docs/` of `docs/notes.md`) open too.
                for folder in path.ancestors().skip(1).take_while(|f| *f != dir) {
                    self.files.expanded.insert(folder.to_path_buf());
                }
                // With the folders on the way that were there, closed: what
                // was read of them is old, if they were read at all.
                let read = self.read_dirs(shown_dirs(&dir, &self.files));
                // A file opens; a folder has nothing in it to show.
                Task::batch([read, if folder { self.focus_active() } else { self.open_file(path) }])
            }
            FilesMsg::Created { result: Err(e), .. } => {
                if let Some(new) = &mut self.files.new_file {
                    new.creating = false;
                    new.error = Some(e);
                }
                Task::none()
            }
            FilesMsg::Rename { path, is_dir } => {
                self.files.menu = None;
                // One name is typed at a time.
                self.files.new_file = None;
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let select = name_to_type_over(&path, is_dir);
                self.files.rename = Some(Rename { path, name, error: None, renaming: false });
                Task::batch([
                    operation::focus(RENAME_FILE_INPUT),
                    operation::select_range(RENAME_FILE_INPUT, 0, select),
                ])
            }
            FilesMsg::RenameName(name) => {
                if let Some(rename) = &mut self.files.rename {
                    rename.name = name;
                    rename.error = None;
                }
                Task::none()
            }
            FilesMsg::RenameNow => {
                let Some(rename) = self.files.rename.as_mut().filter(|r| !r.renaming) else { return Task::none() };
                let name = rename.name.trim().to_owned();
                // Nothing typed, or the name it has: it keeps its name.
                if name.is_empty() || rename.path.file_name().is_some_and(|n| n == name.as_str()) {
                    self.files.rename = None;
                    return self.focus_active();
                }
                if let Err(e) = file_moves::renamed(&rename.path, &name) {
                    rename.error = Some(e);
                    return Task::none();
                }
                rename.renaming = true;
                let from = rename.path.clone();
                let path = from.clone();
                let machine = self.files_machine();
                try_on_thread(move || machine.rename(&path, &name))
                    .map(move |result| Message::Files(FilesMsg::Renamed { from: from.clone(), result }))
            }
            FilesMsg::Renamed { from, result: Ok(to) } => {
                if self.files.rename.as_ref().is_some_and(|r| r.path == from) {
                    self.files.rename = None;
                }
                let followed = self.follow_move(&from, &to);
                // A folder that was open is read under its new name, once it is listed.
                let read = self.read_dirs(from.parent().map(Path::to_path_buf).into_iter().collect());
                Task::batch([followed, read, self.focus_active()])
            }
            FilesMsg::Renamed { from, result: Err(e) } => {
                match self.files.rename.as_mut().filter(|r| r.path == from) {
                    Some(rename) => {
                        rename.renaming = false;
                        rename.error = Some(e);
                    }
                    // Its name is no longer being typed: said at the top.
                    None => self.error = Some(format!("Can't rename {}: {e}", self.doc_label(&from))),
                }
                Task::none()
            }
            FilesMsg::AskDelete { path, is_dir } => {
                self.files.menu = None;
                // Not over another question.
                if self.dialog.is_none() {
                    // A name being typed is let go: its field still has the
                    // keyboard, and Enter is this question's now.
                    self.cancel_naming();
                    // Of a link to a folder only the link goes, which the
                    // question must not take for the folder.
                    let is_dir = is_dir && !self.files.is_link(&path);
                    // What is on a remote host can only go for good.
                    let refused = self.files_machine().is_remote().then(|| file_delete::NOT_HERE.to_owned());
                    self.dialog = Some(Dialog::DeleteFile { path, is_dir, refused });
                }
                Task::none()
            }
            FilesMsg::Deleted { path, is_dir, for_good, result } => {
                self.files.deleting.remove(&path);
                let mut refocus = false;
                match result {
                    Ok(gone) => {
                        // Not what was asked for, and too late to ask: said at least.
                        if gone == Gone::ForGood && !for_good {
                            let name = self.doc_label(&path);
                            self.notice = Some(format!("{name} was too big for the {BIN}: it is deleted for good."));
                        }
                        // The file on screen had the keyboard, and closed
                        // with it. Not taken from a name being typed.
                        refocus =
                            self.forget_deleted(&path) && self.files.rename.is_none() && self.files.new_file.is_none();
                    }
                    // The bin can't take it: it can still be deleted for
                    // good, which is asked about. Not over another question.
                    Err(Kept::NoBin(why)) if !for_good && self.dialog.is_none() => {
                        self.dialog = Some(Dialog::DeleteFile { path: path.clone(), is_dir, refused: Some(why) });
                    }
                    // What can't be deleted for the bin can't be for good
                    // either, or only in part.
                    Err(Kept::NoBin(e) | Kept::Failed(e)) => {
                        let name = self.doc_label(&path);
                        self.error = Some(match for_good {
                            true => format!("Can't delete {name}: {e}"),
                            false => format!("Can't move {name} to the {BIN}: {e}"),
                        });
                    }
                }
                // Read either way: part of a folder may be gone.
                let read = self.read_dirs(path.parent().map(Path::to_path_buf).into_iter().collect());
                if refocus { Task::batch([read, self.focus_active()]) } else { read }
            }
            FilesMsg::Move { from, into } => {
                self.files.menu = None;
                // The press took the keyboard from the terminal.
                Task::batch([move_files(self.files_machine(), vec![from], into, false), self.focus_active()])
            }
            FilesMsg::Moved { into, moved, errors } => {
                self.show_errors(errors);
                if moved.is_empty() {
                    return Task::none();
                }
                let (mut dirs, mut tasks) = (Vec::new(), Vec::new());
                for (from, to) in &moved {
                    tasks.push(self.follow_move(from, to));
                    dirs.extend(from.parent().map(Path::to_path_buf));
                }
                tasks.push(self.show_arrivals(&into, dirs));
                Task::batch(tasks)
            }
            FilesMsg::Dropped { file, into } => {
                match &mut self.dialog {
                    // Each dropped file comes on its own: they gather in one question.
                    Some(Dialog::DropFiles { files, into: asked }) if *asked == into => {
                        if !files.contains(&file) {
                            files.push(file);
                        }
                    }
                    // Not over another question.
                    Some(_) => {}
                    None => {
                        self.files.menu = None;
                        self.dialog = Some(Dialog::DropFiles { files: vec![file], into });
                    }
                }
                Task::none()
            }
            FilesMsg::Take(op) => {
                let Some(Dialog::DropFiles { files, into }) = self.dialog.take() else { return Task::none() };
                let machine = self.files_machine();
                let taken = match op {
                    Op::Move => move_files(machine, files, into, true),
                    Op::Copy => {
                        let dir = into.clone();
                        on_thread(move || machine.copy_in(&files, &dir)).map(move |(copies, errors)| {
                            Message::Files(FilesMsg::Copied { into: into.clone(), copies, errors })
                        })
                    }
                };
                Task::batch([taken, self.focus_active()])
            }
            FilesMsg::Copied { into, copies, errors } => {
                self.show_errors(errors);
                if copies.is_empty() {
                    return Task::none();
                }
                self.show_arrivals(&into, Vec::new())
            }
        }
    }

    /// Says why files didn't move or copy, if any didn't.
    fn show_errors(&mut self, errors: Vec<String>) {
        if !errors.is_empty() {
            self.error = Some(errors.join("\n"));
        }
    }

    /// Shows what went into `into`, which opens: reads it, the folders open
    /// in it, and `dirs`.
    fn show_arrivals(&mut self, into: &Path, mut dirs: Vec<PathBuf>) -> Task<Message> {
        if self.files_root().is_some_and(|root| root != into) {
            self.files.expanded.insert(into.to_path_buf());
        }
        dirs.extend(shown_dirs(into, &self.files));
        dirs.sort();
        dirs.dedup();
        self.read_dirs(dirs)
    }

    /// Follows a file or folder that moved from `from` to `to`: the folders
    /// open inside it stay open, and the files open from it stay open.
    fn follow_move(&mut self, from: &Path, to: &Path) -> Task<Message> {
        let expanded = std::mem::take(&mut self.files.expanded);
        self.files.expanded =
            expanded.into_iter().map(|dir| file_moves::moved_path(&dir, from, to).unwrap_or(dir)).collect();
        if let Some(new) = &mut self.files.new_file
            && let Some(dir) = file_moves::moved_path(&new.dir, from, to)
        {
            new.dir = dir;
        }
        if let Some(rename) = &mut self.files.rename
            && let Some(path) = file_moves::moved_path(&rename.path, from, to)
        {
            rename.path = path;
        }
        self.follow_moved_docs(from, to)
    }

    /// Shows the Files tab with `dir` open in it (and the folders it is in),
    /// if it is in the folder the tab shows.
    pub(crate) fn show_folder_in_files(&mut self, dir: PathBuf) -> Task<Message> {
        let Some(root) = self.files_root().filter(|root| dir.starts_with(root)) else {
            self.error = Some(format!("The link leads to {}, outside the session's folder.", dir.display()));
            return Task::none();
        };
        let mut open = dir.as_path();
        while open != root {
            self.files.expanded.insert(open.to_path_buf());
            let Some(up) = open.parent() else { break };
            open = up;
        }
        let read = self.read_dirs(shown_dirs(&root, &self.files));
        Task::batch([Task::done(Message::ShowPanel(SideTab::Files)), read])
    }

    /// Starts naming a new file, or a new `folder`, in `dir`.
    fn name_new(&mut self, dir: PathBuf, folder: bool) -> Task<Message> {
        self.files.menu = None;
        // The folder opens, so the name is typed where the file will show.
        let read = match self.files_root() {
            Some(root) if dir != root && self.files.expanded.insert(dir.clone()) => {
                self.read_dirs(shown_dirs(&dir, &self.files))
            }
            _ => Task::none(),
        };
        self.files.new_file = Some(NewFile { dir, name: String::new(), error: None, creating: false, folder });
        // One name is typed at a time.
        self.files.rename = None;
        Task::batch([read, operation::focus(NEW_FILE_INPUT)])
    }

    /// Moves an entry to the system's bin, or deletes it `for_good`, on a
    /// thread: a big folder takes a while. Until it is gone, nothing else
    /// can be done with it.
    pub(crate) fn delete_entry(&mut self, path: PathBuf, is_dir: bool, for_good: bool) -> Task<Message> {
        if !self.files.deleting.insert(path.clone()) {
            return Task::none();
        }
        // A name being typed in it would be given to what is going.
        self.files.new_file.take_if(|new| new.dir.starts_with(&path));
        self.files.rename.take_if(|rename| rename.path.starts_with(&path));
        let target = path.clone();
        let machine = self.files_machine();
        let delete = move || match for_good {
            true => machine.delete_for_good(&target).map(|()| Gone::ForGood).map_err(Kept::Failed),
            false if machine.is_remote() => Err(Kept::NoBin(file_delete::NOT_HERE.into())),
            false => file_delete::to_bin(&target),
        };
        let deleted = on_thread(move || Some(delete())).map(move |done| {
            let result = done.unwrap_or_else(|| Err(Kept::Failed("it stopped".into())));
            Message::Files(FilesMsg::Deleted { path: path.clone(), is_dir, for_good, result })
        });
        Task::batch([deleted, self.focus_active()])
    }

    /// An entry is gone: so is what the tree knew of it and of all in it,
    /// and the files open from it close. Returns whether the file on screen
    /// was one of them.
    fn forget_deleted(&mut self, path: &Path) -> bool {
        let files = &mut self.files;
        files.expanded.retain(|dir| !dir.starts_with(path));
        files.listings.retain(|dir, _| !dir.starts_with(path));
        files.own_git.retain(|dir| !dir.starts_with(path));
        files.new_file.take_if(|new| new.dir.starts_with(path));
        files.rename.take_if(|rename| rename.path.starts_with(path));
        self.close_deleted_docs(path)
    }

    /// Stops naming a new file or renaming an entry, if a name is being typed.
    pub(crate) fn cancel_naming(&mut self) -> bool {
        // Both are looked at: `|`, not `||`.
        self.files.new_file.take().is_some() | self.files.rename.take().is_some()
    }

    /// The Files tab of the right panel.
    pub(crate) fn view_files(&self) -> Element<'_, Message> {
        let Some(root) = self.files_root() else { return space::horizontal().width(0).into() };
        let hues = Hues::of(&self.active_theme());
        // Keys go to a dialog, not to a name field behind it (which keeps
        // the keyboard for when the dialog closes).
        let typing = self.dialog.is_none();
        let machine = self.files_machine();
        let remote = machine.is_remote();
        let lines = rows(&root, &self.files, self.changed_on_screen()).into_iter().map(|r| {
            let slot = slot(&r);
            (file_row(r, hues, typing, remote), slot)
        });
        let lines = file_tree(lines, root.clone(), |from, into| Message::Files(FilesMsg::Move { from, into }))
            .on_drop(|file, into| Message::Files(FilesMsg::Dropped { file, into }));
        let path = mouse_area(place_line(&machine, &root)).on_right_press(Message::Files(FilesMsg::Menu(root.clone())));
        // The folder's own menu, under its name.
        let menu = matches!(&self.files.menu, Some(Menu::Entry(p)) if *p == root)
            .then(|| file_menu(root.clone(), true, false, false, remote));
        let path = context_menu(path, menu, Message::Files(FilesMsg::CloseMenu));
        let search = self.keymap.tip("Search in files", Action::SearchFiles);
        let map = self.keymap.tip("Map of the code", Action::CodeMap);
        let top = row![
            path,
            (!remote).then(|| icon_button(Icon::Map, Message::Map(MapMsg::Open), map)),
            icon_button(Icon::Search, Message::Search(SearchMsg::Open { replace: false }), search),
            icon_button(Icon::Plus, Message::Files(FilesMsg::NewFile(root.clone())), "New file"),
        ]
        .align_y(Alignment::Center);
        // Empty space below the entries is the folder's own: its menu opens
        // where it was right-clicked. Entries take their right-clicks first.
        let tree = mouse_area(follow(ui::scroll(lines).height(Length::Fill)))
            .on_right_press(Message::Files(FilesMsg::SpaceMenu(root.clone())));
        let menu = match &self.files.menu {
            Some(Menu::Space(dir)) => Some(file_menu(dir.clone(), true, false, self.files.is_link(dir), remote)),
            _ => None,
        };
        let tree = context_menu(tree, menu, Message::Files(FilesMsg::CloseMenu)).at_pointer();
        column![top, tree].spacing(8).into()
    }
}

/// A line of the tree. `typing`: a name field takes what is typed into it.
/// `remote`: the folders are on a remote host, which no file manager here shows.
fn file_row(r: Row<'_>, hues: Hues, typing: bool, remote: bool) -> Element<'_, Message> {
    match r {
        Row::Entry { entry, depth, open, dim, mark, menu, leaving } => {
            let chevron: Element<'_, Message> = match (entry.is_dir, open) {
                (true, true) => icon(Icon::ChevronDown, CHEVRON, theme::muted).into(),
                (true, false) => icon(Icon::ChevronRight, CHEVRON, theme::muted).into(),
                (false, _) => space::horizontal().width(CHEVRON).into(),
            };
            let look = if entry.is_dir { file_icons::folder(open) } else { file_icons::file(&entry.name) };
            // On its way out, it looks it.
            let dim = dim || leaving;
            // A changed file's name is in the color of its letter.
            let tone = match mark {
                Some(Mark::Changed(change)) if !dim => letter_tone(change),
                _ => None,
            };
            let style = move |t: &iced::Theme| text::Style {
                color: if dim { Some(theme::muted(t)) } else { tone.map(|tone| theme::tone_text(t, tone)) },
            };
            let name = text(&entry.name).size(13).wrapping(text::Wrapping::None).style(style);
            let label = row![
                space::horizontal().width(depth as f32 * INDENT),
                chevron,
                file_icons::icon(look, hues, dim, ICON),
            ]
            .spacing(GAP)
            .align_y(Alignment::Center);
            let label = match mark {
                // The name gives up the room, and is cut at the mark if still too long.
                Some(mark) => label.push(container(name).width(Length::Fill).clip(true)).push(mark_view(mark)),
                None => label.push(name),
            };
            let press =
                if entry.is_dir { FilesMsg::Toggle(entry.path.clone()) } else { FilesMsg::Open(entry.path.clone()) };
            let line = button(label)
                .width(Length::Fill)
                .padding([3, 6])
                .style(theme::row_button)
                .on_press_maybe((!leaving).then(|| Message::Files(press)));
            if leaving {
                return line.into();
            }
            let line = mouse_area(line).on_right_press(Message::Files(FilesMsg::Menu(entry.path.clone())));
            let menu = menu.then(|| file_menu(entry.path.clone(), entry.is_dir, true, entry.link, remote));
            // Lined up with the entry's icon, past the line's padding.
            context_menu(line, menu, Message::Files(FilesMsg::CloseMenu))
                .indent(6.0 + depth as f32 * INDENT + CHEVRON + GAP)
                .into()
        }
        // Lined up with the icons of the entries around it. It is empty
        // space of its folder, for that folder's menu.
        Row::Note { text: note, depth, dir } => mouse_area(
            row![space::horizontal().width(depth as f32 * INDENT + CHEVRON + GAP), muted_text(note)].padding([3, 6]),
        )
        .on_right_press(Message::Files(FilesMsg::SpaceMenu(dir)))
        .into(),
        Row::NewFile { new, depth } => {
            let indent = depth as f32 * INDENT;
            let name = ui::input(if new.folder { "Folder name" } else { "File name" }, &new.name)
                .id(NEW_FILE_INPUT)
                .size(13)
                .padding([2, 6])
                .on_input_maybe(typing.then_some(|name| Message::Files(FilesMsg::NewFileName(name))))
                .on_submit_maybe(typing.then_some(Message::Files(FilesMsg::CreateFile)));
            // Where it will be: a file with the icon its name gives it.
            let look = if new.folder { file_icons::folder(false) } else { file_icons::file(&new.name) };
            let line = row![
                space::horizontal().width(indent),
                space::horizontal().width(CHEVRON),
                file_icons::icon(look, hues, false, ICON),
                name,
            ]
            .spacing(GAP)
            .align_y(Alignment::Center);
            name_line(line, new.error.as_deref(), indent)
        }
        Row::Rename { entry, rename, depth, open } => {
            let indent = depth as f32 * INDENT;
            let chevron: Element<'_, Message> = match (entry.is_dir, open) {
                (true, true) => icon(Icon::ChevronDown, CHEVRON, theme::muted).into(),
                (true, false) => icon(Icon::ChevronRight, CHEVRON, theme::muted).into(),
                (false, _) => space::horizontal().width(CHEVRON).into(),
            };
            // A file's icon follows the name as it is typed.
            let look = if entry.is_dir { file_icons::folder(open) } else { file_icons::file(&rename.name) };
            let name = ui::input("Name", &rename.name)
                .id(RENAME_FILE_INPUT)
                .size(13)
                .padding([2, 6])
                .on_input_maybe(typing.then_some(|name| Message::Files(FilesMsg::RenameName(name))))
                .on_submit_maybe(typing.then_some(Message::Files(FilesMsg::RenameNow)));
            let line =
                row![space::horizontal().width(indent), chevron, file_icons::icon(look, hues, false, ICON), name]
                    .spacing(GAP)
                    .align_y(Alignment::Center);
            name_line(line, rename.error.as_deref(), indent)
        }
    }
}

/// The color of a changed file's letter: as the Git tab's badge for it. A
/// change the user ignored has none, and its letter is muted.
fn letter_tone(change: Change) -> Option<Tone> {
    (!change.ignored).then(|| status_tone(change.status))
}

/// The mark at the end of an entry's line: a changed file's letter, or how
/// many changes a folder holds, as the sessions list marks them.
fn mark_view<'a>(mark: Mark) -> Element<'a, Message> {
    let mark = match mark {
        Mark::Changed(change) => {
            let tone = letter_tone(change);
            let color = move |t: &iced::Theme| tone.map_or_else(|| theme::muted(t), |tone| theme::tone_text(t, tone));
            let letter = text(change.status.letter().to_string())
                .size(11)
                .font(SEMIBOLD)
                .style(move |t| text::Style { color: Some(color(t)) });
            tip(container(letter).center_x(LETTER), change_label(change), tooltip::Position::Bottom)
        }
        Mark::Holds(n) => standing_mark(Icon::Modified, n, Tone::Warning, uncommitted_label(n)),
    };
    container(mark).padding(Padding { right: MARK_MARGIN, ..Padding::ZERO }).into()
}

/// A changed file's letter in words, and under it what the change waits for.
fn change_label(change: Change) -> String {
    let how = match change.status {
        FileStatus::Modified => "Modified",
        FileStatus::Added => "Added",
        // A file that is gone has no line: this one is still in its folder.
        FileStatus::Deleted => "Removed from Git",
        FileStatus::Renamed => "Renamed",
        FileStatus::Copied => "Copied",
        FileStatus::Untracked => "New",
        FileStatus::Conflicted => "Conflict",
    };
    let waits = match change {
        Change { ignored: true, .. } => "A change you ignored",
        Change { status: FileStatus::Conflicted, .. } => "Both sides changed it",
        _ => "Not committed",
    };
    format!("{how}\n{waits}")
}

/// A line whose name is being typed (`line`), and under the name why it
/// can't be that, if it can't.
fn name_line<'a>(line: iced::widget::Row<'a, Message>, error: Option<&'a str>, indent: f32) -> Element<'a, Message> {
    let mut lines = column![line].spacing(4);
    if let Some(e) = error {
        let under_name = indent + CHEVRON + ICON + 3.0 * GAP;
        lines = lines.push(row![space::horizontal().width(under_name), ui::note_text(Tone::Danger, e)]);
    }
    container(lines).padding([2, 6]).into()
}

/// The menu of an entry: a new file or folder in it (or next to it), renaming
/// or deleting it, searching it, or showing it in the system's file manager
/// (not for a remote host's: `remote`).
/// `own`: it is the entry's own menu, not that of the folder shown or of
/// empty space in a folder, which is about what is in the folder. `link`: it
/// is a link to what it shows as.
fn file_menu<'a>(path: PathBuf, is_dir: bool, own: bool, link: bool, remote: bool) -> Element<'a, Message> {
    let item = |label: &'static str, msg: FilesMsg| -> Element<'a, Message> {
        button(text(label).size(13))
            .width(Length::Fill)
            .padding([5, 10])
            .style(theme::row_button)
            .on_press(Message::Files(msg))
            .into()
    };
    // Between what makes something, what changes the entry, and the way out of the app.
    let rule = || container(ui::divider()).padding([4, 0]).into();
    let dir = if is_dir { path.clone() } else { path.parent().map_or_else(|| path.clone(), Path::to_path_buf) };
    let mut items = Vec::new();
    // A Markdown file can be read as it is meant to look.
    if own && !is_dir && crate::editor::is_markdown(&path) {
        items.extend([item("Read formatted", FilesMsg::ReadFormatted(path.clone())), rule()]);
    }
    items.extend([
        item("New file", FilesMsg::NewFile(dir.clone())),
        item("New folder", FilesMsg::NewFolder(dir)),
        rule(),
    ]);
    if own {
        items.extend([
            item("Rename", FilesMsg::Rename { path: path.clone(), is_dir }),
            item("Delete…", FilesMsg::AskDelete { path: path.clone(), is_dir }),
            rule(),
        ]);
    }
    // A folder's files are searched from here: a file is searched by opening
    // it. Not through a link: a search doesn't follow those.
    if is_dir && !link {
        let search = button(text("Search in folder…").size(13))
            .width(Length::Fill)
            .padding([5, 10])
            .style(theme::row_button)
            .on_press(Message::Search(SearchMsg::OpenIn(path.clone())));
        items.extend([search.into(), rule()]);
    }
    if !remote {
        items.push(item(reveal::label(is_dir), FilesMsg::Reveal { path, is_dir }));
    }
    container(Column::with_children(items)).padding(4).width(220).style(theme::menu).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_follow_the_terminal_outside_its_starting_folder() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let child = project.join("src");
        let sibling = dir.path().join("project-tools");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir(&sibling).unwrap();

        let mut app = crate::editor::tests::app_with_a_project(dir.path(), &project);
        let pane = app.core.state().active_tab().unwrap().focused_pane.unwrap();
        let _ = app.update(Message::ShowPanel(SideTab::Files));
        assert_eq!(app.files_root().as_ref(), Some(&project));
        for (cwd, expected) in [(&child, &project), (&sibling, &sibling), (&child, &project), (&project, &project)] {
            let _ = app.update(Message::Core(termroost_core::Event::CwdChanged { pane, dir: Some(cwd.clone()) }));
            assert_eq!(app.files_root().as_ref(), Some(expected), "terminal is in {cwd:?}");
        }

        let _ = app.update(Message::Split(pane, termroost_core::Axis::Vertical));
        let _ = app.update(Message::Core(termroost_core::Event::CwdChanged { pane, dir: Some(sibling.clone()) }));
        assert_eq!(app.files_root().as_ref(), Some(&project), "a background pane moved");
        let _ = app.update(Message::FocusPane(pane));
        assert_eq!(app.files_root().as_ref(), Some(&sibling));
    }

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    /// The entries [`list`] reads.
    #[test]
    fn folders_come_first_then_names_ignoring_case() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["b.txt", "A.txt", ".gitignore"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        for d in ["zeta", "Alpha", ".git"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
        }
        let entries = list_dir(dir.path()).unwrap();
        assert_eq!(names(&entries), ["Alpha", "zeta", ".gitignore", "A.txt", "b.txt"], ".git is left out");
        let own_git = |dir: &Path| FolderRead::of(dir.to_path_buf()).own_git;
        assert!(own_git(dir.path()) && !own_git(&dir.path().join("Alpha")), "but known to be there");
        assert!(entries[0].is_dir && !entries[2].is_dir);
        assert_eq!(entries[0].path, dir.path().join("Alpha"));
    }

    #[test]
    fn a_git_file_of_a_linked_worktree_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".git"), "gitdir: elsewhere").unwrap();
        std::fs::write(dir.path().join("main.rs"), "").unwrap();
        assert_eq!(names(&list_dir(dir.path()).unwrap()), ["main.rs"]);
        assert!(FolderRead::of(dir.path().to_path_buf()).own_git);
    }

    #[test]
    fn links_are_known_as_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("shared")).unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(root.join("shared"), root.join("vendor"));
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(root.join("shared"), root.join("vendor"));
        // Making links takes a right that Windows doesn't give everyone.
        if linked.is_err() {
            return;
        }
        let entries = list_dir(root).unwrap();
        let seen: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.is_dir, e.link)).collect();
        assert_eq!(seen, [("shared", true, false), ("vendor", true, true)], "a link to a folder shows as one");

        let mut state = FilesState::default();
        state.listings.insert(root.to_path_buf(), Listing::Ready(entries));
        assert!(state.is_link(&root.join("vendor")) && !state.is_link(&root.join("shared")));
        assert!(!state.is_ignored(&root.join("vendor")));
        assert!(!state.is_link(&root.join("gone")) && !state.is_link(&root.join("shared/not/read")));
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(list_dir(&dir.path().join("gone")).is_err());
    }

    /// What `list_dir` says of each entry: its name, with `~` when it is ignored.
    fn marked(dir: &Path) -> Vec<String> {
        list_dir(dir).unwrap().iter().map(|e| format!("{}{}", e.name, if e.ignored { "~" } else { "" })).collect()
    }

    #[test]
    fn what_git_ignores_is_marked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "target/\n*.log\n").unwrap();
        for f in ["main.rs", "build.log", ".env"] {
            std::fs::write(root.join(f), "").unwrap();
        }
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join("src/gen")).unwrap();
        std::fs::write(root.join("src/.gitignore"), "gen/\n").unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();

        assert_eq!(marked(root), ["src", "target~", ".env", ".gitignore", "build.log~", "main.rs"]);
        assert_eq!(marked(&root.join("src")), ["gen~", ".gitignore", "lib.rs"], "rules of the folder itself");
        // Rules from folders above count too; the inside of an ignored folder
        // isn't matched by them (rows() dims it).
        std::fs::write(root.join("src/notes.log"), "").unwrap();
        assert_eq!(marked(&root.join("src")), ["gen~", ".gitignore", "lib.rs", "notes.log~"]);
        assert_eq!(marked(&root.join("target")), ["debug"]);
    }

    #[test]
    fn outside_a_repository_gitignore_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(dir.path().join("a.log"), "").unwrap();
        assert_eq!(marked(dir.path()), [".gitignore", "a.log"], "as in git");
    }

    fn entry(path: &str, is_dir: bool) -> Entry {
        let path = PathBuf::from(path);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        Entry { name, path, is_dir, link: false, ignored: false }
    }

    /// Each line as `depth:text`, `▸`/`▾` marking closed and open folders and
    /// `~` dimmed entries.
    fn lines(root: &str, state: &FilesState) -> Vec<String> {
        marked_lines(root, state, None)
    }

    /// [`lines`], each followed by its mark for what is not committed: a
    /// changed entry's letter (in brackets when the change is ignored), or
    /// how many changes a folder holds.
    fn marked_lines(root: &str, state: &FilesState, changed: Option<&Changed>) -> Vec<String> {
        rows(Path::new(root), state, changed)
            .into_iter()
            .map(|r| match r {
                Row::Entry { entry, depth, open, dim, mark, menu, leaving } => {
                    let chevron = match (entry.is_dir, open) {
                        (true, true) => "▾",
                        (true, false) => "▸",
                        _ => "",
                    };
                    let dim = if dim { "~" } else { "" };
                    let mark = match mark {
                        Some(Mark::Changed(Change { status, ignored: false })) => format!(" {}", status.letter()),
                        Some(Mark::Changed(Change { status, ignored: true })) => format!(" [{}]", status.letter()),
                        Some(Mark::Holds(n)) => format!(" {n}"),
                        None => String::new(),
                    };
                    let menu = if menu { "[menu]" } else { "" };
                    let leaving = if leaving { "[leaving]" } else { "" };
                    format!("{depth}:{chevron}{}{dim}{mark}{menu}{leaving}", entry.name)
                }
                Row::Note { text, depth, .. } => format!("{depth}:({text})"),
                Row::NewFile { new, depth } => {
                    format!("{depth}:[new {} {:?}]", if new.folder { "folder" } else { "file" }, new.name)
                }
                Row::Rename { entry, rename, depth, .. } => {
                    format!("{depth}:[rename {} {:?}]", entry.name, rename.name)
                }
            })
            .collect()
    }

    fn naming(dir: &str, name: &str) -> Option<NewFile> {
        Some(NewFile { dir: dir.into(), name: name.into(), error: None, creating: false, folder: false })
    }

    #[test]
    fn a_new_file_is_named_at_the_top_of_its_folder() {
        let mut state = FilesState::default();
        state.listings.insert("/r".into(), Listing::Ready(vec![entry("/r/src", true), entry("/r/x.md", false)]));
        state.listings.insert("/r/src".into(), Listing::Ready(vec![entry("/r/src/lib.rs", false)]));
        state.expanded.insert("/r/src".into());
        state.new_file = naming("/r/src", "main");
        assert_eq!(lines("/r", &state), ["0:▾src", "1:[new file \"main\"]", "1:lib.rs", "0:x.md"]);
        state.new_file = naming("/r", "");
        assert_eq!(lines("/r", &state), ["0:[new file \"\"]", "0:▾src", "1:lib.rs", "0:x.md"]);
        // Not "This folder is empty." under it.
        state.listings.insert("/r".into(), Listing::Ready(Vec::new()));
        assert_eq!(lines("/r", &state), ["0:[new file \"\"]"]);
        state.new_file = Some(NewFile { folder: true, ..naming("/r", "docs").unwrap() });
        assert_eq!(lines("/r", &state), ["0:[new folder \"docs\"]"]);
    }

    #[test]
    fn an_entry_is_renamed_in_its_place() {
        let mut state = FilesState::default();
        state.listings.insert("/r".into(), Listing::Ready(vec![entry("/r/src", true), entry("/r/x.md", false)]));
        state.listings.insert("/r/src".into(), Listing::Ready(vec![entry("/r/src/lib.rs", false)]));
        state.expanded.insert("/r/src".into());
        let renaming = |path: &str, name: &str| {
            Some(Rename { path: path.into(), name: name.into(), error: None, renaming: false })
        };
        state.rename = renaming("/r/src/lib.rs", "main.rs");
        assert_eq!(lines("/r", &state), ["0:▾src", "1:[rename lib.rs \"main.rs\"]", "0:x.md"]);
        // A folder keeps what is shown inside it.
        state.rename = renaming("/r/src", "lib");
        assert_eq!(lines("/r", &state), ["0:[rename src \"lib\"]", "1:lib.rs", "0:x.md"]);

        let slots: Vec<Slot> = rows(Path::new("/r"), &state, None).iter().map(slot).collect();
        let src = Slot { id: RowId::Entry("/r/src".into()), entry: None, folder: "/r/src".into() };
        assert_eq!(slots[0], src, "not dragged while it is named; known as the entry it is");
        assert_eq!(slots[1].entry, Some("/r/src/lib.rs".into()));
    }

    #[test]
    fn what_is_being_deleted_is_left_alone() {
        let mut state = FilesState::default();
        state.listings.insert("/r".into(), Listing::Ready(vec![entry("/r/src", true), entry("/r/x.md", false)]));
        state.listings.insert("/r/src".into(), Listing::Ready(vec![entry("/r/src/lib.rs", false)]));
        state.expanded.insert("/r/src".into());
        state.deleting.insert("/r/src".into());
        assert_eq!(lines("/r", &state), ["0:▾src[leaving]", "1:lib.rs[leaving]", "0:x.md"], "with all in it");
        let leaving = |path: &str| state.leaving(Path::new(path));
        assert!(leaving("/r/src") && leaving("/r/src/lib.rs") && leaving("/r/src/not/read/yet"));
        assert!(!leaving("/r") && !leaving("/r/x.md") && !leaving("/r/src2"), "a folder named alike stays");
        let dragged: Vec<bool> = rows(Path::new("/r"), &state, None).iter().map(|r| slot(r).entry.is_some()).collect();
        assert_eq!(dragged, [false, false, true]);
    }

    #[test]
    fn a_name_is_selected_up_to_its_extension() {
        let selected = |path: &str, is_dir| name_to_type_over(Path::new(path), is_dir);
        assert_eq!(selected("/r/notes.md", false), 5);
        assert_eq!(selected("/r/archive.tar.gz", false), 11);
        assert_eq!(selected("/r/.gitignore", false), 10, "no extension");
        assert_eq!(selected("/r/Makefile", false), 8);
        assert_eq!(selected("/r/my.folder", true), 9, "a folder has none");
        assert_eq!(selected("/r/naïve.txt", false), 5, "characters, not bytes");
    }

    #[test]
    fn new_file_names_stay_in_their_folder() {
        let dir = Path::new("/r");
        assert_eq!(new_file_path(dir, " notes.md "), Ok(dir.join("notes.md")));
        assert_eq!(new_file_path(dir, "docs/notes.md"), Ok(dir.join("docs/notes.md")));
        for bad in ["", "  ", "../x", "a/../../x", "/etc/x", ".", "docs/"] {
            assert!(new_file_path(dir, bad).is_err(), "{bad:?}");
        }
        #[cfg(windows)]
        for bad in [r"C:\x", r"\x", r"docs\", "notes.", "docs./notes.md"] {
            assert!(new_file_path(dir, bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn creating_a_file_makes_its_folders_and_keeps_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        create_file(&root.join("a.txt")).unwrap();
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"");
        create_file(&root.join("docs/deep/b.md")).unwrap();
        assert!(root.join("docs/deep/b.md").is_file());

        std::fs::write(root.join("a.txt"), "kept").unwrap();
        assert_eq!(create_file(&root.join("a.txt")), Err("a.txt already exists".into()));
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "kept");
        assert_eq!(create_file(&root.join("docs")), Err("docs already exists".into()), "a folder");
        assert!(create_file(&root.join("a.txt/c.txt")).is_err(), "a file in the way of a folder");
    }

    #[test]
    fn creating_a_folder_makes_the_folders_on_the_way_and_keeps_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        create_folder(&root.join("docs")).unwrap();
        create_folder(&root.join("src/deep/er")).unwrap();
        assert!(root.join("docs").is_dir() && root.join("src/deep/er").is_dir());

        std::fs::write(root.join("docs/kept.md"), "kept").unwrap();
        assert_eq!(create_folder(&root.join("docs")), Err("docs already exists".into()));
        assert_eq!(create_folder(&root.join("docs/kept.md")), Err("kept.md already exists".into()), "a file");
        assert_eq!(std::fs::read_to_string(root.join("docs/kept.md")).unwrap(), "kept");
        assert!(create_folder(&root.join("docs/kept.md/x")).is_err(), "a file in the way");
    }

    #[test]
    fn open_folders_show_their_listing_below_them() {
        let mut state = FilesState::default();
        state.listings.insert(
            "/r".into(),
            Listing::Ready(vec![entry("/r/src", true), entry("/r/docs", true), entry("/r/x.md", false)]),
        );
        state.listings.insert("/r/src".into(), Listing::Ready(vec![entry("/r/src/lib", true)]));
        state.expanded.insert("/r/src".into());
        state.expanded.insert("/r/src/lib".into());
        state.expanded.insert("/r/x.md".into());
        assert_eq!(
            lines("/r", &state),
            ["0:▾src", "1:▾lib", "2:(Loading…)", "0:▸docs", "0:x.md"],
            "an open folder not read yet says so; files never open"
        );
    }

    #[test]
    fn a_refresh_reads_the_open_folders_on_screen() {
        let mut state = FilesState::default();
        state.listings.insert("/r".into(), Listing::Ready(vec![entry("/r/a", true), entry("/r/b", true)]));
        state.listings.insert("/r/a".into(), Listing::Ready(vec![entry("/r/a/x", true)]));
        state.listings.insert("/r/b".into(), Listing::Ready(vec![entry("/r/b/y", true)]));
        // b/y is open but b isn't, so it isn't on screen; a/x is, but not read yet.
        state.expanded.extend(["/r/a".into(), "/r/a/x".into(), "/r/b/y".into()]);
        let dirs: Vec<PathBuf> = ["/r", "/r/a", "/r/a/x"].into_iter().map(PathBuf::from).collect();
        assert_eq!(shown_dirs(Path::new("/r"), &state), dirs);
        assert_eq!(shown_dirs(Path::new("/r/a"), &state), dirs[1..]);
    }

    #[test]
    fn open_folders_new_to_a_listing_are_read() {
        let expanded: HashSet<PathBuf> = ["/r/a".into(), "/r/b".into(), "/r/x.md".into()].into();
        let old = Listing::Ready(vec![entry("/r/a", true), entry("/r/c", true)]);
        let new = [entry("/r/a", true), entry("/r/b", true), entry("/r/c", true), entry("/r/x.md", false)];
        assert_eq!(appeared(Some(&old), &new, &expanded), [PathBuf::from("/r/b")], "b came back; a was there");
        let all_open = [PathBuf::from("/r/a"), PathBuf::from("/r/b")];
        assert_eq!(appeared(None, &new, &expanded), all_open, "a first listing");
        assert_eq!(appeared(Some(&Listing::Failed("denied".into())), &new, &expanded), all_open);
    }

    #[test]
    fn a_menu_belongs_to_its_entry_and_takes_no_line() {
        let mut state = FilesState::default();
        state.listings.insert("/r".into(), Listing::Ready(vec![entry("/r/src", true), entry("/r/x.md", false)]));
        state.listings.insert("/r/src".into(), Listing::Ready(vec![entry("/r/src/lib.rs", false)]));
        state.expanded.insert("/r/src".into());
        state.menu = Some(Menu::Entry("/r/src".into()));
        assert_eq!(lines("/r", &state), ["0:▾src[menu]", "1:lib.rs", "0:x.md"]);
        state.menu = Some(Menu::Entry("/r/src/lib.rs".into()));
        assert_eq!(lines("/r", &state), ["0:▾src", "1:lib.rs[menu]", "0:x.md"]);
        state.menu = Some(Menu::Entry("/r".into()));
        assert_eq!(lines("/r", &state), ["0:▾src", "1:lib.rs", "0:x.md"], "the folder's own is at the top");
        state.menu = Some(Menu::Space("/r/src".into()));
        assert_eq!(lines("/r", &state), ["0:▾src", "1:lib.rs", "0:x.md"], "at the pointer, not under src");
    }

    #[test]
    fn a_markdown_file_can_be_read_formatted_from_its_menu() {
        let offers = |path: &str, is_dir: bool, own: bool| {
            let menu = file_menu(PathBuf::from(path), is_dir, own, false, false);
            crate::connections::tests::simulator_of(menu).find("Read formatted").is_ok()
        };
        assert!(offers("/r/README.md", false, true));
        assert!(offers("/r/docs/Guide.MARKDOWN", false, true));
        assert!(!offers("/r/src/lib.rs", false, true), "not other files");
        assert!(!offers("/r/notes.md", true, true), "not a folder named like one");
        assert!(!offers("/r/README.md", false, false), "not the menu of empty space");
    }

    #[test]
    fn a_link_to_a_folder_opens_it_in_the_files_tab() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(project.join("crates/core")).unwrap();
        let mut app = crate::editor::tests::app_with_a_project(dir.path(), &project);
        let _ = app.update(Message::ShowPanel(SideTab::Files));
        let _ = app.show_folder_in_files(project.join("crates/core"));
        assert!(
            app.files.expanded.contains(&project.join("crates"))
                && app.files.expanded.contains(&project.join("crates/core"))
        );
        assert!(app.error.is_none());
        let _ = app.show_folder_in_files(dir.path().join("elsewhere"));
        assert!(app.error.take().is_some_and(|e| e.contains("outside")));
    }

    #[test]
    fn notes_know_their_folder() {
        let mut state = FilesState::default();
        state.listings.insert("/r".into(), Listing::Ready(vec![entry("/r/src", true)]));
        state.expanded.insert("/r/src".into());
        let dirs: Vec<PathBuf> = rows(Path::new("/r"), &state, None)
            .into_iter()
            .filter_map(|r| match r {
                Row::Note { dir, .. } => Some(dir),
                _ => None,
            })
            .collect();
        assert_eq!(dirs, [PathBuf::from("/r/src")], "src's Loading…");
        state.listings.insert("/r".into(), Listing::Ready(Vec::new()));
        assert!(matches!(&rows(Path::new("/r"), &state, None)[..], [Row::Note { dir, .. }] if dir == Path::new("/r")));
    }

    #[test]
    fn the_inside_of_an_ignored_folder_is_dimmed_too() {
        let mut state = FilesState::default();
        let ignored = Entry { ignored: true, ..entry("/r/target", true) };
        state.listings.insert("/r".into(), Listing::Ready(vec![entry("/r/src", true), ignored]));
        state.listings.insert("/r/target".into(), Listing::Ready(vec![entry("/r/target/debug", true)]));
        state.listings.insert("/r/target/debug".into(), Listing::Ready(vec![entry("/r/target/debug/app", false)]));
        state.expanded.extend(["/r/target".into(), "/r/target/debug".into()]);
        assert_eq!(lines("/r", &state), ["0:▸src", "0:▾target~", "1:▾debug~", "2:app~"]);
    }

    /// A tree whose folders are all open: `/r/src/git`, `/r/docs/guide`
    /// and `/r/target/debug`, the last ignored by git.
    fn open_tree() -> FilesState {
        let mut state = FilesState::default();
        let ignored = Entry { ignored: true, ..entry("/r/target", true) };
        let listings = [
            ("/r", vec![entry("/r/docs", true), entry("/r/src", true), ignored, entry("/r/Cargo.toml", false)]),
            ("/r/docs", vec![entry("/r/docs/guide", true), entry("/r/docs/index.md", false)]),
            ("/r/docs/guide", vec![entry("/r/docs/guide/intro.md", false)]),
            ("/r/src", vec![entry("/r/src/git", true), entry("/r/src/lib.rs", false), entry("/r/src/main.rs", false)]),
            ("/r/src/git", vec![entry("/r/src/git/app.cfg", false), entry("/r/src/git/log.rs", false)]),
            ("/r/target", vec![entry("/r/target/debug", true)]),
            ("/r/target/debug", vec![entry("/r/target/debug/app", false)]),
        ];
        for (dir, entries) in listings {
            state.listings.insert(dir.into(), Listing::Ready(entries));
            state.expanded.insert(dir.into());
        }
        state
    }

    fn change(status: FileStatus) -> Change {
        Change { status, ignored: false }
    }

    #[test]
    fn changed_files_and_the_folders_they_are_in_are_marked() {
        let mut state = open_tree();
        let changes = [
            ("src/main.rs", change(FileStatus::Modified)),
            ("src/git/log.rs", change(FileStatus::Added)),
            ("src/git/gone.rs", change(FileStatus::Deleted)),
            ("src/git/app.cfg", Change { status: FileStatus::Modified, ignored: true }),
            ("target/debug/app", change(FileStatus::Modified)),
        ];
        let changed = Changed::of(Path::new("/r"), changes);
        let marked = [
            "0:▾docs",
            "1:▾guide",
            "2:intro.md",
            "1:index.md",
            "0:▾src 3",
            "1:▾git 2",
            "2:app.cfg [M]",
            "2:log.rs A",
            "1:lib.rs",
            "1:main.rs M",
            "0:▾target~ 1",
            "1:▾debug~ 1",
            "2:app~ M",
            "0:Cargo.toml",
        ];
        assert_eq!(marked_lines("/r", &state, Some(&changed)), marked, "a deleted file counts; an ignored one doesn't");
        let unmarked = |r: &Row<'_>| matches!(r, Row::Entry { mark: None, .. });
        assert!(rows(Path::new("/r"), &state, None).iter().all(unmarked), "git could not tell: no marks");

        // A closed folder says what waits in it.
        state.expanded.remove(Path::new("/r/src"));
        assert_eq!(marked_lines("/r", &state, Some(&changed))[4..6], ["0:▸src 3", "0:▾target~ 1"]);
        // A session in a folder of the working tree shows that folder's.
        assert_eq!(marked_lines("/r/src/git", &state, Some(&changed)), ["0:app.cfg [M]", "0:log.rs A"]);
    }

    #[test]
    fn all_in_a_new_folder_is_new_with_it() {
        let mut state = open_tree();
        let changed = Changed::of(Path::new("/r"), [("docs/", change(FileStatus::Untracked))]);
        let docs = ["0:▾docs U", "1:▾guide U", "2:intro.md U", "1:index.md U", "0:▾src"];
        assert_eq!(marked_lines("/r", &state, Some(&changed))[..5], docs, "git names the folder alone");
        // As a session in it shows it.
        assert_eq!(marked_lines("/r/docs/guide", &state, Some(&changed)), ["0:intro.md U"]);

        // What git leaves out of it is not to be committed.
        let ignored = Entry { ignored: true, ..entry("/r/docs/guide", true) };
        state.listings.insert("/r/docs".into(), Listing::Ready(vec![ignored, entry("/r/docs/index.md", false)]));
        let docs = ["0:▾docs U", "1:▾guide~", "2:intro.md~", "1:index.md U"];
        assert_eq!(marked_lines("/r", &state, Some(&changed))[..4], docs);

        // Another repository in it is one thing to git, which its files are not part of.
        state.listings.insert("/r/docs".into(), Listing::Ready(vec![entry("/r/docs/guide", true)]));
        state.own_git.insert("/r/docs/guide".into());
        assert_eq!(marked_lines("/r", &state, Some(&changed))[..3], ["0:▾docs U", "1:▾guide U", "2:intro.md"]);
        let ignored = Entry { ignored: true, ..entry("/r/docs/guide", true) };
        state.listings.insert("/r/docs".into(), Listing::Ready(vec![ignored, entry("/r/docs/index.md", false)]));
        state.own_git.clear();

        // A new link to a folder shows files that are new where they are, if they are.
        let link = Entry { link: true, ..entry("/r/docs", true) };
        let top = vec![link, entry("/r/src", true)];
        state.listings.insert("/r".into(), Listing::Ready(top));
        assert_eq!(
            marked_lines("/r", &state, Some(&changed))[..4],
            ["0:▾docs U", "1:▾guide~", "2:intro.md~", "1:index.md"]
        );
    }

    #[test]
    fn errors_empty_folders_and_long_listings_are_noted() {
        let mut state = FilesState::default();
        assert_eq!(lines("/r", &state), ["0:(Loading…)"]);
        state.listings.insert("/r".into(), Listing::Failed("denied".into()));
        assert_eq!(lines("/r", &state), ["0:(Can't read this folder: denied)"]);
        state.listings.insert("/r".into(), Listing::Ready(Vec::new()));
        assert_eq!(lines("/r", &state), ["0:(This folder is empty.)"]);
        let many = (0..MAX_ENTRIES + 5).map(|i| entry(&format!("/r/f{i}"), false)).collect();
        state.listings.insert("/r".into(), Listing::Ready(many));
        let shown = lines("/r", &state);
        assert_eq!(shown.len(), MAX_ENTRIES + 1);
        assert_eq!(shown.last().unwrap(), "0:(… 5 more)");
    }
}
