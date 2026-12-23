//! The whole versions of the files whose changes are open, so that their
//! hunks are colored as the file reads up to them (see
//! `diff_lines::FileColors`): a hunk can start inside a comment or a
//! docstring. Read on a thread, from git by blob id, or from the working
//! tree for a change not staged yet (git only hashes that side). Kept by id
//! while an open diff needs them, so a file isn't read again, nor colored
//! again, until it changes.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use iced::Task;
use termroost_core::git::{FileDiff, Repo};

use super::GitViewMsg;
use crate::app::{App, Message};
use crate::diff_lines::{FileColors, Source};
use crate::editor::DocKind;
use crate::editor::code_theme::CodeTheme;

/// Versions bigger than this aren't read: their hunks are colored on their
/// own.
const MAX_BYTES: u64 = 2 << 20;
/// Nor those of files changed further down than this, which would take
/// long to read that far.
const MAX_LINE: u32 = 20_000;

#[derive(Default)]
pub struct Sources {
    /// By blob id; `None` when it couldn't be read (too big, not text).
    texts: HashMap<String, Option<Arc<Source>>>,
    /// Ids being read.
    reading: HashSet<String>,
    /// Colors read from them, made when a file is first shown; `None` when
    /// its versions don't fit its hunks.
    colors: RefCell<HashMap<ColorsKey, Option<Rc<RefCell<FileColors>>>>>,
}

/// A file's versions (by id), its language, and the colors' theme.
#[derive(Debug, PartialEq, Eq, Hash)]
struct ColorsKey {
    old: String,
    new: String,
    path: String,
    old_path: Option<String>,
    theme: CodeTheme,
}

/// The ids of `file`'s versions before and after the change, when its
/// hunks are better colored from them: some start below the first line.
fn versions(file: &FileDiff) -> Option<(&str, &str)> {
    let below_top = file.hunks.iter().any(|h| h.old_start > 1 || h.new_start > 1);
    let deepest = file.hunks.iter().map(|h| (h.old_start + h.old_lines).max(h.new_start + h.new_lines)).max()?;
    if file.binary || file.large || file.lossy || !below_top || deepest > MAX_LINE {
        return None;
    }
    file.blobs.as_ref().map(|(old, new)| (old.as_str(), new.as_str()))
}

/// No version (all zeros): the side of a new file before it, or of a
/// deleted one after.
fn none(id: &str) -> bool {
    id.bytes().all(|b| b == b'0')
}

impl Sources {
    /// Version `id`, if read (empty when there is none).
    fn source(&self, id: &str) -> Option<Arc<Source>> {
        if none(id) {
            return Some(Arc::new(Source::new(String::new())));
        }
        self.texts.get(id)?.clone()
    }

    /// Colors for `file`'s hunks read from its whole versions, in the
    /// colors of `theme`: once the versions are read, and if they fit the
    /// hunks.
    pub(crate) fn colors(&self, file: &FileDiff, theme: CodeTheme) -> Option<Rc<RefCell<FileColors>>> {
        let (old, new) = versions(file)?;
        let key = ColorsKey {
            old: old.to_owned(),
            new: new.to_owned(),
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            theme,
        };
        if let Some(colors) = self.colors.borrow().get(&key) {
            return colors.clone();
        }
        let colors =
            FileColors::new(file, self.source(old)?, self.source(new)?, theme).map(|c| Rc::new(RefCell::new(c)));
        self.colors.borrow_mut().insert(key, colors.clone());
        colors
    }
}

impl App {
    /// Reads the versions of the files whose changes are open that aren't
    /// read (or being read) yet, and forgets those no open diff needs.
    pub(super) fn read_sources(&mut self) -> Task<Message> {
        // Each id, with its repository and where the working tree has it
        // (the new side of a change not staged, which git only hashed).
        let mut wanted: HashMap<String, (Repo, Option<PathBuf>)> = HashMap::new();
        let mut want = |repo: &Repo, file: &FileDiff, in_worktree: bool| {
            let Some((old, new)) = versions(file) else { return };
            for (id, path) in [(old, None), (new, in_worktree.then(|| repo.file(&file.path)))] {
                if !none(id) {
                    wanted.entry(id.to_owned()).or_insert_with(|| (repo.clone(), path));
                }
            }
        };
        for doc in self.editors.values().flat_map(|f| &f.open) {
            match &doc.kind {
                DocKind::Changes(c) => {
                    if let Some(Ok(w)) = &c.changes {
                        w.staged.iter().for_each(|f| want(&c.repo, f, false));
                        w.unstaged.iter().chain(&w.ignored).for_each(|f| want(&c.repo, f, true));
                    }
                }
                DocKind::Commit(c) => {
                    if let Some(Ok(d)) = &c.details {
                        d.files.iter().for_each(|f| want(&c.repo, f, false));
                    }
                }
                _ => {}
            }
        }
        let s = &mut self.sources;
        s.texts.retain(|id, _| wanted.contains_key(id));
        let needed = |id: &str| none(id) || wanted.contains_key(id);
        s.colors.get_mut().retain(|k, _| needed(&k.old) && needed(&k.new));
        wanted.retain(|id, _| !s.texts.contains_key(id) && !s.reading.contains(id));
        s.reading.extend(wanted.keys().cloned());
        // By repository: git reads all of one's at once.
        let mut asked: HashMap<PathBuf, (Repo, Asked)> = HashMap::new();
        for (id, (repo, path)) in wanted {
            asked.entry(repo.worktree.clone()).or_insert_with(|| (repo, Vec::new())).1.push((id, path));
        }
        Task::batch(asked.into_values().map(|(repo, ids)| {
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let _ = tx.send_blocking(read(&repo, ids));
            });
            Task::perform(async move { rx.recv().await.unwrap_or_default() }, |read| {
                Message::GitView(GitViewMsg::SourcesRead(read))
            })
        }))
    }

    /// Takes in versions read.
    pub(super) fn take_sources(&mut self, read: Vec<(String, Option<Arc<Source>>)>) {
        for (id, source) in read {
            self.sources.reading.remove(&id);
            self.sources.texts.insert(id, source);
        }
    }
}

/// Versions to read: each id, and where the working tree has it, if git
/// may not.
type Asked = Vec<(String, Option<PathBuf>)>;

/// Reads versions `ids` of `repo`'s files: from git, else from the working
/// tree where given. `None` for those neither has, too big ones, and those
/// that aren't UTF-8.
fn read(repo: &Repo, ids: Asked) -> Vec<(String, Option<Arc<Source>>)> {
    let wanted: Vec<&str> = ids.iter().map(|(id, _)| id.as_str()).collect();
    let mut blobs = repo.blobs(&wanted, MAX_BYTES).unwrap_or_else(|e| {
        tracing::warn!(repo = %repo.worktree.display(), error = %e, "reading the versions of changed files failed");
        HashMap::new()
    });
    ids.into_iter()
        .map(|(id, path)| {
            let bytes = blobs.remove(&id).or_else(|| path.as_deref().and_then(|path| read_file(repo, path)));
            let source = bytes.and_then(|b| String::from_utf8(b).ok()).map(|text| Arc::new(Source::new(text)));
            (id, source)
        })
        .collect()
}

/// A file of `repo`'s working tree, unless too big.
fn read_file(repo: &Repo, path: &Path) -> Option<Vec<u8>> {
    repo.machine.read_file(path, MAX_BYTES).ok().map(|(_, bytes)| bytes)
}

#[cfg(test)]
mod tests {
    use termroost_core::git::{DiffLine, FileStatus, Hunk, LineKind};

    use super::*;

    fn file(hunks: &[(u32, u32, u32, u32)]) -> FileDiff {
        let hunk = |&(old_start, old_lines, new_start, new_lines): &(u32, u32, u32, u32)| Hunk {
            old_start,
            old_lines,
            new_start,
            new_lines,
            context: String::new(),
            lines: vec![DiffLine {
                kind: LineKind::Context,
                text: "x".into(),
                old: None,
                new: None,
                no_newline: false,
            }],
        };
        FileDiff {
            path: "a.py".into(),
            old_path: None,
            status: FileStatus::Modified,
            binary: false,
            large: false,
            mode: None,
            blobs: Some(("a".repeat(40), "b".repeat(40))),
            hunks: hunks.iter().map(hunk).collect(),
            lossy: false,
        }
    }

    #[test]
    fn versions_are_read_for_hunks_below_the_top() {
        let ids = Some(("a".repeat(40), "b".repeat(40)));
        let of = |f: &FileDiff| versions(f).map(|(a, b)| (a.to_owned(), b.to_owned()));
        assert_eq!(of(&file(&[(7, 7, 7, 8)])), ids);
        assert_eq!(of(&file(&[(1, 3, 1, 4), (40, 6, 41, 6)])), ids, "one hunk further down is enough");
        assert_eq!(of(&file(&[(1, 3, 1, 4)])), None, "a hunk at the top reads the same on its own");
        assert_eq!(of(&file(&[(0, 0, 1, 9)])), None, "a new file");
        assert_eq!(of(&file(&[(MAX_LINE, 3, MAX_LINE, 3)])), None, "too far down");
        assert_eq!(of(&file(&[])), None);
        let mut f = file(&[(7, 7, 7, 8)]);
        f.lossy = true;
        assert_eq!(of(&f), None, "not UTF-8");
        f.lossy = false;
        f.blobs = None;
        assert_eq!(of(&f), None, "an untracked file, or a conflict");
        assert!(none(&"0".repeat(40)) && !none(&"a".repeat(40)));
    }
}
