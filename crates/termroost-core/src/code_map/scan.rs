//! Reads a project's files for the map, on a thread, and again each time
//! they change.
//!
//! A change on disk only says that it is time to look: the whole folder is
//! listed again, and the files that are not as they were are read. Listing
//! costs little, follows `.gitignore` the same way each time, and misses
//! nothing when a folder is renamed or the system loses count of changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use ignore::{DirEntry, WalkBuilder, WalkState};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use super::links::Read;
use super::said::{self, Said};
use super::{Language, outline};
use crate::lsp::client::FileChange;

/// How long a project must be still before its changes are read: an agent
/// writes several files in one go.
const GATHER: Duration = Duration::from_millis(250);
/// The longest a project that is never still goes unread.
const MAX_GATHER: Duration = Duration::from_secs(2);
/// How often a folder is looked at that can't be watched.
const POLL: Duration = Duration::from_secs(4);
/// Larger files are data, or made by a program.
pub(super) const MAX_FILE: u64 = 1024 * 1024;
/// Text whose lines are longer than this on average was squeezed by a
/// program: nobody reads its functions.
const MAX_AVERAGE_LINE: usize = 400;
/// Folders that hold other people's code, or what a build made, also where
/// no `.gitignore` says so.
const SKIPPED: [&str; 9] =
    ["node_modules", "target", "__pycache__", "venv", "site-packages", "obj", "_build", "dist-newstyle", "vendor"];

/// What changed in a project since the last of these.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub read: Vec<Read>,
    pub gone: Vec<PathBuf>,
    /// What became of each of them, for the language servers. Empty the
    /// first time, when nothing changed yet.
    pub changes: Vec<(PathBuf, FileChange)>,
    /// What is said of the project, when that changed.
    pub said: Option<Vec<Said>>,
    /// The last [`Scanner::look_now`] this has what was written before.
    pub look: u64,
}

impl Batch {
    /// Nothing changed: it only says that the scanner looked.
    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.gone.is_empty() && self.said.is_none()
    }
}

/// Reads a project until it is dropped.
#[derive(Debug)]
pub struct Scanner {
    _watcher: Option<RecommendedWatcher>,
    /// Dropped with it, which ends the thread.
    wake: mpsc::Sender<Wake>,
    looks: u64,
}

/// Why the scanner looks at the project again.
enum Wake {
    Changed,
    /// Someone waits for it (see [`Scanner::look_now`]).
    Now(u64),
}

impl Scanner {
    /// Reads the project in folder `root` and hands `batches` what is in
    /// it, then what changes.
    pub fn start(root: &Path, batches: async_channel::Sender<Batch>) -> Scanner {
        let (wake, woken) = mpsc::channel();
        let watcher = watch(root, wake.clone());
        let watched = watcher.is_some();
        let root = root.to_path_buf();
        std::thread::spawn(move || {
            let mut known = HashMap::new();
            let mut first = true;
            let mut said = Vec::new();
            let (mut asked, mut answered) = (0, 0);
            loop {
                let mut batch = look(&root, &mut known, first);
                let now = said::read(&root);
                if now != said {
                    said.clone_from(&now);
                    batch.said = Some(now);
                }
                batch.look = asked;
                let news = first || !batch.is_empty() || asked != answered;
                if news && batches.send_blocking(batch).is_err() {
                    return;
                }
                first = false;
                answered = asked;
                if !wait(&woken, watched, &mut asked) {
                    return;
                }
            }
        });
        Scanner { _watcher: watcher, wake, looks: 0 }
    }

    /// Looks at the project at once, without waiting to hear of a change or
    /// for the project to be still. The batch whose `look` is what this
    /// returns, or more, has all that was written until now; it comes also
    /// if nothing was.
    pub fn look_now(&mut self) -> u64 {
        self.looks += 1;
        let _ = self.wake.send(Wake::Now(self.looks));
        self.looks
    }
}

/// Waits for a change, and then for the project to be still, or until
/// someone asks to look at once, which `asked` then says. `false` when nobody
/// wants to know any more.
fn wait(woken: &mpsc::Receiver<Wake>, watched: bool, asked: &mut u64) -> bool {
    let mut changed = None;
    loop {
        let next = match changed {
            Some(_) => woken.recv_timeout(GATHER),
            None if watched => woken.recv().map_err(RecvTimeoutError::from),
            None => woken.recv_timeout(POLL),
        };
        match next {
            Ok(Wake::Now(look)) => {
                *asked = look;
                // The look has what else was heard of by now, too.
                for wake in woken.try_iter() {
                    if let Wake::Now(look) = wake {
                        *asked = look;
                    }
                }
                return true;
            }
            Ok(Wake::Changed) => {
                if changed.get_or_insert_with(Instant::now).elapsed() >= MAX_GATHER {
                    return true;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => return true,
        }
    }
}

/// Watches everything in `root`, and says so each time a file the map reads,
/// or anything that could be a folder, changes.
fn watch(root: &Path, wake: mpsc::Sender<Wake>) -> Option<RecommendedWatcher> {
    let top = root.to_path_buf();
    let heard = move |event: notify::Result<notify::Event>| {
        let matters = match &event {
            Err(_) => true,
            Ok(event) if event.need_rescan() => true,
            Ok(event) => !matches!(event.kind, EventKind::Access(_)) && event.paths.iter().any(|p| counts(&top, p)),
        };
        if matters {
            let _ = wake.send(Wake::Changed);
        }
    };
    // On Linux this is a watch for each folder in it, those a build fills
    // included: past the system's limit, the folder is looked at instead.
    let mut watcher = notify::recommended_watcher(heard).ok()?;
    match watcher.watch(root, RecursiveMode::Recursive) {
        Ok(()) => Some(watcher),
        Err(e) => {
            tracing::warn!(error = %e, "could not watch a project for its map");
            None
        }
    }
}

/// Whether a change at `path` can be one to the files the map reads.
fn counts(root: &Path, path: &Path) -> bool {
    let inside = path.strip_prefix(root).unwrap_or(path);
    let skipped = |part: std::path::Component<'_>| {
        let part = part.as_os_str().to_string_lossy();
        part == ".git" || SKIPPED.contains(&&*part)
    };
    if inside.components().any(skipped) {
        return false;
    }
    // No extension: a folder came, went or was renamed.
    Language::of(path).is_some()
        || path.extension().is_none()
        || path.ends_with(".gitignore")
        || path.ends_with(said::FILE)
}

/// How a file was when it was last read.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    written: Option<SystemTime>,
    len: u64,
}

/// Lists the project, reads what is not as it is `known`, and says what
/// changed.
fn look(root: &Path, known: &mut HashMap<PathBuf, Stamp>, first: bool) -> Batch {
    let now = list(root);
    let mut batch = Batch::default();
    known.retain(|path, _| {
        let there = now.contains_key(path);
        if !there {
            batch.gone.push(path.clone());
            batch.changes.push((path.clone(), FileChange::Deleted));
        }
        there
    });
    let changed: Vec<(&PathBuf, &Stamp)> = now.iter().filter(|(path, stamp)| known.get(*path) != Some(stamp)).collect();
    let read = read_all(&changed.iter().map(|(path, _)| path.as_path()).collect::<Vec<_>>());
    for (path, stamp) in changed {
        // One that can't be read now is tried again at the next change.
        let readable = read.iter().any(|r| r.path == *path);
        let before = if readable { known.insert(path.clone(), *stamp) } else { known.remove(path) };
        match (before, readable) {
            (None, true) => batch.changes.push((path.clone(), FileChange::Created)),
            (Some(_), true) => batch.changes.push((path.clone(), FileChange::Written)),
            (Some(_), false) => batch.gone.push(path.clone()),
            (None, false) => {}
        }
    }
    if first {
        batch.changes.clear();
    }
    batch.read = read;
    batch
}

/// Every file of the project that the map reads.
fn list(root: &Path) -> HashMap<PathBuf, Stamp> {
    let found = Mutex::new(HashMap::new());
    let wanted = |entry: &DirEntry| {
        let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
        let name = entry.file_name().to_string_lossy();
        entry.depth() == 0 || !is_dir || !SKIPPED.contains(&&*name)
    };
    let walk = WalkBuilder::new(root).filter_entry(wanted).build_parallel();
    walk.run(|| {
        Box::new(|entry| {
            let Ok(entry) = entry else { return WalkState::Continue };
            if !entry.file_type().is_some_and(|t| t.is_file()) || Language::of(entry.path()).is_none() {
                return WalkState::Continue;
            }
            if let Ok(meta) = entry.metadata().map(|m| Stamp { written: m.modified().ok(), len: m.len() })
                && meta.len <= MAX_FILE
                && let Ok(mut found) = found.lock()
            {
                found.insert(entry.into_path(), meta);
            }
            WalkState::Continue
        })
    });
    found.into_inner().unwrap_or_default()
}

/// Reads files and their outlines, on as many threads as the computer runs
/// at once.
fn read_all(paths: &[&Path]) -> Vec<Read> {
    on_threads(paths, |path| read_file(path))
}

/// [`read_all`], of files whose texts are here.
pub(super) fn read_texts(files: &[(PathBuf, &str)]) -> Vec<Read> {
    on_threads(files, |(path, text)| read_text(path, text))
}

fn on_threads<T: Sync>(files: &[T], read_one: impl Fn(&T) -> Option<Read> + Sync) -> Vec<Read> {
    let threads = std::thread::available_parallelism().map_or(4, usize::from).min(files.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let read = Mutex::new(Vec::with_capacity(files.len()));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(file) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    if let Some(file) = read_one(file)
                        && let Ok(mut read) = read.lock()
                    {
                        read.push(file);
                    }
                }
            });
        }
    });
    let mut read = read.into_inner().unwrap_or_default();
    read.sort_by(|a, b| a.path.cmp(&b.path));
    read
}

/// Reads the file at `path`; `None` for one that isn't text, or that a
/// program squeezed.
pub fn read_file(path: &Path) -> Option<Read> {
    read_text(path, &std::fs::read_to_string(path).ok()?)
}

/// Whether a file, by its path in a project, is in a folder the map passes
/// over.
pub(super) fn is_skipped(path: &str) -> bool {
    path.rsplit_once('/').is_some_and(|(folders, _)| folders.split('/').any(|f| SKIPPED.contains(&f)))
}

/// Reads the outline of a file with this text, as [`read_file`] does.
fn read_text(path: &Path, text: &str) -> Option<Read> {
    let language = Language::of(path)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.len() / (text.matches('\n').count() + 1) > MAX_AVERAGE_LINE {
        return None;
    }
    let outline = Arc::new(outline::read(language, text));
    Some(Read { path: path.to_path_buf(), language, outline, text: text.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn names(root: &Path, paths: impl IntoIterator<Item = PathBuf>) -> Vec<String> {
        let mut names: Vec<String> =
            paths.into_iter().map(|p| p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/")).collect();
        names.sort();
        names
    }

    #[test]
    fn only_the_projects_own_code_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        write(root, ".gitignore", "made/\n");
        write(root, "src/main.rs", "fn main() {}\n");
        write(root, "web/app.tsx", "const a = 1;\n");
        write(root, "web/app.min.js", &"x();".repeat(400));
        write(root, "made/out.rs", "fn made() {}\n");
        write(root, "node_modules/lib/index.js", "function lib() {}\n");
        write(root, "README.md", "# Read me\n");
        let batch = look(root, &mut HashMap::new(), true);
        assert_eq!(names(root, batch.read.into_iter().map(|r| r.path)), ["src/main.rs", "web/app.tsx"]);
        assert!(batch.changes.is_empty(), "nothing changed yet");
    }

    #[test]
    fn what_changes_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "a.py", "def a(): pass\n");
        write(root, "b.py", "def b(): pass\n");
        write(root, "c.py", "def c(): pass\n");
        let mut known = HashMap::new();
        assert_eq!(look(root, &mut known, true).read.len(), 3);
        assert!(look(root, &mut known, false).read.is_empty(), "nothing changed");

        write(root, "a.py", "def a(): return 1\n");
        write(root, "d.py", "def d(): pass\n");
        std::fs::remove_file(root.join("b.py")).unwrap();
        let batch = look(root, &mut known, false);
        assert_eq!(names(root, batch.read.iter().map(|r| r.path.clone())), ["a.py", "d.py"]);
        assert_eq!(names(root, batch.gone.clone()), ["b.py"]);
        let mut changes = batch.changes.clone();
        changes.sort_by(|a, b| a.0.cmp(&b.0));
        let kinds: Vec<FileChange> = changes.iter().map(|(_, change)| *change).collect();
        assert_eq!(kinds, [FileChange::Written, FileChange::Deleted, FileChange::Created]);
    }

    #[test]
    fn a_scanner_hears_of_changes_and_ends_when_dropped() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.py", "def a(): pass\n");
        let (tx, rx) = async_channel::unbounded();
        let scanner = Scanner::start(dir.path(), tx);
        assert_eq!(rx.recv_blocking().unwrap().read.len(), 1);
        write(dir.path(), "sub/b.py", "def b(): pass\n");
        let batch = rx.recv_blocking().unwrap();
        assert_eq!(batch.read[0].outline.items[0].name, "b");
        drop(scanner);
        assert!(rx.recv_blocking().is_err(), "its thread ended");
    }

    #[test]
    fn it_looks_at_once_when_asked_and_says_so_without_news() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.py", "def a(): pass\n");
        let (tx, rx) = async_channel::unbounded();
        let mut scanner = Scanner::start(dir.path(), tx);
        assert_eq!(rx.recv_blocking().unwrap().look, 0);
        let look = scanner.look_now();
        let batch = rx.recv_blocking().unwrap();
        assert!(batch.is_empty() && batch.look == look);
        write(dir.path(), "b.py", "def b(): pass\n");
        let look = scanner.look_now();
        let mut read = Vec::new();
        loop {
            let batch = rx.recv_blocking().unwrap();
            read.extend(batch.read.into_iter().map(|r| r.path));
            if batch.look >= look {
                break;
            }
        }
        assert_eq!(names(dir.path(), read), ["b.py"]);
    }

    #[test]
    fn what_a_build_writes_is_no_news() {
        let root = Path::new("/work");
        assert!(counts(root, Path::new("/work/src/main.rs")));
        assert!(counts(root, Path::new("/work/src")), "perhaps a folder");
        assert!(!counts(root, Path::new("/work/target/debug/a.rs")));
        assert!(!counts(root, Path::new("/work/.git/index")));
        assert!(!counts(root, Path::new("/work/notes.txt")));
    }
}
