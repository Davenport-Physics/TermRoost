//! The search dialog: finds text in the files of the session's folder, and
//! replaces it.
//!
//! It opens over everything else, from a shortcut or from the Files tab.
//! Searches are kept in tabs, with what they found, until their tab is
//! closed: opening the dialog again shows them as they were. Each folder
//! searched has tabs of its own, so sessions in the same folder share them.
//!
//! A search starts a moment after the last key, runs on a thread (see
//! [`engine`]) and lists what it finds as it goes: the matches, under their
//! files. One of them is selected, with the arrow keys or a click, and the
//! lines around it are shown below the list. Enter or a double click opens
//! its file at that line.
//!
//! Matches are replaced one at a time, a file at a time, or all at once
//! after a question (see [`replace`]). What is searched and replaced is what
//! is on disk: a file with changes that aren't saved in the built-in editor
//! is left alone.

mod view;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iced::Task;
use iced::keyboard::key::Named;
use iced::keyboard::{Key, Modifiers};
use iced::widget::operation::{self, AbsoluteOffset};

use crate::app::{App, Dialog, Message};
use crate::editor::{DocKind, EditorMsg};
use crate::files::try_on_thread;
use engine::{Context, Event, FileHits, Filters, Hit, Matcher, Query, Summary};
use replace::Replacement;
use termroost_core::Machine;
use termroost_core::search::{engine, replace};

/// Widget ids of the field searched for and of what replaces it, for
/// focusing them.
pub const SEARCH_INPUT: &str = "search-input";
const REPLACE_INPUT: &str = "search-replace-input";
/// Widget ids of the list of matches and of the lines around one, for
/// scrolling them.
const RESULTS: &str = "search-results";
const AROUND_MATCH: &str = "search-around";

/// How long after the last key a search starts.
const TYPING_PAUSE: Duration = Duration::from_millis(250);
/// The height of a line of the list of matches.
const ROW: f32 = 24.0;
/// The height of a line around a match, and the size of its text.
const LINE: f32 = 19.0;
const LINE_TEXT: f32 = 12.0;
/// The height of what is over those lines: their file's name.
const AROUND_HEADER: f32 = 26.0;
/// How many lines are read before and after a match's own.
const AROUND: usize = 60;

/// A search, unique across folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SearchId(u64);

/// A line of the list of matches: a file's, or one of its matches'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowRef {
    file: usize,
    hit: Option<usize>,
}

/// A switch of a search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    MatchCase,
    WholeWord,
    Regex,
    /// Also search what git ignores.
    IgnoredToo,
    /// Show the field for what replaces matches.
    Replacing,
    PreserveCase,
}

/// A field of a search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Text,
    Replace,
    Include,
    Exclude,
}

/// From the selected match to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
    PageUp,
    PageDown,
}

/// The step an arrow or page key asks for.
pub fn step_of(key: &Key, mods: Modifiers) -> Option<Step> {
    if mods.control() || mods.alt() || mods.logo() {
        return None;
    }
    match key {
        Key::Named(Named::ArrowUp) => Some(Step::Up),
        Key::Named(Named::ArrowDown) => Some(Step::Down),
        Key::Named(Named::PageUp) => Some(Step::PageUp),
        Key::Named(Named::PageDown) => Some(Step::PageDown),
        _ => None,
    }
}

/// Which of the listed matches to replace: one (of a file, by their places
/// in the list), a file's, or all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Hit(usize, usize),
    File(usize),
    All,
}

/// What to replace in a file, and which of its listed matches stay.
struct Job {
    path: PathBuf,
    replace: Vec<Range<usize>>,
    keep: Vec<Range<usize>>,
}

/// How many replacings are rewriting files, or about to.
static WRITING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());
/// How long quitting waits for them: a file on a drive that went away is
/// not waited for forever.
const WRITING_WAIT: Duration = Duration::from_secs(10);

/// Files being rewritten, from when that is planned until it is over.
struct Writing;

impl Writing {
    fn begin() -> Writing {
        *WRITING.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Writing
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        *WRITING.0.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        WRITING.1.notify_all();
    }
}

/// Waits until no file is being rewritten: quitting in the middle of that
/// would leave a file cut short.
pub fn wait_for_writing() {
    let until = Instant::now() + WRITING_WAIT;
    let mut writing = WRITING.0.lock().unwrap_or_else(PoisonError::into_inner);
    while *writing > 0 {
        let Some(left) = until.checked_duration_since(Instant::now()).filter(|left| !left.is_zero()) else { return };
        writing = WRITING.1.wait_timeout(writing, left).unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// Matches to replace, in the files of a search.
struct Plan {
    id: SearchId,
    /// The search that listed them (see [`Search::started`]).
    started: u64,
    /// The computer the files are on.
    machine: Machine,
    query: Query,
    with: Replacement,
    jobs: Vec<Job>,
    /// Files that are left alone, and why.
    left: Vec<Written>,
    /// Held until the files are rewritten, or it is given up.
    writing: Writing,
}

impl Plan {
    /// Rewrites the files, and says how it went for each.
    fn run(self) -> Vec<Written> {
        let Plan { machine, query, with, jobs, mut left, writing, .. } = self;
        left.extend(jobs.into_iter().map(|Job { path, replace, keep }| Written {
            asked: replace.len(),
            result: machine.replace_in_file(&path, &query, &with, &replace, &keep),
            path,
        }));
        drop(writing);
        left
    }
}

/// How replacing went for a file.
#[derive(Clone, Debug)]
pub struct Written {
    path: PathBuf,
    /// How many matches were to be replaced.
    asked: usize,
    /// The file's other listed matches, where they are now; or why
    /// nothing was replaced.
    result: Result<Vec<Hit>, String>,
}

/// What the last replacing did.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Said {
    text: String,
    /// Some files were left alone.
    failed: bool,
}

/// The lines around the selected match.
#[derive(Clone, Debug)]
struct Around {
    path: PathBuf,
    /// The match's line, from 0.
    line: u32,
    /// Or why the file can't be shown.
    lines: Result<Context, String>,
}

#[derive(Clone, Debug)]
pub enum SearchMsg {
    /// Show the dialog (with the field for replacing), or close it when it
    /// is open already.
    Open {
        replace: bool,
    },
    /// Show the dialog, to search this folder of the session's.
    OpenIn(PathBuf),
    /// A field of the search shown changed.
    Typed(Field, String),
    Toggle(Flag),
    /// A pause in typing, if the fields changed that many times.
    Due(SearchId, u64),
    /// News from the thread searching, of the search started as that one.
    News(SearchId, u64, Event),
    /// That search could not start: the folder's computer can't be asked.
    Failed(SearchId, u64, String),
    /// Search again for what the list shows.
    Again,
    /// A match was clicked.
    Select(usize, usize),
    /// Open the file of a match at its line.
    OpenHit(usize, usize),
    /// Enter: search now if the fields changed, else open the selected match.
    Enter,
    Move(Step),
    /// Show or hide a file's matches.
    Fold(usize),
    /// Hide the matches of every file, or show them.
    FoldAll(bool),
    /// Take a file, or one of its matches, off the list.
    Dismiss(usize, Option<usize>),
    /// The list was scrolled this far down.
    Scrolled(f32),
    /// The lines around the match at this line and column of this file
    /// were read.
    Around(SearchId, PathBuf, (u32, u32), Result<Context, String>),
    NewTab,
    ShowTab(SearchId),
    CloseTab(SearchId),
    CloseAll,
    /// Replace matches; all of them only after asking.
    Replace(Target),
    /// The answer: replace them all.
    ReplaceAll,
    /// Or not.
    KeepAll,
    /// Files were rewritten, for the search started as that one.
    Replaced(SearchId, u64, Vec<Written>),
}

impl SearchMsg {
    /// Whether the message may be logged: not what the user types, nor
    /// what is in their files.
    pub fn loggable(&self) -> bool {
        !matches!(
            self,
            SearchMsg::Typed(..)
                | SearchMsg::News(..)
                | SearchMsg::Around(..)
                | SearchMsg::Replaced(..)
                | SearchMsg::Scrolled(_)
        )
    }
}

/// One search: what is typed into its fields, and what it found.
pub struct Search {
    id: SearchId,
    /// The folder it searches, and the computer that is on.
    root: PathBuf,
    machine: Machine,
    /// Its fields and switches.
    query: Query,
    with: Replacement,
    /// The field for what replaces matches is shown.
    replacing: bool,
    /// The search that found what is listed, ready to match again.
    ran: Option<(Query, Matcher)>,
    /// The search under way, which stops when this is let go of.
    running: Option<Running>,
    /// How many times its fields changed: a search waits for a pause.
    typed: u64,
    /// How many searches it started: news of an earlier one is old.
    started: u64,
    files: Vec<FileHits>,
    /// Files whose matches are not listed.
    folded: HashSet<PathBuf>,
    /// The lines of the list.
    rows: Vec<RowRef>,
    /// How many matches are listed.
    hits: usize,
    /// How the search ended, once it has.
    summary: Option<Summary>,
    /// What was typed that can't be searched for, and why.
    error: Option<(Query, String)>,
    /// The selected match: its file and itself, by their places in the list.
    selected: Option<(usize, usize)>,
    /// How far down the list is scrolled.
    scroll: f32,
    around: Option<Around>,
    /// Asking before replacing every match.
    asking: bool,
    /// Files are being rewritten.
    writing: bool,
    said: Option<Said>,
}

/// A search under way on a thread. Letting go of it stops the thread.
struct Running(Arc<AtomicBool>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// `n` of something: "1 match", "3 matches", "10,000 matches".
fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        return format!("1 {one}");
    }
    let digits = n.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("{grouped} {many}")
}

impl Search {
    fn new(id: SearchId, root: PathBuf, machine: Machine) -> Search {
        Search {
            id,
            root,
            machine,
            query: Query::default(),
            with: Replacement::default(),
            replacing: false,
            ran: None,
            running: None,
            typed: 0,
            started: 0,
            files: Vec::new(),
            folded: HashSet::new(),
            rows: Vec::new(),
            hits: 0,
            summary: None,
            error: None,
            selected: None,
            scroll: 0.0,
            around: None,
            asking: false,
            writing: false,
            said: None,
        }
    }

    /// A search with this one's switches and files, and nothing typed.
    fn like(&self, id: SearchId) -> Search {
        let mut new = Search::new(id, self.root.clone(), self.machine.clone());
        new.query = Query { text: String::new(), ..self.query.clone() };
        new.with = Replacement { text: String::new(), ..self.with.clone() };
        new.replacing = self.replacing;
        new
    }

    /// Its name on its tab.
    fn label(&self) -> String {
        const MAX: usize = 24;
        let text = self.query.text.trim();
        if text.is_empty() {
            "New search".to_owned()
        } else if text.chars().count() > MAX {
            format!("{}…", text.chars().take(MAX - 1).collect::<String>())
        } else {
            text.to_owned()
        }
    }

    /// Nothing typed, nothing found.
    fn is_empty(&self) -> bool {
        self.query.text.is_empty() && self.files.is_empty()
    }

    /// Forgets what was found.
    fn forget(&mut self) {
        self.files.clear();
        self.folded.clear();
        self.rows.clear();
        self.hits = 0;
        self.summary = None;
        self.selected = None;
        self.scroll = 0.0;
        self.around = None;
    }

    /// The fields changed since the search that found what is listed, or
    /// since they were found to be nothing to search for.
    fn stale(&self) -> bool {
        match (&self.ran, &self.error) {
            (Some((ran, _)), _) => *ran != self.query,
            (None, Some((refused, _))) => *refused != self.query,
            (None, None) => !self.query.text.is_empty(),
        }
    }

    /// Why what is typed can't be searched for, if it can't.
    fn why_not(&self) -> Option<&str> {
        self.error.as_ref().map(|(_, why)| why.as_str())
    }

    /// Lists more files with matches; the first match is selected.
    fn add(&mut self, found: Vec<FileHits>) {
        self.files.extend(found.into_iter().filter(|f| !f.hits.is_empty()));
        self.list();
        if self.selected.is_none() && !self.files.is_empty() {
            self.selected = Some((0, 0));
        }
    }

    fn is_folded(&self, file: usize) -> bool {
        self.files.get(file).is_some_and(|f| self.folded.contains(&f.path))
    }

    /// Works out the lines of the list again.
    fn list(&mut self) {
        self.rows.clear();
        self.hits = 0;
        for (file, found) in self.files.iter().enumerate() {
            self.hits += found.hits.len();
            self.rows.push(RowRef { file, hit: None });
            if !self.folded.contains(&found.path) {
                self.rows.extend((0..found.hits.len()).map(|hit| RowRef { file, hit: Some(hit) }));
            }
        }
    }

    /// The line of the list a match is on, or its file's when the file's
    /// matches aren't listed.
    fn row_of(&self, (file, hit): (usize, usize)) -> Option<usize> {
        let own = self.rows.iter().position(|r| r.file == file && r.hit == Some(hit));
        own.or_else(|| self.rows.iter().position(|r| r.file == file))
    }

    /// The selected match's line is in view in a list `height` tall.
    fn selected_in_view(&self, height: f32) -> bool {
        let row = self.selected.and_then(|at| self.row_of(at));
        row.is_some_and(|row| (row + 1) as f32 * ROW > self.scroll && (row as f32) * ROW < self.scroll + height)
    }

    fn selected_hit(&self) -> Option<(&FileHits, &Hit)> {
        let (file, hit) = self.selected?;
        let file = self.files.get(file)?;
        Some((file, file.hits.get(hit)?))
    }

    /// Selects another match, `page` lines of the list away for a page.
    /// Whether another one is selected now.
    fn step(&mut self, step: Step, page: usize) -> bool {
        let at = self.selected.and_then(|at| self.row_of(at));
        let matches = |r: &(usize, &RowRef)| r.1.hit.is_some();
        let down = |from: usize, n: usize| {
            let mut below = self.rows.iter().enumerate().skip(from).filter(matches);
            let last = below.clone().next_back();
            below.nth(n).or(last)
        };
        let up = |to: usize, n: usize| {
            let mut above = self.rows.iter().enumerate().take(to).rev().filter(matches);
            let first = above.clone().next_back();
            above.nth(n).or(first)
        };
        let next = match (step, at) {
            (Step::Down | Step::PageDown, None) => down(0, 0),
            (Step::Up | Step::PageUp, None) => None,
            (Step::Down, Some(at)) => down(at + 1, 0),
            (Step::PageDown, Some(at)) => down(at + 1, page.saturating_sub(1)),
            (Step::Up, Some(at)) => up(at, 0),
            (Step::PageUp, Some(at)) => up(at, page.saturating_sub(1)),
        };
        let next = next.and_then(|(_, r)| Some((r.file, r.hit?)));
        let moved = next.is_some() && next != self.selected;
        if moved {
            self.selected = next;
        }
        moved
    }

    /// Takes a file off the list, or one of its matches (and the file with
    /// its last one). The match selected stays so, or the one after it is.
    fn dismiss(&mut self, file: usize, hit: Option<usize>) {
        let Some(found) = self.files.get_mut(file) else { return };
        match hit {
            Some(hit) if hit < found.hits.len() => {
                found.hits.remove(hit);
                // The selected match, further down the file, moved up.
                if let Some((f, h)) = &mut self.selected
                    && *f == file
                    && *h > hit
                {
                    *h -= 1;
                }
            }
            Some(_) => return,
            None => found.hits.clear(),
        }
        self.mend();
    }

    /// Lists the files again after some of their matches went, without
    /// those that have none left. The selection stays on a match: its own
    /// file's, else the first of the file that took its place.
    fn mend(&mut self) {
        // The selected file by its path: its place may change.
        let selected = self.selected.and_then(|(f, h)| Some((self.files.get(f)?.path.clone(), f, h)));
        self.files.retain(|f| !f.hits.is_empty());
        self.selected = match selected {
            _ if self.files.is_empty() => None,
            Some((path, f, h)) => match self.files.iter().position(|file| file.path == path) {
                Some(f) => Some((f, h.min(self.files[f].hits.len() - 1))),
                None => Some((f.min(self.files.len() - 1), 0)),
            },
            None => Some((0, 0)),
        };
        self.list();
    }

    /// What is asked before every listed match is replaced.
    fn question(&self) -> String {
        let found = format!("{} in {}", count(self.hits, "match", "matches"), count(self.files.len(), "file", "files"));
        let mut what = match self.with.text.as_str() {
            "" => format!("Delete {found}?"),
            with => format!("Replace {found} with “{with}”?"),
        };
        // The search stopped at the most it lists: the rest stays as it is.
        if self.summary.is_some_and(|s| s.capped) {
            what.push_str(" More matches were not listed, and stay.");
        }
        what
    }

    /// What the search found, in a line.
    fn status(&self) -> String {
        let found =
            || format!("{} in {}", count(self.hits, "match", "matches"), count(self.files.len(), "file", "files"));
        match (&self.running, &self.summary) {
            _ if self.query.text.is_empty() && self.ran.is_none() => String::new(),
            (Some(_), _) if self.hits == 0 => "Searching…".to_owned(),
            (Some(_), _) => format!("Searching… {}", found()),
            (None, Some(summary)) if summary.capped => format!("First {}", found()),
            (None, _) if self.hits == 0 && self.ran.is_some() => "No matches".to_owned(),
            (None, _) if self.hits == 0 => String::new(),
            (None, _) => found(),
        }
    }

    /// What a listed match becomes, to show in its place: nothing while
    /// nothing is typed to replace it with.
    fn shown_replacement(&self, hit: &Hit) -> Option<String> {
        let (_, matcher) = self.ran.as_ref().filter(|_| self.replacing && !self.with.text.is_empty())?;
        let new = matcher.shown_replacement(hit, &self.with);
        // On the match's line, whatever it holds.
        Some(new.chars().map(|c| if c.is_control() { ' ' } else { c }).collect())
    }

    /// The matches of a listed file can be replaced now.
    fn can_replace(&self, file: usize) -> bool {
        !self.writing && self.ran.is_some() && self.files.get(file).is_some_and(|f| f.exact)
    }

    /// Every match can be replaced now: the search is over, and what it
    /// lists is what is typed.
    fn can_replace_all(&self) -> bool {
        !self.writing && self.running.is_none() && self.hits > 0 && !self.stale()
    }

    /// The path of a file as the list names it: from the folder searched.
    fn name_of(&self, path: &Path) -> String {
        let rel = path.strip_prefix(&self.root).unwrap_or(path);
        rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
    }
}

/// The searches of a folder: its tabs.
struct Folder {
    tabs: Vec<Search>,
    shown: SearchId,
}

impl Folder {
    fn shown(&self) -> Option<&Search> {
        self.tabs.iter().find(|t| t.id == self.shown)
    }

    fn shown_mut(&mut self) -> Option<&mut Search> {
        self.tabs.iter_mut().find(|t| t.id == self.shown)
    }
}

/// Every search, and the folder the dialog is open on.
#[derive(Default)]
pub struct Searches {
    folders: HashMap<PathBuf, Folder>,
    /// The folder the dialog shows the searches of, while it is open.
    root: Option<PathBuf>,
    /// The last id given to a search.
    last: u64,
}

impl Searches {
    fn next_id(&mut self) -> SearchId {
        self.last += 1;
        SearchId(self.last)
    }

    fn folder(&self) -> Option<&Folder> {
        self.folders.get(self.root.as_ref()?)
    }

    fn folder_mut(&mut self) -> Option<&mut Folder> {
        self.folders.get_mut(self.root.as_ref()?)
    }

    /// The search the dialog shows.
    fn shown(&self) -> Option<&Search> {
        self.folder()?.shown()
    }

    fn shown_mut(&mut self) -> Option<&mut Search> {
        self.folder_mut()?.shown_mut()
    }

    fn is_shown(&self, id: SearchId) -> bool {
        self.shown().is_some_and(|s| s.id == id)
    }

    fn find_mut(&mut self, id: SearchId) -> Option<&mut Search> {
        self.folders.values_mut().flat_map(|f| &mut f.tabs).find(|s| s.id == id)
    }

    /// Lets go of the question before replacing everything, if it is asked.
    pub(crate) fn stop_asking(&mut self) -> bool {
        self.shown_mut().is_some_and(|s| std::mem::take(&mut s.asking))
    }

    /// The dialog closed.
    pub(crate) fn closed(&mut self) {
        self.stop_asking();
        self.root = None;
    }

    /// The folder the dialog is open on.
    pub(crate) fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }
}

/// Done after `delay`.
fn after(delay: Duration) -> Task<()> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        let _ = tx.send_blocking(());
    });
    Task::future(async move { rx.recv().await.unwrap_or_default() })
}

fn scroll_list(y: f32) -> Task<Message> {
    operation::scroll_to(RESULTS, AbsoluteOffset { x: None, y: Some(y) })
}

/// The field searched for takes the keyboard, its text selected: typing
/// replaces it.
fn focus_field() -> Task<Message> {
    Task::batch([operation::focus(SEARCH_INPUT), operation::select_all(SEARCH_INPUT)])
}

impl App {
    /// How tall the list of matches and the lines around one are, in the
    /// window as it is.
    fn search_heights(&self) -> (f32, f32) {
        let height = self.prefs.window.map_or(860.0, |w| w.height);
        // The card's title, the tabs, the fields, the line over the list and
        // the one under the lines, and the margins.
        let mut taken = 336.0;
        if let Some(search) = self.searches.shown() {
            if search.replacing {
                taken += 42.0;
            }
            // What is said under the fields: a line of text is 17 px tall,
            // in a box with 16 px around it and 10 px under it.
            let lines = |text: &str| 26.0 + 17.0 * text.lines().count().max(1) as f32;
            taken += match (search.why_not(), search.asking, &search.said) {
                (Some(why), ..) => lines(why),
                // With its buttons.
                (None, true, _) => 52.0,
                (None, false, Some(said)) => lines(&said.text),
                (None, false, None) => 0.0,
            };
        }
        let both = (height - taken).clamp(200.0, 760.0);
        let list = (both * 0.55 / ROW).round() * ROW;
        // Whole lines under the header, so none is cut in half.
        (list, ((both - list - AROUND_HEADER) / LINE).floor() * LINE + AROUND_HEADER)
    }

    /// Files with changes the disk doesn't have: what a search found in
    /// them is not what they show.
    fn unsaved_paths(&self) -> HashSet<PathBuf> {
        let open = self.editors.values().flat_map(|files| &files.open);
        let unsaved = open.filter(|d| matches!(&d.kind, DocKind::Text(t) if t.modified() || t.saving));
        unsaved.map(|d| d.path.clone()).collect()
    }

    pub(crate) fn update_search(&mut self, msg: SearchMsg) -> Task<Message> {
        match msg {
            SearchMsg::Open { replace } => {
                if !matches!(self.dialog, Some(Dialog::Search)) {
                    return self.open_search(replace, None);
                }
                // Asked for again: to replace, if it wasn't; else to close.
                match self.searches.shown_mut() {
                    Some(search) if replace && !search.replacing => {
                        search.replacing = true;
                        operation::focus(REPLACE_INPUT)
                    }
                    _ => self.update(Message::DialogCancel),
                }
            }
            SearchMsg::OpenIn(dir) => self.open_search(false, Some(dir)),
            SearchMsg::Typed(field, text) => {
                let Some(search) = self.searches.shown_mut() else { return Task::none() };
                search.asking = false;
                match field {
                    Field::Text => search.query.text = text,
                    Field::Include => search.query.include = text,
                    Field::Exclude => search.query.exclude = text,
                    // What is found stays as it is.
                    Field::Replace => {
                        search.with.text = text;
                        return Task::none();
                    }
                }
                search.typed += 1;
                let (id, typed) = (search.id, search.typed);
                after(TYPING_PAUSE).map(move |()| Message::Search(SearchMsg::Due(id, typed)))
            }
            SearchMsg::Toggle(flag) => {
                let Some(search) = self.searches.shown_mut() else { return Task::none() };
                search.asking = false;
                let query = &mut search.query;
                match flag {
                    Flag::MatchCase => query.match_case = !query.match_case,
                    Flag::WholeWord => query.whole_word = !query.whole_word,
                    Flag::Regex => query.regex = !query.regex,
                    Flag::IgnoredToo => query.ignored_too = !query.ignored_too,
                    Flag::PreserveCase => {
                        search.with.preserve_case = !search.with.preserve_case;
                        return Task::none();
                    }
                    Flag::Replacing => {
                        search.replacing = !search.replacing;
                        return operation::focus(if search.replacing { REPLACE_INPUT } else { SEARCH_INPUT });
                    }
                }
                search.typed += 1;
                let id = search.id;
                self.start_search(id)
            }
            SearchMsg::Due(id, typed) => match self.searches.find_mut(id) {
                Some(search) if search.typed == typed && search.stale() => self.start_search(id),
                _ => Task::none(),
            },
            SearchMsg::Again => match self.searches.shown() {
                Some(search) => self.start_search(search.id),
                None => Task::none(),
            },
            SearchMsg::News(id, started, event) => {
                let shown = self.searches.is_shown(id);
                let Some(search) = self.searches.find_mut(id).filter(|s| s.started == started) else {
                    return Task::none();
                };
                match event {
                    Event::Found(files) => {
                        let first = search.selected.is_none();
                        search.add(files);
                        // The first match is shown at once.
                        if first && shown {
                            return self.read_around(id);
                        }
                    }
                    Event::Done(summary) => {
                        search.running = None;
                        search.summary = Some(summary);
                    }
                }
                Task::none()
            }
            SearchMsg::Failed(id, started, why) => {
                if let Some(search) = self.searches.find_mut(id).filter(|s| s.started == started) {
                    search.running = None;
                    search.error = Some((search.query.clone(), why));
                }
                Task::none()
            }
            SearchMsg::Select(file, hit) => {
                let Some(search) = self.searches.shown_mut() else { return Task::none() };
                if search.files.get(file).is_none_or(|f| hit >= f.hits.len()) {
                    return Task::none();
                }
                search.selected = Some((file, hit));
                let id = search.id;
                self.read_around(id)
            }
            SearchMsg::OpenHit(file, hit) => self.open_hit(file, hit),
            SearchMsg::Enter => {
                let Some(search) = self.searches.shown() else { return Task::none() };
                // A yes is clicked, not typed.
                if search.asking || search.writing {
                    return Task::none();
                }
                // What is listed is not what is typed: found first.
                if search.stale() {
                    return self.start_search(search.id);
                }
                match search.selected {
                    Some((file, hit)) => self.open_hit(file, hit),
                    None => Task::none(),
                }
            }
            SearchMsg::Move(step) => {
                let page = (self.search_heights().0 / ROW) as usize;
                let moved = self.searches.shown_mut().is_some_and(|search| search.step(step, page.max(2) - 1));
                if moved { self.show_selected() } else { Task::none() }
            }
            SearchMsg::Fold(file) => {
                let Some(search) = self.searches.shown_mut() else { return Task::none() };
                let Some(path) = search.files.get(file).map(|f| f.path.clone()) else { return Task::none() };
                if !search.folded.remove(&path) {
                    search.folded.insert(path);
                }
                search.list();
                Task::none()
            }
            SearchMsg::FoldAll(fold) => {
                let Some(search) = self.searches.shown_mut() else { return Task::none() };
                search.folded = match fold {
                    true => search.files.iter().map(|f| f.path.clone()).collect(),
                    false => HashSet::new(),
                };
                search.list();
                if fold {
                    search.scroll = 0.0;
                    return scroll_list(0.0);
                }
                self.show_selected()
            }
            SearchMsg::Dismiss(file, hit) => {
                let height = self.search_heights().0;
                let Some(search) = self.searches.shown_mut() else { return Task::none() };
                search.asking = false;
                let seen = search.selected_in_view(height);
                search.dismiss(file, hit);
                self.follow_selected(seen)
            }
            SearchMsg::Scrolled(y) => {
                if let Some(search) = self.searches.shown_mut() {
                    search.scroll = y;
                }
                Task::none()
            }
            SearchMsg::Around(id, path, (line, column), lines) => {
                let shown = self.searches.is_shown(id);
                let Some(search) = self.searches.find_mut(id) else { return Task::none() };
                // Another match was selected meanwhile.
                let selected =
                    search.selected_hit().is_some_and(|(f, h)| f.path == path && (h.line, h.column) == (line, column));
                if !selected {
                    return Task::none();
                }
                search.around = Some(Around { path, line, lines });
                if shown { self.scroll_around() } else { Task::none() }
            }
            SearchMsg::NewTab => {
                self.searches.stop_asking();
                let id = self.searches.next_id();
                let Some(folder) = self.searches.folder_mut() else { return Task::none() };
                let Some(new) = folder.shown().map(|shown| shown.like(id)) else { return Task::none() };
                folder.tabs.push(new);
                folder.shown = id;
                Task::batch([focus_field(), scroll_list(0.0)])
            }
            SearchMsg::ShowTab(id) => {
                self.searches.stop_asking();
                match self.searches.folder_mut().filter(|f| f.tabs.iter().any(|t| t.id == id)) {
                    Some(folder) => folder.shown = id,
                    None => return Task::none(),
                }
                self.show_search()
            }
            SearchMsg::CloseTab(id) => {
                let fresh = self.searches.next_id();
                let Some(folder) = self.searches.folder_mut() else { return Task::none() };
                let Some(at) = folder.tabs.iter().position(|t| t.id == id) else { return Task::none() };
                let closed = folder.tabs.remove(at);
                // The dialog always has a search to type into.
                if folder.tabs.is_empty() {
                    folder.tabs.push(closed.like(fresh));
                }
                if folder.shown == id {
                    // The tab after it, else the one before.
                    folder.shown = folder.tabs[at.min(folder.tabs.len() - 1)].id;
                }
                self.show_search()
            }
            SearchMsg::CloseAll => {
                let fresh = self.searches.next_id();
                let Some(folder) = self.searches.folder_mut() else { return Task::none() };
                let Some(new) = folder.shown().map(|shown| shown.like(fresh)) else { return Task::none() };
                folder.tabs = vec![new];
                folder.shown = fresh;
                self.show_search()
            }
            SearchMsg::Replace(Target::All) => {
                if let Some(search) = self.searches.shown_mut().filter(|s| s.can_replace_all()) {
                    search.asking = true;
                    search.said = None;
                }
                Task::none()
            }
            SearchMsg::Replace(target) => self.replace_matches(target),
            SearchMsg::ReplaceAll => {
                if self.searches.stop_asking() {
                    return self.replace_matches(Target::All);
                }
                Task::none()
            }
            SearchMsg::KeepAll => {
                self.searches.stop_asking();
                Task::none()
            }
            SearchMsg::Replaced(id, started, written) => {
                let height = self.search_heights().0;
                let shown = self.searches.is_shown(id);
                let Some(search) = self.searches.find_mut(id) else { return Task::none() };
                search.writing = false;
                // A search started since lists the files as they are now.
                let listed = search.started == started;
                let (mut matches, mut files, mut failed) = (0, 0, Vec::new());
                for Written { path, asked, result } in written {
                    match result {
                        Ok(kept) => {
                            matches += asked;
                            files += 1;
                            if listed && let Some(file) = search.files.iter_mut().find(|f| f.path == path) {
                                file.hits = kept;
                            }
                        }
                        Err(why) => failed.push(format!("{}: {why}", search.name_of(&path))),
                    }
                }
                let seen = search.selected_in_view(height);
                if listed {
                    search.mend();
                }
                search.said = Some(said(matches, files, failed));
                // The files open here show what was written.
                let reread = self.update(Message::Editor(EditorMsg::DiskPoll));
                if shown && listed { Task::batch([reread, self.follow_selected(seen)]) } else { reread }
            }
        }
    }

    /// Opens the dialog on the session's folder. With `dir`, a folder in
    /// it, a search of only that folder is shown.
    fn open_search(&mut self, replace: bool, dir: Option<PathBuf>) -> Task<Message> {
        // Not over another dialog, or the settings.
        if self.dialog.is_some() || self.asks.open() || self.settings.is_some() {
            return Task::none();
        }
        let Some(root) = self.files_root() else { return Task::none() };
        // A name being typed elsewhere would keep the keyboard.
        self.rename = None;
        self.task_edit = None;
        self.cancel_naming();
        self.close_files_menu();
        self.list_menu = None;

        // Not kept: the searches of folders no session or project is in any
        // more, and of folders that were never searched.
        let s = self.core.state();
        let folders =
            s.tabs.iter().map(|t| s.tab_working_dir(t)).chain(s.projects.iter().map(|p| p.working_dir.clone()));
        let used: HashSet<PathBuf> = folders.collect();
        self.searches.folders.retain(|folder, searches| {
            *folder == root || (used.contains(folder) && searches.tabs.iter().any(|s| !s.is_empty()))
        });
        // What git ignores is searched only when asked for: asking for a
        // folder it ignores is asking.
        let ignored = dir.as_ref().is_some_and(|dir| self.files.is_ignored(dir));
        if !self.searches.folders.contains_key(&root) {
            let id = self.searches.next_id();
            let search = Search::new(id, root.clone(), self.files_machine());
            let folder = Folder { tabs: vec![search], shown: id };
            self.searches.folders.insert(root.clone(), folder);
        }
        self.searches.root = Some(root.clone());
        // `./src/app/`: that folder, from the top.
        let only = dir.and_then(|dir| Some(dir.strip_prefix(&root).ok()?.to_owned())).map(|rel| {
            let parts: Vec<_> = rel.components().map(|c| literal(&c.as_os_str().to_string_lossy())).collect();
            if parts.is_empty() { String::new() } else { format!("./{}/", parts.join("/")) }
        });
        if let Some(only) = only {
            // In a search of its own, unless the one shown has nothing in it.
            let id = self.searches.next_id();
            if let Some(folder) = self.searches.folder_mut()
                && let Some(new) = folder.shown().filter(|s| !s.is_empty()).map(|s| s.like(id))
            {
                folder.tabs.push(new);
                folder.shown = id;
            }
            if let Some(search) = self.searches.shown_mut() {
                search.query.include = only;
                search.query.ignored_too |= ignored;
                search.typed += 1;
            }
        }
        if replace && let Some(search) = self.searches.shown_mut() {
            search.replacing = true;
        }
        self.dialog = Some(Dialog::Search);
        self.show_search()
    }

    /// The search shown just came on screen: its list is where it was, and
    /// the lines around its selected match are read (they may have changed).
    fn show_search(&mut self) -> Task<Message> {
        let Some(search) = self.searches.shown() else { return Task::none() };
        let (id, scroll) = (search.id, search.scroll);
        Task::batch([focus_field(), scroll_list(scroll), self.read_around(id)])
    }

    /// Starts the search typed into `id`'s fields, in place of the one
    /// under way.
    fn start_search(&mut self, id: SearchId) -> Task<Message> {
        let shown = self.searches.is_shown(id);
        let Some(search) = self.searches.find_mut(id) else { return Task::none() };
        search.running = None;
        search.forget();
        search.started += 1;
        search.ran = None;
        search.error = None;
        search.said = None;
        search.asking = false;
        if search.query.text.is_empty() {
            return Task::none();
        }
        let matcher = match Matcher::new(&search.query) {
            Ok(matcher) => matcher,
            Err(why) => {
                search.error = Some((search.query.clone(), format!("Not a pattern: {why}")));
                return Task::none();
            }
        };
        let filters = match Filters::new(&search.root, &search.query.include, &search.query.exclude) {
            Ok(filters) => filters,
            Err(why) => {
                search.error = Some((search.query.clone(), format!("Not a file pattern: {why}")));
                return Task::none();
            }
        };
        search.ran = Some((search.query.clone(), matcher.clone()));
        let cancel = Arc::new(AtomicBool::new(false));
        search.running = Some(Running(cancel.clone()));
        let (root, query, started) = (search.root.clone(), search.query.clone(), search.started);
        let machine = search.machine.clone();
        // A few at a time: the thread waits when the window is behind.
        let (tx, rx) = async_channel::bounded(8);
        std::thread::spawn(move || {
            // On this computer, with what was just made of the query.
            if !machine.is_remote() {
                engine::run(&root, &query, &matcher, filters, &cancel, |event| tx.send_blocking(Ok(event)).is_ok());
                return;
            }
            let found = machine.search(&root, &query, &cancel, |event| tx.send_blocking(Ok(event)).is_ok());
            if let Err(why) = found {
                let _ = tx.send_blocking(Err(why));
            }
        });
        let news = Task::run(rx, move |event| {
            Message::Search(match event {
                Ok(event) => SearchMsg::News(id, started, event),
                Err(why) => SearchMsg::Failed(id, started, why),
            })
        });
        if shown { Task::batch([news, scroll_list(0.0)]) } else { news }
    }

    /// Reads the lines around `id`'s selected match, on a thread.
    fn read_around(&mut self, id: SearchId) -> Task<Message> {
        let Some(search) = self.searches.find_mut(id) else { return Task::none() };
        let (Some((file, hit)), Some((query, _))) = (search.selected_hit(), &search.ran) else {
            search.around = None;
            return Task::none();
        };
        let (path, at, query) = (file.path.clone(), (hit.line, hit.column), query.clone());
        let (read, machine) = (path.clone(), search.machine.clone());
        try_on_thread(move || machine.search_context(&read, &query, at.0 as usize, at.1 as usize, AROUND))
            .map(move |lines| Message::Search(SearchMsg::Around(id, path.clone(), at, lines)))
    }

    /// Scrolls the lines around the selected match so that its own is in
    /// the middle.
    fn scroll_around(&self) -> Task<Message> {
        let Some(around) = self.searches.shown().and_then(|s| s.around.as_ref()) else { return Task::none() };
        let Ok(lines) = &around.lines else { return Task::none() };
        let above = ((self.search_heights().1 - AROUND_HEADER) / LINE / 2.0).floor();
        let y = ((around.line as usize).saturating_sub(lines.first) as f32 - above).max(0.0) * LINE;
        operation::scroll_to(AROUND_MATCH, AbsoluteOffset { x: None, y: Some(y) })
    }

    /// Brings the selected match into view in the list, and reads the
    /// lines around it.
    fn show_selected(&mut self) -> Task<Message> {
        let height = self.search_heights().0;
        let Some(search) = self.searches.shown_mut() else { return Task::none() };
        let id = search.id;
        let mut scrolled = Task::none();
        if let Some(row) = search.selected.and_then(|at| search.row_of(at)) {
            let (top, bottom) = (row as f32 * ROW, (row + 1) as f32 * ROW);
            // With the line above it, which may be its file's.
            let to = if top - ROW < search.scroll {
                Some((top - ROW).max(0.0))
            } else if bottom > search.scroll + height {
                Some(bottom - height)
            } else {
                None
            };
            if let Some(y) = to {
                search.scroll = y;
                scrolled = scroll_list(y);
            }
        }
        Task::batch([scrolled, self.read_around(id)])
    }

    /// After the list changed under the selection: the list goes with the
    /// selected match if it was `seen` before. Scrolled away from it, the
    /// list stays where it was.
    fn follow_selected(&mut self, seen: bool) -> Task<Message> {
        if seen {
            return self.show_selected();
        }
        match self.searches.shown() {
            Some(search) => self.read_around(search.id),
            None => Task::none(),
        }
    }

    /// Closes the dialog and opens the file of a match at its line.
    fn open_hit(&mut self, file: usize, hit: usize) -> Task<Message> {
        let Some(search) = self.searches.shown_mut() else { return Task::none() };
        let Some(found) = search.files.get(file) else { return Task::none() };
        let Some(line) = found.hits.get(hit).map(|h| h.line) else { return Task::none() };
        let path = found.path.clone();
        // It is the one selected when the dialog comes back.
        search.selected = Some((file, hit));
        self.searches.closed();
        self.dialog = None;
        self.open_file_at(path, Some(line + 1))
    }

    /// Replaces listed matches of the search shown with what is typed for
    /// them, on a thread.
    fn replace_matches(&mut self, target: Target) -> Task<Message> {
        let Some(plan) = self.plan_replacing(target) else { return Task::none() };
        let (id, started) = (plan.id, plan.started);
        try_on_thread(move || Ok(plan.run()))
            .map(move |written| Message::Search(SearchMsg::Replaced(id, started, written.unwrap_or_default())))
    }

    /// What replacing listed matches of the search shown takes: the files
    /// to rewrite, and those left alone already. From here on the search
    /// replaces nothing else until that is done.
    fn plan_replacing(&mut self, target: Target) -> Option<Plan> {
        let unsaved = self.unsaved_paths();
        let search = self.searches.shown_mut().filter(|s| !s.writing)?;
        let (query, _) = search.ran.as_ref()?;
        search.asking = false;
        search.said = None;
        let (mut jobs, mut left) = (Vec::new(), Vec::new());
        for (at, file) in search.files.iter().enumerate() {
            let all = || file.hits.iter().map(|hit| hit.range.clone()).collect::<Vec<_>>();
            let (replace, keep) = match target {
                Target::All => (all(), Vec::new()),
                Target::File(of) if of == at => (all(), Vec::new()),
                Target::Hit(of, hit) if of == at && hit < file.hits.len() => {
                    let mut keep = all();
                    (vec![keep.remove(hit)], keep)
                }
                _ => continue,
            };
            let alone = |why: &str| Written { path: file.path.clone(), asked: replace.len(), result: Err(why.into()) };
            if !file.exact {
                left.push(alone("it is not UTF-8 text"));
            } else if unsaved.contains(&file.path) {
                left.push(alone("it has unsaved changes here"));
            } else {
                jobs.push(Job { path: file.path.clone(), replace, keep });
            }
        }
        if jobs.is_empty() && left.is_empty() {
            return None;
        }
        search.writing = true;
        let (machine, query, with) = (search.machine.clone(), query.clone(), search.with.clone());
        let (id, started) = (search.id, search.started);
        Some(Plan { id, started, machine, query, with, jobs, left, writing: Writing::begin() })
    }
}

/// A name as a file pattern that names only it: a `*`, `?`, `[` or brace
/// in it is no wildcard, and a comma doesn't end the pattern.
fn literal(name: &str) -> String {
    let mut pattern = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '*' | '?' | '[' | '{' | '}' | ',' => pattern.extend(['[', c, ']']),
            c => pattern.push(c),
        }
    }
    pattern
}

/// What replacing did, in a few lines: how much was replaced, and the
/// first files that were left alone, with why.
fn said(matches: usize, files: usize, mut failed: Vec<String>) -> Said {
    const SHOWN: usize = 3;
    let mut lines = Vec::new();
    if matches > 0 || failed.is_empty() {
        let (matches, files) = (count(matches, "match", "matches"), count(files, "file", "files"));
        lines.push(format!("Replaced {matches} in {files}."));
    }
    let more = failed.len().saturating_sub(SHOWN);
    failed.truncate(SHOWN);
    let any = !failed.is_empty();
    lines.extend(failed.into_iter().map(|f| format!("Left alone: {f}.")));
    if more > 0 {
        lines.push(format!("And {more} more left alone."));
    }
    Said { text: lines.join("\n"), failed: any }
}

#[cfg(test)]
mod tests {
    use iced::widget::text_editor::{Action, Edit};
    use termroost_core::{Command, Config, Core, Outcome, ProjectId};

    use super::*;
    use crate::keymap;

    /// A folder with these files in it.
    fn tree(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        for (name, text) in files {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        (dir, root)
    }

    /// An app with a project in each of `roots`, whose shells wait at their
    /// prompt. The first is selected.
    fn app_with(dir: &Path, roots: &[&Path]) -> (App, Vec<ProjectId>) {
        let agents = dir.join("agent-homes");
        let config = Config {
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
        let mut core = Core::open(config).unwrap();
        let shell = if cfg!(windows) { "cmd /k" } else { "sh" };
        core.dispatch(Command::SetDefaultShell(Some(shell.into()))).unwrap();
        let projects: Vec<ProjectId> = roots
            .iter()
            .enumerate()
            .map(|(i, root)| {
                let created =
                    Command::CreateProject { name: format!("p{i}"), working_dir: root.into(), shell: None, host: None };
                let Ok(Outcome::Project(p)) = core.dispatch(created) else { panic!("no project") };
                p
            })
            .collect();
        let mut app = App::new(core, None).0;
        let _ = app.update(Message::SelectProject(projects[0]));
        (app, projects)
    }

    fn send(app: &mut App, msg: SearchMsg) {
        let _ = app.update(Message::Search(msg));
    }

    fn shown(app: &App) -> &Search {
        app.searches.shown().expect("a search is shown")
    }

    fn open(app: &App) -> bool {
        matches!(app.dialog, Some(Dialog::Search))
    }

    /// Runs the search the shown tab started to its end, as its thread
    /// would, and hands the app its news.
    fn finish(app: &mut App) {
        let search = shown(app);
        let Some((query, matcher)) = search.ran.clone() else { return };
        let (id, started, root) = (search.id, search.started, search.root.clone());
        let filters = Filters::new(&root, &query.include, &query.exclude).unwrap();
        let mut events = Vec::new();
        engine::run(&root, &query, &matcher, filters, &AtomicBool::new(false), |event| {
            events.push(event);
            true
        });
        for event in events {
            send(app, SearchMsg::News(id, started, event));
        }
    }

    /// Types into a field, waits out the pause, and lets the search end.
    fn type_in(app: &mut App, field: Field, text: &str) {
        send(app, SearchMsg::Typed(field, text.into()));
        let (id, typed) = (shown(app).id, shown(app).typed);
        send(app, SearchMsg::Due(id, typed));
        finish(app);
    }

    fn toggle(app: &mut App, flag: Flag) {
        send(app, SearchMsg::Toggle(flag));
        finish(app);
    }

    /// Replaces as the thread would, and tells the app how it went.
    fn replace(app: &mut App, target: Target) {
        let plan = app.plan_replacing(target).expect("something to replace");
        let (id, started) = (plan.id, plan.started);
        let written = plan.run();
        send(app, SearchMsg::Replaced(id, started, written));
    }

    /// What the list shows: a file by its path, a match by its line number
    /// and text, with `>` before the selected one.
    fn listed(app: &App) -> Vec<String> {
        let search = shown(app);
        let line = |row: &RowRef| {
            let file = &search.files[row.file];
            match row.hit {
                None if search.is_folded(row.file) => format!("{} (folded)", search.name_of(&file.path)),
                None => search.name_of(&file.path),
                Some(hit) => {
                    let mark = if search.selected == Some((row.file, hit)) { '>' } else { ' ' };
                    format!("{mark}{}: {}", file.hits[hit].line + 1, file.hits[hit].preview)
                }
            }
        };
        search.rows.iter().map(line).collect()
    }

    /// The files the list shows.
    fn listed_names(app: &App) -> Vec<String> {
        let search = shown(app);
        search.files.iter().map(|f| search.name_of(&f.path)).collect()
    }

    #[test]
    fn a_search_starts_after_a_pause_in_typing() {
        let (dir, root) = tree(&[("a.txt", "one\ntwo one\n"), ("src/b.rs", "One\n"), ("c.txt", "three\n")]);
        let (mut app, _) = app_with(dir.path(), &[&root]);
        send(&mut app, SearchMsg::Open { replace: false });
        assert!(open(&app));
        assert_eq!(app.searches.root(), Some(root.as_path()));
        assert_eq!(shown(&app).status(), "");

        send(&mut app, SearchMsg::Typed(Field::Text, "o".into()));
        send(&mut app, SearchMsg::Typed(Field::Text, "one".into()));
        let (id, typed) = (shown(&app).id, shown(&app).typed);
        send(&mut app, SearchMsg::Due(id, typed - 1));
        assert!(shown(&app).ran.is_none(), "a key came after that pause began");
        send(&mut app, SearchMsg::Due(id, typed));
        assert!(shown(&app).running.is_some());
        assert_eq!(shown(&app).status(), "Searching…");
        finish(&mut app);
        assert_eq!(listed(&app), ["a.txt", ">1: one", " 2: two one", "src/b.rs", " 1: One"]);
        assert_eq!(shown(&app).status(), "3 matches in 2 files");
        assert!(shown(&app).running.is_none());

        // Nothing typed since: a pause starts nothing.
        let started = shown(&app).started;
        send(&mut app, SearchMsg::Due(id, typed));
        assert_eq!(shown(&app).started, started);
        // News of an earlier search is not listed.
        let old = FileHits { path: root.join("c.txt"), hits: shown(&app).files[0].hits.clone(), exact: true };
        send(&mut app, SearchMsg::News(id, started - 1, Event::Found(vec![old])));
        assert_eq!(shown(&app).files.len(), 2);

        // A switch searches at once.
        toggle(&mut app, Flag::MatchCase);
        assert_eq!(listed(&app), ["a.txt", ">1: one", " 2: two one"]);
        type_in(&mut app, Field::Exclude, "a.txt");
        assert_eq!(shown(&app).status(), "No matches");
        // What is typed to replace matches is not searched for.
        send(&mut app, SearchMsg::Typed(Field::Replace, "1".into()));
        assert_eq!(shown(&app).started, started + 2);
        // Nothing to search for: nothing found, and nothing said of it.
        type_in(&mut app, Field::Text, "");
        assert_eq!((shown(&app).status(), shown(&app).ran.is_some()), (String::new(), false));
    }

    #[test]
    fn what_cannot_be_searched_for_says_why() {
        let (dir, root) = tree(&[("a.txt", "f(x)\n")]);
        let (mut app, _) = app_with(dir.path(), &[&root]);
        send(&mut app, SearchMsg::Open { replace: false });
        type_in(&mut app, Field::Text, "f(");
        assert_eq!(listed(&app), ["a.txt", ">1: f(x)"]);
        toggle(&mut app, Flag::Regex);
        assert_eq!(shown(&app).why_not(), Some("Not a pattern: unclosed group"));
        assert!(listed(&app).is_empty() && shown(&app).ran.is_none());
        // Enter has nothing to search again, nor to open.
        let started = shown(&app).started;
        send(&mut app, SearchMsg::Enter);
        assert_eq!(shown(&app).started, started);
        assert!(open(&app));

        type_in(&mut app, Field::Text, r"f\(");
        assert_eq!((shown(&app).why_not(), listed(&app).len()), (None, 2));
        type_in(&mut app, Field::Include, "{a");
        assert!(shown(&app).why_not().is_some_and(|why| why.starts_with("Not a file pattern: ")));
    }

    #[test]
    fn the_keys_select_a_match_and_enter_opens_it() {
        let text = "x\n".repeat(9);
        let (dir, root) = tree(&[("a.txt", "x\nx\n"), ("b.txt", text.as_str()), ("c.txt", "x\n")]);
        let (mut app, _) = app_with(dir.path(), &[&root]);
        send(&mut app, SearchMsg::Open { replace: false });
        type_in(&mut app, Field::Text, "x");
        let selected = |app: &App| shown(app).selected;
        assert_eq!(selected(&app), Some((0, 0)));

        send(&mut app, SearchMsg::Move(Step::Up));
        assert_eq!(selected(&app), Some((0, 0)), "already the first");
        send(&mut app, SearchMsg::Move(Step::Down));
        send(&mut app, SearchMsg::Move(Step::Down));
        assert_eq!(selected(&app), Some((1, 0)), "past the file's own line");
        send(&mut app, SearchMsg::Move(Step::PageDown));
        send(&mut app, SearchMsg::Move(Step::PageDown));
        assert_eq!(selected(&app), Some((2, 0)), "a page stops at the last");
        send(&mut app, SearchMsg::Move(Step::Down));
        assert_eq!(selected(&app), Some((2, 0)));
        send(&mut app, SearchMsg::Move(Step::Up));
        assert_eq!(selected(&app), Some((1, 8)));
        // The list follows the selection down.
        assert!(shown(&app).scroll > 0.0);
        send(&mut app, SearchMsg::Move(Step::PageUp));
        send(&mut app, SearchMsg::Move(Step::PageUp));
        assert_eq!((selected(&app), shown(&app).scroll), (Some((0, 0)), 0.0));

        // A file's matches are folded away and skipped.
        send(&mut app, SearchMsg::Fold(1));
        assert_eq!(listed(&app), ["a.txt", ">1: x", " 2: x", "b.txt (folded)", "c.txt", " 1: x"]);
        send(&mut app, SearchMsg::Move(Step::Down));
        send(&mut app, SearchMsg::Move(Step::Down));
        assert_eq!(selected(&app), Some((2, 0)));
        send(&mut app, SearchMsg::FoldAll(true));
        assert_eq!(listed(&app), ["a.txt (folded)", "b.txt (folded)", "c.txt (folded)"]);
        send(&mut app, SearchMsg::FoldAll(false));
        send(&mut app, SearchMsg::Select(1, 4));
        assert_eq!(selected(&app), Some((1, 4)));
        send(&mut app, SearchMsg::Select(1, 99));
        assert_eq!(selected(&app), Some((1, 4)), "no such match");

        // Enter opens the selected match's file at its line, and the
        // dialog makes way for it.
        send(&mut app, SearchMsg::Enter);
        assert!(!open(&app));
        let files = app.session_files().unwrap();
        let doc = files.open.iter().find(|d| Some(d.id) == files.shown).unwrap();
        assert_eq!(doc.path, root.join("b.txt"));
        assert_eq!(app.go_to.get(&doc.id), Some(&5));

        // It comes back as it was.
        send(&mut app, SearchMsg::Open { replace: false });
        assert_eq!((selected(&app), shown(&app).hits), (Some((1, 4)), 12));
        assert_eq!(shown(&app).query.text, "x");
        // Typed since the search: Enter searches first.
        send(&mut app, SearchMsg::Typed(Field::Text, "xx".into()));
        let started = shown(&app).started;
        send(&mut app, SearchMsg::Enter);
        assert!(open(&app));
        assert_eq!(shown(&app).started, started + 1);
    }

    #[test]
    fn the_lines_around_the_selected_match_are_shown() {
        let (dir, root) = tree(&[("a.txt", "one\ntwo\nthree two\n")]);
        let (mut app, _) = app_with(dir.path(), &[&root]);
        send(&mut app, SearchMsg::Open { replace: false });
        type_in(&mut app, Field::Text, "two");
        let read = |app: &mut App, line: u32| {
            let search = shown(app);
            let (id, path, matcher) = (search.id, root.join("a.txt"), search.ran.clone().unwrap().1);
            let column = if line == 2 { 6 } else { 0 };
            let lines = engine::read_context(&path, &matcher, line as usize, column as usize, AROUND);
            send(app, SearchMsg::Around(id, path, (line, column), lines));
        };
        read(&mut app, 1);
        let around = shown(&app).around.clone().unwrap();
        assert_eq!(around.line, 1);
        assert_eq!(around.lines.unwrap().lines.len(), 4, "the whole file, with its last line");
        // Read for a match that is no longer the selected one: not shown.
        send(&mut app, SearchMsg::Move(Step::Down));
        read(&mut app, 1);
        assert_eq!(shown(&app).around.as_ref().unwrap().line, 1, "still the one before");
        read(&mut app, 2);
        assert_eq!(shown(&app).around.as_ref().unwrap().line, 2);
        // A new search has nothing selected until it finds something.
        send(&mut app, SearchMsg::Toggle(Flag::WholeWord));
        assert!(shown(&app).around.is_none());
    }

    #[test]
    fn searches_are_kept_on_tabs_for_each_folder() {
        let (dir, root) = tree(&[("a.txt", "one two\n")]);
        let (other_dir, other) = tree(&[("b.txt", "one\n")]);
        let (mut app, projects) = app_with(dir.path(), &[&root, &other, &root]);
        let labels = |app: &App| -> Vec<String> {
            let folder = app.searches.folder().unwrap();
            let label = |s: &Search| if s.id == folder.shown { format!("[{}]", s.label()) } else { s.label() };
            folder.tabs.iter().map(label).collect()
        };
        send(&mut app, SearchMsg::Open { replace: false });
        assert_eq!(labels(&app), ["[New search]"]);
        toggle(&mut app, Flag::MatchCase);
        type_in(&mut app, Field::Exclude, "*.md");
        type_in(&mut app, Field::Text, "one");

        // A new search has the switches and files of the one it was made from.
        send(&mut app, SearchMsg::NewTab);
        assert_eq!(labels(&app), ["one", "[New search]"]);
        let query = &shown(&app).query;
        assert_eq!((query.match_case, query.exclude.as_str(), query.text.as_str()), (true, "*.md", ""));
        assert!(listed(&app).is_empty());
        type_in(&mut app, Field::Text, "two");
        let first = app.searches.folder().unwrap().tabs[0].id;
        send(&mut app, SearchMsg::ShowTab(first));
        assert_eq!(labels(&app), ["[one]", "two"]);
        assert_eq!(listed(&app), ["a.txt", ">1: one two"], "as it was found");

        // Another folder has searches of its own; the same folder shares them.
        send(&mut app, SearchMsg::Open { replace: false });
        assert!(!open(&app), "asked for again, it closes");
        let _ = app.update(Message::SelectProject(projects[1]));
        send(&mut app, SearchMsg::Open { replace: false });
        assert_eq!(labels(&app), ["[New search]"]);
        type_in(&mut app, Field::Text, "one");
        assert_eq!(listed(&app), ["b.txt", ">1: one"]);
        let _ = app.update(Message::Escape);
        assert!(!open(&app));
        let _ = app.update(Message::SelectProject(projects[2]));
        send(&mut app, SearchMsg::Open { replace: false });
        assert_eq!(labels(&app), ["[one]", "two"]);

        // Closing the shown tab shows the one after it, else the one before.
        send(&mut app, SearchMsg::NewTab);
        type_in(&mut app, Field::Text, "three");
        send(&mut app, SearchMsg::ShowTab(first));
        send(&mut app, SearchMsg::CloseTab(first));
        assert_eq!(labels(&app), ["[two]", "three"]);
        let last = app.searches.folder().unwrap().tabs[1].id;
        send(&mut app, SearchMsg::ShowTab(last));
        send(&mut app, SearchMsg::CloseTab(last));
        assert_eq!(labels(&app), ["[two]"]);
        // The last one closed leaves one to type into.
        let two = shown(&app).id;
        send(&mut app, SearchMsg::CloseTab(two));
        assert_eq!(labels(&app), ["[New search]"]);
        assert!(shown(&app).query.match_case, "with the same switches");

        send(&mut app, SearchMsg::NewTab);
        type_in(&mut app, Field::Text, "four");
        send(&mut app, SearchMsg::CloseAll);
        assert_eq!(labels(&app), ["[New search]"]);
        assert!(open(&app));
        drop(other_dir);
    }

    #[test]
    fn a_long_search_has_a_short_name() {
        let mut search = Search::new(SearchId(1), PathBuf::from("/r"), Machine::Local);
        assert_eq!(search.label(), "New search");
        search.query.text = "  spaced  ".into();
        assert_eq!(search.label(), "spaced");
        search.query.text = "é".repeat(30);
        assert_eq!(search.label(), format!("{}…", "é".repeat(23)));
    }

    #[test]
    fn matches_are_taken_off_the_list() {
        let (dir, root) = tree(&[("a.txt", "x\nx\nx\n"), ("b.txt", "x\n"), ("c.txt", "x\nx\n")]);
        let (mut app, _) = app_with(dir.path(), &[&root]);
        send(&mut app, SearchMsg::Open { replace: false });
        type_in(&mut app, Field::Text, "x");
        send(&mut app, SearchMsg::Select(0, 2));

        send(&mut app, SearchMsg::Dismiss(0, Some(0)));
        assert_eq!(listed(&app)[..3], ["a.txt", " 2: x", ">3: x"], "the selected one stays so");
        send(&mut app, SearchMsg::Dismiss(0, Some(1)));
        assert_eq!(listed(&app)[..2], ["a.txt", ">2: x"], "the last of its file: the one before");
        send(&mut app, SearchMsg::Dismiss(0, Some(0)));
        assert_eq!(listed(&app), ["b.txt", ">1: x", "c.txt", " 1: x", " 2: x"], "its file went with it");
        send(&mut app, SearchMsg::Select(1, 1));
        send(&mut app, SearchMsg::Dismiss(0, None));
        assert_eq!(listed(&app), ["c.txt", " 1: x", ">2: x"], "a file before the selected one");
        assert_eq!(shown(&app).status(), "2 matches in 1 file");
        send(&mut app, SearchMsg::Dismiss(5, None));
        send(&mut app, SearchMsg::Dismiss(0, Some(5)));
        assert_eq!(shown(&app).hits, 2, "no such file or match");
        send(&mut app, SearchMsg::Dismiss(0, None));
        assert!(listed(&app).is_empty() && shown(&app).selected.is_none());
        // Searching again lists them again.
        send(&mut app, SearchMsg::Again);
        finish(&mut app);
        assert_eq!(shown(&app).hits, 6);
    }

    #[test]
    fn matches_are_replaced_where_they_are_listed() {
        let (dir, root) = tree(&[("a.txt", "one two\r\ntwo\r\n"), ("src/b.rs", "Two\n"), ("c.txt", "two\n")]);
        let (mut app, _) = app_with(dir.path(), &[&root]);
        let read = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
        send(&mut app, SearchMsg::Open { replace: true });
        assert!(shown(&app).replacing);
        type_in(&mut app, Field::Text, "two");
        send(&mut app, SearchMsg::Typed(Field::Replace, "2".into()));
        assert_eq!(listed(&app).len(), 7);

        // One match: the rest of its file stays listed, where it is now.
        replace(&mut app, Target::Hit(0, 0));
        assert_eq!(read("a.txt"), "one 2\r\ntwo\r\n");
        assert_eq!(listed(&app)[..2], ["a.txt", ">2: two"]);
        assert_eq!(shown(&app).said.as_ref().unwrap().text, "Replaced 1 match in 1 file.");
        assert!(!shown(&app).writing);

        // A file's: it leaves the list.
        send(&mut app, SearchMsg::Toggle(Flag::PreserveCase));
        replace(&mut app, Target::File(2));
        assert_eq!(read("src/b.rs"), "2\n");
        assert_eq!(listed(&app), ["a.txt", ">2: two", "c.txt", " 1: two"]);

        // All of them, after a question that Escape takes back.
        send(&mut app, SearchMsg::Replace(Target::All));
        assert!(shown(&app).asking && shown(&app).said.is_none());
        send(&mut app, SearchMsg::Enter);
        assert!(open(&app) && shown(&app).asking, "a yes is clicked, not typed");
        let _ = app.update(Message::Escape);
        assert!(open(&app) && !shown(&app).asking);
        assert_eq!(read("c.txt"), "two\n");
        send(&mut app, SearchMsg::Replace(Target::All));
        assert!(app.searches.stop_asking());
        replace(&mut app, Target::All);
        assert_eq!((read("a.txt"), read("c.txt")), ("one 2\r\n2\r\n".into(), "2\n".into()));
        assert!(listed(&app).is_empty());
        assert_eq!(shown(&app).said.as_ref().unwrap().text, "Replaced 2 matches in 2 files.");
        assert!(app.plan_replacing(Target::All).is_none(), "nothing left to replace");
    }

    #[test]
    fn files_that_changed_or_have_unsaved_changes_are_left_alone() {
        let (dir, root) = tree(&[("a.txt", "two\n"), ("b.txt", "two\n"), ("c.txt", "two\n")]);
        std::fs::write(root.join("d.txt"), b"\xe9 two\n").unwrap();
        let (mut app, _) = app_with(dir.path(), &[&root]);
        // Open in the editor, with a change that isn't saved.
        let path = root.join("b.txt");
        let _ = app.open_file(path.clone());
        let doc = app.session_files().unwrap().shown.unwrap();
        let _ = app.update(Message::Editor(EditorMsg::Loaded(
            doc,
            crate::editor::disk::read(&termroost_core::Machine::Local, &path),
        )));
        let _ = app.update(Message::Editor(EditorMsg::Action(doc, Action::Edit(Edit::Insert('!')))));

        send(&mut app, SearchMsg::Open { replace: true });
        type_in(&mut app, Field::Text, "two");
        send(&mut app, SearchMsg::Typed(Field::Replace, "2".into()));
        assert_eq!(shown(&app).files.iter().map(|f| f.exact).collect::<Vec<_>>(), [true, true, true, false]);
        assert!(shown(&app).can_replace(0) && !shown(&app).can_replace(3));
        // Changed since it was searched.
        std::fs::write(root.join("c.txt"), "a two\n").unwrap();

        replace(&mut app, Target::All);
        let read = |file: &str| std::fs::read(root.join(file)).unwrap();
        assert_eq!(read("a.txt"), b"2\n");
        assert_eq!(
            (read("b.txt"), read("c.txt"), read("d.txt")),
            (b"two\n".into(), b"a two\n".into(), b"\xe9 two\n".into())
        );
        let said = shown(&app).said.clone().unwrap();
        assert!(said.failed);
        assert_eq!(
            said.text.lines().collect::<Vec<_>>(),
            [
                "Replaced 1 match in 1 file.",
                "Left alone: b.txt: it has unsaved changes here.",
                "Left alone: d.txt: it is not UTF-8 text.",
                "Left alone: c.txt: it changed since it was searched.",
            ]
        );
        // What was left alone is still listed.
        assert_eq!(listed(&app), ["b.txt", ">1: two", "c.txt", " 1: two", "d.txt", " 1: \u{fffd} two"]);
    }

    #[test]
    fn the_list_stays_where_it_was_scrolled_to() {
        let files: Vec<(String, &str)> = (0..40).map(|i| (format!("f{i:02}.txt"), "x\n")).collect();
        let files: Vec<(&str, &str)> = files.iter().map(|(name, text)| (name.as_str(), *text)).collect();
        let (dir, root) = tree(&files);
        let (mut app, _) = app_with(dir.path(), &[&root]);
        send(&mut app, SearchMsg::Open { replace: true });
        type_in(&mut app, Field::Text, "x");
        assert_eq!((shown(&app).selected, shown(&app).rows.len()), (Some((0, 0)), 80));

        // Scrolled away from the selected match, which stays the first.
        let away = 50.0 * ROW;
        send(&mut app, SearchMsg::Scrolled(away));
        send(&mut app, SearchMsg::Dismiss(30, None));
        assert_eq!((shown(&app).scroll, shown(&app).selected, shown(&app).files.len()), (away, Some((0, 0)), 39));
        send(&mut app, SearchMsg::Typed(Field::Replace, "y".into()));
        replace(&mut app, Target::File(30));
        assert_eq!((shown(&app).scroll, shown(&app).files.len()), (away, 38));
        assert_eq!(std::fs::read_to_string(root.join("f31.txt")).unwrap(), "y\n");

        // With the selected match in view, the list goes where it goes.
        send(&mut app, SearchMsg::Select(35, 0));
        // Its line is the second in view; the file dismissed is just above.
        send(&mut app, SearchMsg::Scrolled(70.0 * ROW));
        assert!(shown(&app).selected_in_view(app.search_heights().0));
        send(&mut app, SearchMsg::Dismiss(34, None));
        assert_eq!(shown(&app).selected, Some((34, 0)), "one place up, with its file");
        assert!(shown(&app).selected_in_view(app.search_heights().0));
        assert!(shown(&app).scroll < 70.0 * ROW);
        // Its own file dismissed from the top of the list: the next one's is shown.
        send(&mut app, SearchMsg::Select(0, 0));
        send(&mut app, SearchMsg::Scrolled(0.0));
        send(&mut app, SearchMsg::Dismiss(0, None));
        assert_eq!((shown(&app).selected, shown(&app).scroll), (Some((0, 0)), 0.0));
    }

    #[test]
    fn a_folder_git_ignores_is_searched_when_asked_for() {
        let (dir, root) = tree(&[
            (".git/HEAD", "ref: refs/heads/main"),
            (".gitignore", "target/\n"),
            ("src/main.rs", "x\n"),
            ("target/debug/out.rs", "x\n"),
        ]);
        let (mut app, _) = app_with(dir.path(), &[&root]);
        // As the Files tab read it.
        let listed = vec![crate::files::FolderRead::of(root.clone())];
        let _ = app.update(Message::Files(crate::files::FilesMsg::Listed { host: None, listed }));

        send(&mut app, SearchMsg::OpenIn(root.join("src")));
        assert!(!shown(&app).query.ignored_too);
        type_in(&mut app, Field::Text, "x");
        assert_eq!(listed_names(&app), ["src/main.rs"]);
        let _ = app.update(Message::Escape);

        send(&mut app, SearchMsg::OpenIn(root.join("target").join("debug")));
        let query = &shown(&app).query;
        assert_eq!((query.include.as_str(), query.ignored_too), ("./target/debug/", true), "in an ignored folder");
        type_in(&mut app, Field::Text, "x");
        assert_eq!(listed_names(&app), ["target/debug/out.rs"]);
    }

    #[test]
    fn a_question_does_not_outlast_the_dialog() {
        let (dir, root) = tree(&[("a.txt", "x\n")]);
        let (mut app, _) = app_with(dir.path(), &[&root]);
        send(&mut app, SearchMsg::Open { replace: true });
        type_in(&mut app, Field::Text, "x");
        send(&mut app, SearchMsg::Replace(Target::All));
        assert!(shown(&app).asking);
        assert_eq!(shown(&app).question(), "Delete 1 match in 1 file?");
        send(&mut app, SearchMsg::Typed(Field::Replace, "y".into()));
        assert!(!shown(&app).asking, "what it asked about changed");
        send(&mut app, SearchMsg::Replace(Target::All));
        assert_eq!(shown(&app).question(), "Replace 1 match in 1 file with “y”?");

        // Another dialog takes its place, as the question before quitting does.
        app.dialog = Some(Dialog::AllTasks);
        let _ = app.update(Message::Tick);
        assert_eq!(app.searches.root(), None);
        let _ = app.update(Message::Escape);
        send(&mut app, SearchMsg::Open { replace: false });
        assert!(open(&app) && !shown(&app).asking);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "x\n");
    }

    #[test]
    fn a_search_that_stopped_short_says_so_before_replacing() {
        let mut search = Search::new(SearchId(1), PathBuf::from("/r"), Machine::Local);
        search.with.text = "y".into();
        search.hits = engine::MAX_HITS;
        search.summary = Some(Summary { files: 3, capped: true });
        assert_eq!(
            search.question(),
            "Replace 10,000 matches in 0 files with “y”? More matches were not listed, and stay."
        );
    }

    #[test]
    fn searches_of_folders_nobody_is_in_are_forgotten() {
        let (dir, root) = tree(&[("a.txt", "x\n")]);
        let (other_dir, other) = tree(&[("b.txt", "x\n")]);
        let (mut app, projects) = app_with(dir.path(), &[&root, &other]);
        send(&mut app, SearchMsg::Open { replace: false });
        type_in(&mut app, Field::Text, "x");
        let _ = app.update(Message::Escape);
        let _ = app.update(Message::SelectProject(projects[1]));
        send(&mut app, SearchMsg::Open { replace: false });
        let _ = app.update(Message::Escape);
        let kept = |app: &App| (app.searches.folders.contains_key(&root), app.searches.folders.contains_key(&other));
        assert_eq!(kept(&app), (true, true));

        // Opened on and never searched: not kept once the dialog is elsewhere.
        let _ = app.update(Message::SelectProject(projects[0]));
        send(&mut app, SearchMsg::Open { replace: false });
        assert_eq!(kept(&app), (true, false));
        assert_eq!(shown(&app).hits, 1, "what was found is");
        let _ = app.update(Message::Escape);
        // Its project gone, so are its searches.
        app.dispatch(Command::DeleteProject(projects[0])).unwrap();
        let _ = app.update(Message::SelectProject(projects[1]));
        send(&mut app, SearchMsg::Open { replace: false });
        assert_eq!(kept(&app), (false, true));
        drop(other_dir);
    }

    #[test]
    fn quitting_waits_for_files_being_rewritten() {
        let writing = Writing::begin();
        let began = Instant::now();
        let done = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(writing);
        });
        wait_for_writing();
        assert!(began.elapsed() >= Duration::from_millis(140), "{:?}", began.elapsed());
        done.join().unwrap();
    }

    #[test]
    fn what_replacing_did_is_said_in_a_few_lines() {
        assert_eq!(
            said(1200, 3, Vec::new()),
            Said { text: "Replaced 1,200 matches in 3 files.".into(), failed: false }
        );
        let failed = |n: usize| (0..n).map(|i| format!("f{i}: no")).collect::<Vec<_>>();
        assert_eq!(said(0, 0, failed(1)).text, "Left alone: f0: no.");
        let many = said(2, 1, failed(5));
        assert_eq!(many.text.lines().count(), 5);
        assert!(many.text.ends_with("Left alone: f2: no.\nAnd 2 more left alone."), "{}", many.text);
        assert_eq!(count(1_000_000, "match", "matches"), "1,000,000 matches");
        assert_eq!(count(999, "match", "matches"), "999 matches");
    }

    #[test]
    fn a_folder_of_the_session_is_searched_in_a_search_of_its_own() {
        let (dir, root) = tree(&[("src/app/a.rs", "x\n"), ("docs/b.md", "x\n")]);
        let (mut app, _) = app_with(dir.path(), &[&root]);
        send(&mut app, SearchMsg::OpenIn(root.join("src").join("app")));
        assert!(open(&app));
        assert_eq!(app.searches.folder().unwrap().tabs.len(), 1, "the empty one is used");
        assert_eq!(shown(&app).query.include, "./src/app/");
        type_in(&mut app, Field::Text, "x");
        assert_eq!(listed(&app), ["src/app/a.rs", ">1: x"]);
        let _ = app.update(Message::Escape);

        send(&mut app, SearchMsg::OpenIn(root.join("docs")));
        assert_eq!(app.searches.folder().unwrap().tabs.len(), 2);
        assert_eq!((shown(&app).query.include.as_str(), shown(&app).query.text.as_str()), ("./docs/", ""));
        let _ = app.update(Message::Escape);
        // The session's own folder is all of it.
        send(&mut app, SearchMsg::OpenIn(root.clone()));
        assert_eq!(shown(&app).query.include, "");
        let _ = app.update(Message::Escape);

        // A name is not read as a pattern.
        let odd = root.join("pages").join("[id]");
        std::fs::create_dir_all(&odd).unwrap();
        std::fs::write(odd.join("c.tsx"), "x").unwrap();
        std::fs::create_dir_all(root.join("pages/i")).unwrap();
        std::fs::write(root.join("pages/i/d.tsx"), "x").unwrap();
        send(&mut app, SearchMsg::OpenIn(odd));
        assert_eq!(shown(&app).query.include, "./pages/[[]id]/");
        type_in(&mut app, Field::Text, "x");
        assert_eq!(listed(&app), ["pages/[id]/c.tsx", ">1: x"]);
        let _ = app.update(Message::Escape);
        let odd = root.join("{{slug}},v2");
        std::fs::create_dir_all(&odd).unwrap();
        std::fs::write(odd.join("e.txt"), "x").unwrap();
        std::fs::create_dir_all(root.join("slug")).unwrap();
        std::fs::write(root.join("slug/f.txt"), "x").unwrap();
        send(&mut app, SearchMsg::OpenIn(odd));
        assert_eq!(shown(&app).query.include, "./[{][{]slug[}][}][,]v2/");
        type_in(&mut app, Field::Text, "x");
        assert_eq!(listed(&app), ["{{slug}},v2/e.txt", ">1: x"]);
    }

    #[test]
    fn the_shortcuts_open_and_close_the_dialog() {
        let (dir, root) = tree(&[("a.txt", "x\n")]);
        let (mut app, projects) = app_with(dir.path(), &[&root, dir.path()]);
        let _ = app.update(Message::Shortcut(keymap::Action::SearchFiles));
        assert!(open(&app) && !shown(&app).replacing);
        // The one for replacing shows its field first, then closes too.
        let _ = app.update(Message::Shortcut(keymap::Action::ReplaceInFiles));
        assert!(open(&app) && shown(&app).replacing);
        let _ = app.update(Message::Shortcut(keymap::Action::ReplaceInFiles));
        assert!(!open(&app));
        let _ = app.update(Message::Shortcut(keymap::Action::ReplaceInFiles));
        assert!(open(&app) && shown(&app).replacing);
        let _ = app.update(Message::Shortcut(keymap::Action::SearchFiles));
        assert!(!open(&app));

        // Not over another dialog.
        let _ = app.update(Message::NewProject);
        let _ = app.update(Message::Shortcut(keymap::Action::SearchFiles));
        assert!(matches!(app.dialog, Some(Dialog::Project(_))));
        let _ = app.update(Message::Escape);

        // It closes when its folder is no longer the one on screen.
        let _ = app.update(Message::Shortcut(keymap::Action::SearchFiles));
        assert!(open(&app));
        let _ = app.update(Message::SelectProject(projects[1]));
        assert!(!open(&app) && app.searches.root().is_none());
    }

    #[test]
    fn the_arrow_keys_are_steps_and_nothing_else_is() {
        let key = |named| Key::Named(named);
        assert_eq!(step_of(&key(Named::ArrowDown), Modifiers::empty()), Some(Step::Down));
        assert_eq!(step_of(&key(Named::PageUp), Modifiers::SHIFT), Some(Step::PageUp));
        assert_eq!(step_of(&key(Named::ArrowUp), Modifiers::ALT), None, "moves between terminals");
        assert_eq!(step_of(&key(Named::Enter), Modifiers::empty()), None);
        assert_eq!(step_of(&Key::Character("j".into()), Modifiers::empty()), None);
    }

    #[test]
    fn what_is_typed_and_found_is_not_logged() {
        assert!(!SearchMsg::Typed(Field::Text, "secret".into()).loggable());
        assert!(!SearchMsg::News(SearchId(1), 1, Event::Found(Vec::new())).loggable());
        assert!(SearchMsg::Open { replace: false }.loggable() && SearchMsg::Enter.loggable());
    }
}
