//! Reading and writing a project's files, on whichever computer they are
//! (see [`crate::Machine`]): the Files tab's listings, the editor's reads and
//! saves. These run on this computer; a remote project's run on its host,
//! in Terminal Rooster's helper there.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

pub mod moves;

/// One file or folder in a listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    /// It is a link to what it shows as: a folder, if `is_dir`.
    pub link: bool,
    /// Git's ignore rules leave it out.
    pub ignored: bool,
}

/// What a file is like on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMeta {
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub is_file: bool,
}

impl FileMeta {
    fn of(meta: &std::fs::Metadata) -> FileMeta {
        FileMeta { len: meta.len(), modified: meta.modified().ok(), is_file: meta.is_file() }
    }
}

/// Why a file could not be read or written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FsError {
    NotFound,
    /// It is a folder, or something else that isn't a file.
    NotAFile,
    /// Larger than the most that was asked for.
    TooLarge,
    /// Anything else, in words (permissions, a drive or a connection gone).
    Other(String),
}

impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FsError::NotFound => f.write_str("it does not exist"),
            FsError::NotAFile => f.write_str("it is not a file"),
            FsError::TooLarge => f.write_str("it is too large"),
            FsError::Other(e) => f.write_str(e),
        }
    }
}

impl From<std::io::Error> for FsError {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::NotFound => FsError::NotFound,
            _ => FsError::Other(e.to_string()),
        }
    }
}

/// A folder as it was read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderRead {
    pub dir: PathBuf,
    /// What is in it (see [`list_dir`]), or why it couldn't be read.
    pub entries: Result<Vec<Entry>, String>,
    /// It has a `.git` of its own: it is the top of a repository or working
    /// tree, whose files are that one's to commit.
    pub own_git: bool,
}

impl FolderRead {
    /// Reads the folder at `dir`.
    pub fn of(dir: PathBuf) -> FolderRead {
        let (entries, own_git) = match list(&dir) {
            Ok((entries, own_git)) => (Ok(entries), own_git),
            Err(e) => (Err(e), false),
        };
        FolderRead { dir, entries, own_git }
    }

    /// The folder at `dir`, which couldn't be read: `why`.
    pub fn failed(dir: PathBuf, why: String) -> FolderRead {
        FolderRead { dir, entries: Err(why), own_git: false }
    }
}

/// The files and folders in `dir`: folders first, then by name ignoring case.
/// `.git` (a folder, or a file in a linked worktree) is left out.
pub fn list_dir(dir: &Path) -> Result<Vec<Entry>, String> {
    list(dir).map(|(entries, _)| entries)
}

/// [`list_dir`], and whether `dir` has a `.git`.
fn list(dir: &Path) -> Result<(Vec<Entry>, bool), String> {
    let read: Vec<std::fs::DirEntry> =
        std::fs::read_dir(dir).map_err(|e| e.to_string())?.filter_map(Result::ok).collect();
    let own_git = read.iter().any(|e| e.file_name() == ".git");
    // What a walk that follows git's rules (as git does: only inside a
    // repository) still lists; the rest is ignored. Hidden files count too.
    let kept: HashSet<PathBuf> = ignore::WalkBuilder::new(dir)
        .max_depth(Some(1))
        .hidden(false)
        .ignore(false)
        .parents(true)
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.depth() == 1)
        .map(ignore::DirEntry::into_path)
        .collect();
    let mut entries: Vec<Entry> = read
        .into_iter()
        .filter(|e| e.file_name() != ".git")
        .map(|e| {
            let path = e.path();
            // The listing knows the type for free; only links need a look at their target.
            let (is_dir, link) = match e.file_type() {
                Ok(t) if t.is_symlink() => (path.is_dir(), true),
                Ok(t) => (t.is_dir(), false),
                Err(_) => (false, false),
            };
            let ignored = !kept.contains(&path);
            Entry { name: e.file_name().to_string_lossy().into_owned(), path, is_dir, link, ignored }
        })
        .collect();
    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.name.clone()));
    Ok((entries, own_git))
}

/// Where a file named `name` goes in `dir`. The name may go through folders
/// (`docs/notes.md`), but not out of `dir`.
pub fn new_file_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    // Not a part Windows would name otherwise (`notes.` becomes `notes`).
    let kept = |part: &std::ffi::OsStr| !changed_by_system(&part.to_string_lossy());
    let plain = Path::new(name).components().all(|c| matches!(c, Component::Normal(part) if kept(part)));
    if name.is_empty() || !plain || name.ends_with(std::path::is_separator) {
        return Err("Not a file name".into());
    }
    Ok(dir.join(name))
}

/// Creates an empty file at `path`, and the folders it goes in. A file
/// already there is left alone.
pub fn create_file(path: &Path) -> Result<(), String> {
    let exists = || format!("{} already exists", path.file_name().unwrap_or_default().to_string_lossy());
    // Checked first: on Windows, a folder in the way is "access denied".
    if path.symlink_metadata().is_ok() {
        return Err(exists());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(exists()),
        Err(e) => Err(e.to_string()),
    }
}

/// Creates the folder at `path`, and the folders it goes in. What is there
/// already is left alone.
pub fn create_folder(path: &Path) -> Result<(), String> {
    // `create_dir_all` is content with a folder that is there.
    if path.symlink_metadata().is_ok() {
        return Err(format!("{} already exists", path.file_name().unwrap_or_default().to_string_lossy()));
    }
    std::fs::create_dir_all(path).map_err(|e| e.to_string())
}

/// Whether the system would give something named `name` another name:
/// Windows drops the dots and spaces a name ends with, so the name asked for
/// is then not the name on disk.
pub fn changed_by_system(name: &str) -> bool {
    cfg!(windows) && name.ends_with(['.', ' '])
}

/// Deletes a file, or a folder and all in it, for good. A link is deleted,
/// not what it points to.
pub fn delete_for_good(path: &Path) -> std::io::Result<()> {
    if path.symlink_metadata()?.is_dir() || path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// What the file at `path` is like.
pub fn metadata(path: &Path) -> Result<FileMeta, FsError> {
    Ok(FileMeta::of(&std::fs::metadata(path)?))
}

/// The file at `path`, if it is one of at most `max` bytes, with what it was
/// like just before it was read (so a change in between shows up later).
pub fn read_file(path: &Path, max: u64) -> Result<(FileMeta, Vec<u8>), FsError> {
    let meta = metadata(path)?;
    if !meta.is_file {
        return Err(FsError::NotAFile);
    }
    if meta.len > max {
        return Err(FsError::TooLarge);
    }
    // No further than `max`, whatever size it gave: a file of `/proc` says it
    // is empty and may go on for gigabytes.
    let mut bytes = Vec::with_capacity(meta.len as usize);
    std::fs::File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(FsError::TooLarge);
    }
    Ok((meta, bytes))
}

/// Writes `bytes` to `path` and says what the file is like now.
pub fn write_file(path: &Path, bytes: &[u8]) -> Result<FileMeta, FsError> {
    match (std::fs::write(path, bytes), path.parent()) {
        // Its folder went too: made again.
        (Err(e), Some(folder)) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(folder)?;
            std::fs::write(path, bytes)?;
        }
        (written, _) => written?,
    }
    metadata(path)
}

/// The folder `path` names, made absolute: `~` and a path starting with
/// `~/` (on Windows `~\` too) are in the home folder, and so is a relative
/// path. `None` when it is not a folder.
pub fn resolve_dir(path: &Path) -> Result<PathBuf, String> {
    let home = || directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()).unwrap_or_default();
    let text = path.to_string_lossy();
    let in_home = text.strip_prefix("~/").or_else(|| text.strip_prefix(r"~\").filter(|_| cfg!(windows)));
    let full = if text.is_empty() || text == "~" {
        home()
    } else if let Some(rest) = in_home {
        home().join(rest)
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        home().join(path)
    };
    match std::fs::metadata(&full) {
        Ok(m) if m.is_dir() => Ok(normalize(&full)),
        Ok(_) => Err(format!("{} is not a folder", full.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!("{} does not exist", full.display())),
        Err(e) => Err(format!("can't open {}: {e}", full.display())),
    }
}

/// `path` without `.` and `..` parts (without following links, unlike
/// `canonicalize`, so a folder keeps the name it was given).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// A folder and those in it, for picking one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderList {
    pub dir: PathBuf,
    /// The folder it is in; `None` at the top.
    pub parent: Option<PathBuf>,
    /// By name, ignoring case.
    pub folders: Vec<SubFolder>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubFolder {
    pub name: String,
    pub path: PathBuf,
    /// Its system leaves it out unless asked (`.config`).
    pub hidden: bool,
}

/// The folder at `path`, written as [`resolve_dir`] takes it, and those in it.
pub fn browse(path: &Path) -> Result<FolderList, String> {
    let dir = resolve_dir(path)?;
    let read = std::fs::read_dir(&dir).map_err(|e| format!("can't open {}: {e}", dir.display()))?;
    let mut folders: Vec<SubFolder> = read
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            SubFolder { hidden: is_hidden(&e, &name), name, path: e.path() }
        })
        .collect();
    folders.sort_by_cached_key(|f| (f.name.to_lowercase(), f.name.clone()));
    Ok(FolderList { parent: dir.parent().map(Path::to_path_buf), dir, folders })
}

fn is_hidden(entry: &std::fs::DirEntry, name: &str) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const HIDDEN: u32 = 2;
        if entry.metadata().is_ok_and(|m| m.file_attributes() & HIDDEN != 0) {
            return true;
        }
    }
    #[cfg(not(windows))]
    let _ = entry;
    name.starts_with('.')
}

/// The folders whose path starts with `partial` (`/srv/a` gives `/srv/app/`
/// and `/srv/assets/`), for completing a folder as it is typed. At most
/// `limit` of them, sorted. On Windows a path may be typed with `\` as well
/// (`C:\Us` gives `C:\Users\`), and names are matched whatever their case,
/// as the system takes them.
pub fn complete_dir(partial: &str, limit: usize) -> Vec<String> {
    let last = if cfg!(windows) { partial.rfind(['/', '\\']) } else { partial.rfind('/') };
    let Some(last) = last else { return Vec::new() };
    let (dir, prefix) = (&partial[..=last], &partial[last + 1..]);
    // Ends each with the separator the path was typed with.
    let separator = &partial[last..=last];
    let Ok(entries) = std::fs::read_dir(if dir.is_empty() { "/" } else { dir }) else { return Vec::new() };
    let hidden = prefix.starts_with('.');
    let starts = |name: &str| match name.get(..prefix.len()) {
        Some(start) if cfg!(windows) => start.eq_ignore_ascii_case(prefix),
        start => start == Some(prefix),
    };
    let mut found: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| starts(name) && (hidden || !name.starts_with('.')))
        .map(|name| format!("{dir}{name}{separator}"))
        .collect();
    found.sort();
    found.truncate(limit);
    found
}

/// Which of `paths` are folders.
pub fn are_dirs(paths: &[PathBuf]) -> Vec<bool> {
    paths.iter().map(|p| p.is_dir()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn a_folder_is_browsed_for_the_folders_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        for d in ["beta", "Alpha", ".config", "beta/deep"] {
            std::fs::create_dir(top.join(d)).unwrap();
        }
        std::fs::write(top.join("notes.txt"), "").unwrap();
        let listed = browse(top).unwrap();
        assert_eq!((listed.dir.as_path(), listed.parent.as_deref()), (top, top.parent()));
        let shown: Vec<(&str, bool)> = listed.folders.iter().map(|f| (f.name.as_str(), f.hidden)).collect();
        assert_eq!(shown, [(".config", true), ("Alpha", false), ("beta", false)], "no files, whatever the case");
        // Into one, and back up from it.
        let beta = browse(&listed.folders[2].path).unwrap();
        assert_eq!(beta.folders[0].name, "deep");
        assert_eq!(browse(&beta.parent.unwrap()), Ok(listed));
        assert_eq!(browse(&top.join("beta").join("..")).unwrap().dir, top);
        assert!(browse(&top.join("gone")).unwrap_err().contains("does not exist"));
        assert!(browse(&top.join("notes.txt")).unwrap_err().contains("is not a folder"));
        // The top of it all has nothing above it.
        let root = top.ancestors().last().unwrap();
        assert_eq!(browse(root).unwrap().parent, None);
    }

    #[test]
    fn folders_come_first_and_git_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["b.txt", "A.txt"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        for d in ["zeta", ".git"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
        }
        assert_eq!(names(&list_dir(dir.path()).unwrap()), ["zeta", "A.txt", "b.txt"]);
    }

    #[test]
    fn reading_says_why_not() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        assert_eq!(read_file(&file, 10), Err(FsError::NotFound));
        std::fs::write(&file, "hello").unwrap();
        assert_eq!(read_file(&file, 4), Err(FsError::TooLarge));
        let (meta, bytes) = read_file(&file, 10).unwrap();
        assert_eq!((meta.len, bytes.as_slice()), (5, &b"hello"[..]));
        assert_eq!(read_file(dir.path(), 10), Err(FsError::NotAFile));
        let written = write_file(&file, b"hi").unwrap();
        assert_eq!(written.len, 2);
    }

    #[test]
    fn folders_resolve_from_home_and_complete() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("app/src")).unwrap();
        std::fs::create_dir(dir.path().join("assets")).unwrap();
        std::fs::create_dir(dir.path().join(".hidden")).unwrap();
        std::fs::write(dir.path().join("apple.txt"), "").unwrap();
        let app = dir.path().join("app");
        assert_eq!(resolve_dir(&app.join("src/..")).unwrap(), app);
        assert!(resolve_dir(&dir.path().join("apple.txt")).unwrap_err().contains("not a folder"));
        assert!(resolve_dir(&dir.path().join("nope")).unwrap_err().contains("does not exist"));
        let base = format!("{}/", dir.path().display());
        assert_eq!(complete_dir(&format!("{base}a"), 10), [format!("{base}app/"), format!("{base}assets/")]);
        assert_eq!(complete_dir(&format!("{base}."), 10), [format!("{base}.hidden/")]);
        assert_eq!(complete_dir(&format!("{base}a"), 1).len(), 1);
        // As Windows' paths are typed: with `\`, in any case.
        if cfg!(windows) {
            let base = format!("{}\\", dir.path().display());
            assert_eq!(complete_dir(&format!("{base}AS"), 10), [format!("{base}assets\\")]);
        } else {
            assert!(complete_dir(&format!("{base}AS"), 10).is_empty());
        }
    }
}
