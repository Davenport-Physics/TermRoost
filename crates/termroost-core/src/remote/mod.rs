//! Projects on other computers, reached over SSH.
//!
//! A project's [`crate::Project::host`] names the SSH host its folder is on.
//! Terminal Rooster connects to it with `ssh`, which runs Terminal Rooster's
//! helper there (see [`server`]), copied there first when needed (see
//! [`bootstrap`]). One connection per host carries everything:
//!
//! * **Terminals** run under helpers of their own on the host (as terminals
//!   that keep running do here, see [`crate::host`]), so they run on while the
//!   connection is down and are shown again, as they are, once it is back.
//! * **Agents** are found by looking at the host's processes and their
//!   records there, so their exact sessions are resumed as here.
//! * **Files and git** go through [`Machine`], which does what was asked on
//!   the computer the folder is on.

pub(crate) mod bootstrap;
pub(crate) mod client;
pub mod helpers;
pub(crate) mod server;
pub(crate) mod wire;

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use bootstrap::{BINARY_ENV, REMOTE_ARG, SSH_ENV, check_host, powershell_command, powershell_string};

/// This program, for starting it again (as a terminal's helper): on Linux
/// through `/proc/self/exe`, which still works after a newer build of the
/// helper replaced (or deleted) the file it was started from.
pub fn this_program() -> std::io::Result<PathBuf> {
    let proc_exe = Path::new("/proc/self/exe");
    if cfg!(target_os = "linux") && proc_exe.exists() {
        return Ok(proc_exe.to_path_buf());
    }
    std::env::current_exe()
}
pub use client::{RemoteHost, RemoteStatus, Transport};
pub use server::serve;

use std::io::BufRead;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::files::{FileMeta, FolderList, FolderRead, FsError};
use crate::git::Status;
use crate::host::client::Duplex;
use crate::search::engine::{self, Context, Event, Filters, Hit, Matcher, Query};
use crate::search::replace::Replacement;
use wire::{Bytes, Request};

/// The hosts named in `~/.ssh/config` (and files it includes), in order,
/// leaving out patterns (`*`, `?`, `!`): those to offer for a new project.
pub fn ssh_config_hosts() -> Vec<String> {
    let Some(home) = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()) else { return Vec::new() };
    let ssh = home.join(".ssh");
    let mut found = Vec::new();
    read_ssh_config(&ssh.join("config"), &ssh, &mut found, 0);
    found
}

fn read_ssh_config(file: &Path, ssh_dir: &Path, found: &mut Vec<String>, depth: usize) {
    let Ok(text) = std::fs::read_to_string(file) else { return };
    for line in text.lines() {
        let line = line.trim();
        let (key, rest) = line.split_once(|c: char| c.is_whitespace() || c == '=').unwrap_or((line, ""));
        let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        if key.eq_ignore_ascii_case("host") {
            for name in rest.split_whitespace() {
                if !name.contains(['*', '?', '!']) && !found.iter().any(|f| f == name) {
                    found.push(name.to_owned());
                }
            }
        } else if key.eq_ignore_ascii_case("include") && depth < 4 {
            for inc in rest.split_whitespace().filter(|i| !i.contains(['*', '?'])) {
                // As ssh takes them: from the home folder, whole, or in ~/.ssh.
                let path = match inc.strip_prefix("~/") {
                    Some(r) => ssh_dir.parent().unwrap_or(ssh_dir).join(r),
                    None if Path::new(inc).is_absolute() => PathBuf::from(inc),
                    None => ssh_dir.join(inc),
                };
                read_ssh_config(&path, ssh_dir, found, depth + 1);
            }
        }
    }
}

/// How long a request about files may take.
const FILES_TIMEOUT: Duration = Duration::from_secs(60);
/// How long copying, moving or deleting whole folders may take.
const COPY_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How long a host gets to say how busy it is: it is asked again soon.
const UTILIZATION_TIMEOUT: Duration = Duration::from_secs(5);
/// The largest file sent to a host in one piece: a request is one frame.
const MAX_SENT: u64 = 24 << 20;

/// The computer a project's folder is on: this one, or a remote host. What
/// is asked of it is done there. Cheap to clone. A remote one is asked over
/// the connection its terminals made (or [`Machine::resolve_dir`] makes),
/// waiting while it is being made: call these off the GUI thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Machine {
    #[default]
    Local,
    Remote(RemoteHost),
}

/// `path` with `/` between its folders.
fn with_slashes(path: PathBuf) -> PathBuf {
    match path.to_string_lossy() {
        text if text.contains('\\') => text.replace('\\', "/").into(),
        _ => path,
    }
}

impl Machine {
    /// The host's name, for a remote one.
    pub fn host(&self) -> Option<&str> {
        match self {
            Machine::Local => None,
            Machine::Remote(h) => Some(h.name()),
        }
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, Machine::Remote(_))
    }

    pub(crate) fn remote(&self) -> Option<&RemoteHost> {
        match self {
            Machine::Local => None,
            Machine::Remote(h) => Some(h),
        }
    }

    /// `path`, made here from one of this computer's, as it writes it: with
    /// `/` for a host that runs no Windows, where Windows here put `\`.
    pub fn native(&self, path: PathBuf) -> PathBuf {
        match self {
            Machine::Remote(host) if cfg!(windows) && !host.is_windows() => with_slashes(path),
            _ => path,
        }
    }

    /// Each folder as read (see [`FolderRead`]).
    pub fn list_dirs(&self, dirs: Vec<PathBuf>) -> Vec<FolderRead> {
        match self {
            Machine::Local => dirs.into_iter().map(FolderRead::of).collect(),
            Machine::Remote(h) => match h.call(Request::ListDirs(dirs.clone()), FILES_TIMEOUT) {
                Ok(listed) => listed,
                Err(e) => dirs.into_iter().map(|d| FolderRead::failed(d, e.clone())).collect(),
            },
        }
    }

    pub fn metadata(&self, path: &Path) -> Result<FileMeta, FsError> {
        match self {
            Machine::Local => crate::files::metadata(path),
            Machine::Remote(h) => {
                h.call(Request::Metadata(path.into()), FILES_TIMEOUT).unwrap_or_else(|e| Err(FsError::Other(e)))
            }
        }
    }

    /// See [`crate::files::read_file`].
    pub fn read_file(&self, path: &Path, max: u64) -> Result<(FileMeta, Vec<u8>), FsError> {
        match self {
            Machine::Local => crate::files::read_file(path, max),
            Machine::Remote(h) => h
                .call::<Result<(FileMeta, Bytes), FsError>>(Request::ReadFile { path: path.into(), max }, FILES_TIMEOUT)
                .unwrap_or_else(|e| Err(FsError::Other(e)))
                .map(|(meta, bytes)| (meta, bytes.0)),
        }
    }

    pub fn write_file(&self, path: &Path, bytes: &[u8]) -> Result<FileMeta, FsError> {
        match self {
            Machine::Local => crate::files::write_file(path, bytes),
            Machine::Remote(h) => h
                .call(Request::WriteFile { path: path.into(), bytes: Bytes(bytes.to_vec()) }, FILES_TIMEOUT)
                .unwrap_or_else(|e| Err(FsError::Other(e))),
        }
    }

    /// See [`crate::files::create_file`].
    pub fn create_file(&self, path: &Path) -> Result<(), String> {
        match self {
            Machine::Local => crate::files::create_file(path),
            Machine::Remote(h) => h.call(Request::CreateFile(path.into()), FILES_TIMEOUT).and_then(|r| r),
        }
    }

    /// See [`crate::files::create_folder`].
    pub fn create_folder(&self, path: &Path) -> Result<(), String> {
        match self {
            Machine::Local => crate::files::create_folder(path),
            Machine::Remote(h) => h.call(Request::CreateFolder(path.into()), FILES_TIMEOUT).and_then(|r| r),
        }
    }

    /// See [`crate::files::moves::rename`].
    pub fn rename(&self, path: &Path, name: &str) -> Result<PathBuf, String> {
        match self {
            Machine::Local => crate::files::moves::rename(path, name),
            Machine::Remote(h) => {
                h.call(Request::Rename { path: path.into(), name: name.to_owned() }, FILES_TIMEOUT).and_then(|r| r)
            }
        }
    }

    /// Moves files and folders of this machine into its folder `into` (see
    /// [`crate::files::moves::move_all`]).
    pub fn move_all(&self, paths: &[PathBuf], into: &Path) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
        match self {
            Machine::Local => crate::files::moves::move_all(paths, into),
            Machine::Remote(h) => h
                .call(Request::MoveAll { paths: paths.to_vec(), into: into.into() }, COPY_TIMEOUT)
                .unwrap_or_else(|e| (Vec::new(), vec![e])),
        }
    }

    /// Copies files and folders of this machine into its folder `into` (see
    /// [`crate::files::moves::copy_all`]).
    pub fn copy_all(&self, paths: &[PathBuf], into: &Path) -> (Vec<PathBuf>, Vec<String>) {
        match self {
            Machine::Local => crate::files::moves::copy_all(paths, into),
            Machine::Remote(h) => h
                .call(Request::CopyAll { paths: paths.to_vec(), into: into.into() }, COPY_TIMEOUT)
                .unwrap_or_else(|e| (Vec::new(), vec![e])),
        }
    }

    /// Deletes a file, or a folder and all in it, for good.
    pub fn delete_for_good(&self, path: &Path) -> Result<(), String> {
        match self {
            Machine::Local => crate::files::delete_for_good(path).map_err(|e| e.to_string()),
            Machine::Remote(h) => h.call(Request::Delete(path.into()), COPY_TIMEOUT).and_then(|r| r),
        }
    }

    /// Copies files and folders of *this computer* (dropped from another
    /// app, say) into the machine's folder `into`: to a host, they are sent
    /// over the connection. Returns the copies, and why the others weren't made.
    pub fn copy_in(&self, files: &[PathBuf], into: &Path) -> (Vec<PathBuf>, Vec<String>) {
        let Machine::Remote(_) = self else { return crate::files::moves::copy_all(files, into) };
        let mut copies = Vec::new();
        let mut errors = Vec::new();
        for file in files {
            match self.send_over(file, into) {
                Ok(to) => copies.push(to),
                Err(e) => errors.push(e),
            }
        }
        (copies, errors)
    }

    /// [`Machine::copy_in`], and each file that was copied is then deleted
    /// here. Returns where each one went (`(from, to)`).
    pub fn move_in(&self, files: &[PathBuf], into: &Path) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
        let Machine::Remote(h) = self else { return crate::files::moves::move_all(files, into) };
        let mut moved = Vec::new();
        let mut errors = Vec::new();
        for file in files {
            let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
            match self.send_over(file, into) {
                Ok(to) => match crate::files::delete_for_good(file) {
                    Ok(()) => moved.push((file.clone(), to)),
                    Err(e) => errors.push(format!("{name} was copied to {}, but can't be deleted here: {e}", h.name())),
                },
                Err(e) => errors.push(e),
            }
        }
        (moved, errors)
    }

    /// Sends the file or folder `from` of this computer into the host's
    /// folder `into`, where nothing is replaced.
    fn send_over(&self, from: &Path, into: &Path) -> Result<PathBuf, String> {
        let name = from.file_name().ok_or_else(|| format!("{} can't go into a folder", from.display()))?;
        let shown = name.to_string_lossy().into_owned();
        let to = self.native(into.join(name));
        match self.metadata(&to) {
            Err(FsError::NotFound) => {}
            Ok(_) => return Err(format!("{shown} is already in {}", into.display())),
            Err(e) => return Err(format!("Can't copy {shown}: {e}")),
        }
        if let Err(e) = self.send_tree(from, &to) {
            // What was sent so far; nothing was there before.
            let _ = self.delete_for_good(&to);
            return Err(format!("Can't copy {shown}: {e}"));
        }
        Ok(to)
    }

    fn send_tree(&self, from: &Path, to: &Path) -> Result<(), String> {
        // A link is sent as what it points to.
        let meta = std::fs::metadata(from).map_err(|e| e.to_string())?;
        if meta.is_dir() {
            self.create_folder(to)?;
            for entry in std::fs::read_dir(from).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                self.send_tree(&entry.path(), &to.join(entry.file_name()))?;
            }
            return Ok(());
        }
        if meta.len() > MAX_SENT {
            let name = from.file_name().unwrap_or_default().to_string_lossy();
            return Err(format!("{name} is larger than {} MB (send it with scp)", MAX_SENT >> 20));
        }
        let bytes = std::fs::read(from).map_err(|e| e.to_string())?;
        self.write_file(to, &bytes).map(drop).map_err(|e| e.to_string())
    }

    /// Searches the files under `root` for `query` (see
    /// [`engine::run`]), passing what it finds to `emit` as it comes. It
    /// stops when `stop` is set or `emit` says no. An error when the
    /// search can't start: a pattern that can't be read, or a host that
    /// can't be asked.
    pub fn search(
        &self,
        root: &Path,
        query: &Query,
        stop: &AtomicBool,
        mut emit: impl FnMut(Event) -> bool,
    ) -> Result<(), String> {
        let host = match self {
            Machine::Local => {
                let matcher = Matcher::new(query)?;
                let filters = Filters::new(root, &query.include, &query.exclude)?;
                engine::run(root, query, &matcher, filters, stop, emit);
                return Ok(());
            }
            Machine::Remote(host) => host,
        };
        // Dropping the writer closes the channel, which stops the search there.
        let ((), reader, _writer) =
            host.open_stream(|channel| Request::Search { channel, root: root.into(), query: query.clone() })?;
        // Not waited for longer than this, so that being stopped is seen.
        let _ = reader.set_read_timeout(Some(Duration::from_millis(200)));
        let mut reader = std::io::BufReader::new(reader);
        let mut line = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            match reader.read_until(b'\n', &mut line) {
                // The host closed it: the search is over (or it was lost).
                Ok(0) => break,
                Ok(_) if line.ends_with(b"\n") => {
                    let event = serde_json::from_slice::<Event>(&line);
                    line.clear();
                    let Ok(event) = event else { break };
                    if !emit(event) {
                        break;
                    }
                }
                // Cut short by the channel ending.
                Ok(_) => break,
                // More of the line comes: what was read of it is kept.
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => return Err(format!("the search on {} stopped: {e}", host.name())),
            }
        }
        Ok(())
    }

    /// The lines around a match (see [`engine::read_context`]).
    pub fn search_context(
        &self,
        path: &Path,
        query: &Query,
        line: usize,
        column: usize,
        around: usize,
    ) -> Result<Context, String> {
        match self {
            Machine::Local => engine::read_context(path, &Matcher::new(query)?, line, column, around),
            Machine::Remote(h) => {
                let request = Request::SearchContext { path: path.into(), query: query.clone(), line, column, around };
                h.call(request, FILES_TIMEOUT).and_then(|r| r)
            }
        }
    }

    /// Replaces matches of `query` in the file at `path` (see
    /// [`crate::search::replace::replace_in_file`]).
    pub fn replace_in_file(
        &self,
        path: &Path,
        query: &Query,
        with: &Replacement,
        replace: &[Range<usize>],
        keep: &[Range<usize>],
    ) -> Result<Vec<Hit>, String> {
        match self {
            Machine::Local => crate::search::replace::replace_in_file(path, &Matcher::new(query)?, with, replace, keep),
            Machine::Remote(h) => {
                let request = Request::ReplaceInFile {
                    path: path.into(),
                    query: query.clone(),
                    with: with.clone(),
                    replace: replace.to_vec(),
                    keep: keep.to_vec(),
                };
                h.call(request, FILES_TIMEOUT).and_then(|r| r)
            }
        }
    }

    /// See [`crate::files::resolve_dir`]. Connecting to a host that can't
    /// be reached fails with why.
    pub fn resolve_dir(&self, path: &Path) -> Result<PathBuf, String> {
        match self {
            Machine::Local => crate::files::resolve_dir(path),
            Machine::Remote(h) => {
                // Asked for on purpose: worth trying again at once, and SSH
                // may ask what it needs.
                h.let_ask_again();
                h.conn(true)?;
                h.call(Request::ResolveDir(path.into()), FILES_TIMEOUT).and_then(|r| r)
            }
        }
    }

    /// See [`crate::files::browse`]. Connects first, as
    /// [`Machine::resolve_dir`] does.
    pub fn browse(&self, path: &Path) -> Result<FolderList, String> {
        match self {
            Machine::Local => crate::files::browse(path),
            Machine::Remote(h) => {
                h.let_ask_again();
                h.conn(true)?;
                h.call(Request::Browse(path.into()), FILES_TIMEOUT).and_then(|r| r)
            }
        }
    }

    /// See [`crate::files::complete_dir`].
    pub fn complete_dir(&self, partial: &str, limit: usize) -> Vec<String> {
        match self {
            Machine::Local => crate::files::complete_dir(partial, limit),
            Machine::Remote(h) => {
                h.call(Request::CompleteDir { partial: partial.to_owned(), limit }, FILES_TIMEOUT).unwrap_or_default()
            }
        }
    }

    /// Which of `paths` are folders, or `None` when that can't be told now
    /// (a host that isn't connected is not asked: a folder there doesn't
    /// count as gone just because the connection is).
    pub fn are_dirs(&self, paths: &[PathBuf]) -> Option<Vec<bool>> {
        match self {
            Machine::Local => Some(crate::files::are_dirs(paths)),
            Machine::Remote(h) => h.call_if_up(Request::AreDirs(paths.to_vec()), FILES_TIMEOUT),
        }
    }

    /// How busy the computer is: what its processors did since this was
    /// last asked, and its memory (see [`crate::resources::utilization`]). `None`
    /// when that can't be told: a host that isn't connected is not asked.
    /// It takes a moment the first time.
    pub fn utilization(&self) -> Option<crate::Utilization> {
        match self {
            Machine::Local => crate::resources::utilization(),
            Machine::Remote(h) => {
                h.call_if_up::<Option<crate::Utilization>>(Request::Utilization, UTILIZATION_TIMEOUT).flatten()
            }
        }
    }

    /// The working tree holding `dir` (see [`Repo::discover`]), whose
    /// methods run git on this machine; `None` outside a repository, or
    /// when the host can't be asked.
    pub fn repo_of(&self, dir: &Path) -> Option<crate::git::Repo> {
        match self {
            Machine::Local => crate::git::Repo::discover(dir),
            Machine::Remote(_) => self.git_status(dir).map(|s| s.repo),
        }
    }

    /// Where `dir` stands in git (see [`Status::of`]); `None` outside a
    /// repository, or when the host can't be asked.
    pub fn git_status(&self, dir: &Path) -> Option<Status> {
        match self {
            Machine::Local => Status::of(dir),
            Machine::Remote(h) => {
                let mut status: Status =
                    h.call::<Option<Status>>(Request::GitStatus(dir.into()), FILES_TIMEOUT).ok()??;
                status.repo.machine = self.clone();
                Some(status)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_config_hosts_leave_out_patterns_and_follow_includes() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir(&ssh).unwrap();
        std::fs::write(ssh.join("config"), "Host *\n  User me\nHost droplet web-1\nInclude extra\nhost=db !bad\n")
            .unwrap();
        std::fs::write(ssh.join("extra"), "Host  staging\n  HostName 10.0.0.2\nHost droplet\n").unwrap();
        let mut found = Vec::new();
        read_ssh_config(&ssh.join("config"), &ssh, &mut found, 0);
        assert_eq!(found, ["droplet", "web-1", "staging", "db"]);
    }
}
