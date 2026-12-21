//! A client for language servers, for an editor of Terminal Rooster's own:
//! it starts the servers Terminal Rooster installed (see [`super`]), keeps
//! them told of the files open and their text, asks them where something is
//! defined, what refers to it (in all files, or where else its own file names
//! it), what it is, how to rename it and how to format a file, and takes the
//! problems they find.
//!
//! A [`Hub`] holds every server that runs, one for each project (see
//! [`setup`]). It lives on the thread of whoever uses it and never waits:
//! messages from servers arrive on [`Hub::incoming`], and each one is handed
//! back to [`Hub::handle`], which says what came of it ([`Event`]).

mod completion;
mod server;
mod setup;
mod text;
mod uri;
mod wire;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub use self::completion::Completion;
use self::server::{Pending, Server, State};
pub use self::setup::{Root, Target, target};
pub use self::text::{Encoding, Pos, Range, TextEdit, apply_edits};
pub use self::uri::key as path_key;
use super::Package;

/// How long a server no open file needs is kept: starting one again takes
/// a while, and files of a project are opened and closed in turn.
const LINGER: Duration = Duration::from_secs(5 * 60);
/// How long a server asked to end gets before it is ended.
const STOP_WAIT: Duration = Duration::from_secs(3);
/// How long a server must have had nothing to do before it is taken to
/// know its whole project: some load it in several goes.
const SETTLE: Duration = Duration::from_millis(1500);
/// How often a server that ends by itself is started again for a folder.
const MAX_STARTS: u32 = 3;

/// A running server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ServerId(u32);

/// Something asked of a server ([`Hub::request`]); its answer names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RequestId(u64);

#[cfg(all(test, feature = "code-map"))]
impl RequestId {
    /// For tests elsewhere: any id.
    pub(crate) fn of(n: u64) -> RequestId {
        RequestId(n)
    }
}

/// A message from a server, or word that it ended: for [`Hub::handle`].
#[derive(Clone, Debug)]
pub struct Incoming {
    server: ServerId,
    what: Received,
}

#[derive(Clone, Debug)]
enum Received {
    Message(Value),
    Closed,
}

/// A place in an open file: a line, and a byte of it, both from 0.
pub type At = (usize, usize);

/// What can be asked of a file's server.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Suggestions at the caret. A trigger character is sent only when
    /// the server registered it; ordinary typing and manual requests invoke completion.
    Completion { at: At, typed: Option<char> },
    /// Where what is at a place is defined.
    Definition(At),
    /// What refers to what is at a place: its usages, where it is declared
    /// among them.
    References(At),
    /// Where else in the same file what is at a place is named.
    Occurrences(At),
    /// What is at a place: its type, its documentation.
    Hover(At),
    /// Whether what is at a place can be renamed, and what it is called.
    PrepareRename(At),
    /// What is at a place, renamed.
    Rename(At, String),
    /// The file, formatted, indented by `tab_size` columns with spaces or
    /// tabs.
    Format { tab_size: u32, spaces: bool },
}

/// The kind of a [`Request`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Completion,
    Definition,
    References,
    Occurrences,
    Hover,
    PrepareRename,
    Rename,
    Format,
}

impl Request {
    pub fn kind(&self) -> Kind {
        match self {
            Request::Completion { .. } => Kind::Completion,
            Request::Definition(_) => Kind::Definition,
            Request::References(_) => Kind::References,
            Request::Occurrences(_) => Kind::Occurrences,
            Request::Hover(_) => Kind::Hover,
            Request::PrepareRename(_) => Kind::PrepareRename,
            Request::Rename(..) => Kind::Rename,
            Request::Format { .. } => Kind::Format,
        }
    }
}

/// Part of some file, as a server counts ([`Encoding::column`] makes a
/// byte of a character, given the line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub path: PathBuf,
    pub range: Range,
    pub encoding: Encoding,
}

/// What can be renamed at a place in an open file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameAt {
    pub start: At,
    pub end: At,
    /// What it is called now.
    pub name: String,
}

/// A place in an open file where something is named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Occurrence {
    pub start: At,
    pub end: At,
    /// It is written to there, as its server sees it: given a new value.
    pub write: bool,
}

/// The changes to one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEdits {
    pub path: PathBuf,
    pub edits: Vec<TextEdit>,
}

/// Changes to files, as a rename makes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceEdit {
    pub files: Vec<FileEdits>,
    /// How the edits count characters ([`apply_edits`] takes it).
    pub encoding: Encoding,
    /// The server also wants files made, renamed or deleted, which isn't
    /// done.
    pub more: bool,
}

/// A server's answer to a [`Request`].
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Completion(Vec<Completion>, Encoding),
    Definition(Vec<Location>),
    /// File by file, down each file; each place once.
    References(Vec<Location>),
    /// Down the file; each place once.
    Occurrences(Vec<Occurrence>),
    /// As Markdown; `None` when there is nothing to say.
    Hover(Option<String>),
    /// `None`: nothing there can be renamed.
    PrepareRename(Option<RenameAt>),
    Rename(WorkspaceEdit),
    Format(Vec<TextEdit>, Encoding),
}

/// How bad something a server found is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

/// Something a server found in an open file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub start: At,
    pub end: At,
    pub severity: Severity,
    pub message: String,
    /// Who says so (`rustc`, `clippy`), and its name for it (`E0308`).
    pub source: Option<String>,
    pub code: Option<String>,
}

/// Why a server isn't asked something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// No language server knows this kind of file, or the file isn't open.
    NotServed,
    NotInstalled(Package),
    Starting(&'static str),
    Stopped(&'static str),
    /// The server can't do it.
    Unsupported(&'static str),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::NotServed => f.write_str("No language server for this file"),
            Refused::NotInstalled(p) => write!(f, "{} support isn't installed", p.name()),
            Refused::Starting(name) => write!(f, "{name} is starting"),
            Refused::Stopped(name) => write!(f, "{name} stopped"),
            Refused::Unsupported(name) => write!(f, "{name} can't do that"),
        }
    }
}

/// What became of a file on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    Created,
    Written,
    Deleted,
}

impl FileChange {
    /// The protocol's number for it.
    fn code(self) -> u8 {
        match self {
            FileChange::Created => 1,
            FileChange::Written => 2,
            FileChange::Deleted => 3,
        }
    }
}

/// Where language support for a file stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// No language server knows this kind of file.
    None,
    NotInstalled(Package),
    Starting(&'static str),
    Ready(&'static str),
    /// Ready, and busy with something it names ("Indexing").
    Busy(&'static str, String),
    Stopped(&'static str),
}

/// What came of a message from a server.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Answered {
        id: RequestId,
        answer: Result<Answer, String>,
    },
    /// What a server now finds in an open file: all of it.
    Diagnostics {
        path: PathBuf,
        items: Vec<Diagnostic>,
    },
    /// Where a server stands changed ([`Hub::status`] says how).
    Changed,
    /// A server ended by itself.
    Stopped {
        server: &'static str,
        root: PathBuf,
    },
    /// Something a server has to say to the user.
    Said {
        server: &'static str,
        message: String,
        error: bool,
    },
}

/// Which server a file is with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum With {
    Server(ServerId),
    /// Its server isn't installed.
    NotInstalled,
    /// It is outside any project, and no server of its kind runs.
    NoProject,
    /// Its server kept ending by itself, or didn't start.
    Failed,
}

/// A file open in an editor, or looked into.
struct Doc {
    path: PathBuf,
    uri: String,
    target: Target,
    /// An editor has it open: what is wrong in it is worth knowing.
    edited: bool,
    /// How many look into it ([`Hub::look_into`]).
    lookers: usize,
    /// An editor has changed it since: it is not what they look into.
    other_text: bool,
    version: i32,
    text: String,
    with: With,
    /// Contextual suggestions such as Tailwind classes in a JSX file.
    secondary: Option<(Target, With)>,
    /// What its server finds in it, by kind (the identifier it is asked
    /// by; "" for what it sends unasked), as the server counts.
    found: BTreeMap<String, Vec<(Range, Diagnostic)>>,
    /// The server's name for its last answer of each kind it is asked for:
    /// given back when asking again, so it can say that nothing changed.
    answers: BTreeMap<String, String>,
    /// What was last said to be found in it ([`Event::Diagnostics`]).
    told: Vec<Diagnostic>,
}

/// How to run each installed server, by name.
type Installed = fn() -> BTreeMap<&'static str, super::Server>;

impl Doc {
    fn served_by(&self, id: ServerId) -> bool {
        self.with == With::Server(id) || self.secondary.as_ref().is_some_and(|(_, with)| *with == With::Server(id))
    }
}

/// Every language server that runs, and the files open in them.
pub struct Hub {
    incoming: (async_channel::Sender<Incoming>, async_channel::Receiver<Incoming>),
    servers: Vec<Server>,
    docs: HashMap<String, Doc>,
    next_server: u32,
    next_request: u64,
    installed: Installed,
    /// How often something was installed, or removed, since the start.
    installs: u64,
    /// How often a server ended by itself, by name and folder.
    ended: HashMap<(&'static str, String), u32>,
}

/// Which servers are for a file, and how they are run here, as the disk says
/// (see [`Hub::look_up`]).
#[derive(Clone, Debug)]
pub struct LookedUp {
    primary: Option<Target>,
    secondary: Option<Target>,
    /// How to run each, if it is installed.
    runs: Vec<(Target, super::Server)>,
    /// Those a running server serves already: not looked for.
    served: Vec<Target>,
    /// How often something was installed before it was looked up.
    installs: u64,
}

impl LookedUp {
    /// `running`: the servers that run, by name and folder.
    fn of(installed: Installed, path: &Path, running: &[(&'static str, String)], installs: u64) -> LookedUp {
        let primary = setup::target(path);
        let secondary = setup::tailwind(path, primary.as_ref());
        let (served, rest): (Vec<&Target>, Vec<&Target>) = primary
            .iter()
            .chain(&secondary)
            .partition(|t| matches!(&t.root, Root::Dir(root) if running.contains(&(t.server, uri::key(root)))));
        let runs = rest.into_iter().filter_map(|t| Some((t.clone(), how_to_run(installed, t)?))).collect();
        let served = served.into_iter().cloned().collect();
        LookedUp { primary, secondary, runs, served, installs }
    }
}

/// How the server of `target` is run in its project; `None` when it isn't installed.
fn how_to_run(installed: Installed, target: &Target) -> Option<super::Server> {
    let Root::Dir(root) = &target.root else { return None };
    let mut how = installed().remove(target.server)?;
    if target.package == Package::OCaml && !how.cmd.iter().any(|arg| arg == "--root") {
        if root.join("_opam").join("bin").join(format!("ocamllsp{}", std::env::consts::EXE_SUFFIX)).is_file() {
            how.cmd.truncate(1);
            how.cmd.extend(["exec", "--", "ocamllsp"].map(String::from));
        } else if !how.cmd.iter().any(|arg| arg == "--switch") {
            return None;
        }
    }
    if target.package == Package::Python {
        let python = if cfg!(windows) { "Scripts/python.exe" } else { "bin/python" };
        if let Some(venv) = [".venv", "venv"].iter().map(|dir| root.join(dir).join(python)).find(|p| p.is_file()) {
            how.settings.get_or_insert_with(|| json!({}))["python"]["pythonPath"] = json!(venv);
        }
    }
    Some(how)
}

impl Default for Hub {
    fn default() -> Self {
        Hub::new()
    }
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let servers: Vec<_> = self.servers.iter().map(|s| (s.name, &s.root, s.state)).collect();
        f.debug_struct("Hub").field("servers", &servers).field("files", &self.docs.len()).finish()
    }
}

impl Hub {
    pub fn new() -> Hub {
        Hub::with(super::servers)
    }

    /// A hub that finds no server installed, and so starts none: for the
    /// tests of what holds one.
    pub fn idle() -> Hub {
        Hub::with(BTreeMap::new)
    }

    fn with(installed: Installed) -> Hub {
        Hub {
            incoming: async_channel::unbounded(),
            servers: Vec::new(),
            docs: HashMap::new(),
            next_server: 0,
            next_request: 0,
            installed,
            installs: 0,
            ended: HashMap::new(),
        }
    }

    /// Where the servers' messages arrive, each to be handed to
    /// [`Hub::handle`].
    pub fn incoming(&self) -> async_channel::Receiver<Incoming> {
        self.incoming.1.clone()
    }

    /// Whether any server runs.
    pub fn is_running(&self) -> bool {
        !self.servers.is_empty()
    }

    fn server(&self, id: ServerId) -> Option<&Server> {
        self.servers.iter().find(|s| s.id == id)
    }

    /// Where language support for file `path` stands.
    pub fn status(&self, path: &Path) -> Status {
        let Some(doc) = self.docs.get(&uri::key(path)) else { return Status::None };
        let name = doc.target.server;
        match doc.with {
            With::NotInstalled => Status::NotInstalled(doc.target.package),
            With::NoProject => Status::None,
            With::Failed => Status::Stopped(name),
            With::Server(id) => match self.server(id) {
                None => Status::Stopped(name),
                Some(server) => match (server.state, server.busy_with()) {
                    (State::Starting, _) => Status::Starting(name),
                    (State::Stopping(_), _) => Status::Stopped(name),
                    (State::Ready, Some(what)) => Status::Busy(name, what.to_owned()),
                    (State::Ready, None) => Status::Ready(name),
                },
            },
        }
    }

    /// The package that would serve file `path`, when it is open and that
    /// isn't installed.
    pub fn missing(&self, path: &Path) -> Option<Package> {
        match self.status(path) {
            Status::NotInstalled(package) => Some(package),
            _ => self
                .docs
                .get(&uri::key(path))?
                .secondary
                .as_ref()
                .and_then(|(target, with)| (*with == With::NotInstalled).then_some(target.package)),
        }
    }

    /// A file is open in an editor, with this text: its server is started
    /// if none runs for its project, and told of it. For a file open
    /// already this is [`Hub::change`].
    /// Looks on the disk for what [`Hub::open_found`] needs to know.
    pub fn open(&mut self, path: &Path, text: String) {
        let found = self.look_up()(path);
        self.open_found(path, text, &found);
    }

    /// Looks for the servers of a file, for [`Hub::open_found`]. It goes
    /// through the folders programs are in, which waits for the disk: call
    /// what this returns on a thread.
    pub fn look_up(&self) -> impl FnOnce(&Path) -> LookedUp + Send + 'static {
        let (installed, installs, running) = (self.installed, self.installs, self.running());
        move |path| LookedUp::of(installed, path, &running, installs)
    }

    /// The servers that run, by name and folder.
    fn running(&self) -> Vec<(&'static str, String)> {
        let runs = self.servers.iter().filter(|s| !matches!(s.state, State::Stopping(_)));
        runs.map(|s| (s.name, uri::key(&s.root))).collect()
    }

    /// Whether what was looked up still holds: nothing was installed since,
    /// and the servers that ran still do. If not, look again.
    pub fn is_current(&self, found: &LookedUp) -> bool {
        let running = self.running();
        let runs = |t: &Target| matches!(&t.root, Root::Dir(root) if running.contains(&(t.server, uri::key(root))));
        found.installs == self.installs && found.served.iter().all(runs)
    }

    /// [`Hub::open`] for a file whose servers were looked up.
    pub fn open_found(&mut self, path: &Path, text: String, found: &LookedUp) {
        let key = uri::key(path);
        let looked_into = self.docs.get(&key).map(|d| (d.edited, d.lookers, same_lines(&d.text, &text)));
        match looked_into {
            None => self.add(path, text, Some(found)),
            Some((true, ..)) => self.change(path, text),
            // Nobody wanted to know what is wrong in it until now: opened
            // anew, its server says that again, and one for suggestions is
            // found too.
            Some((false, lookers, same)) => {
                self.forget(path);
                self.add(path, text, Some(found));
                if let Some(doc) = self.docs.get_mut(&key) {
                    doc.lookers = lookers;
                    doc.other_text = !same;
                }
            }
        }
    }

    /// Opens a file no editor has, to ask about what is in it: its server
    /// is started if none runs for its project. Nothing is said of what is
    /// wrong in it. Returns whether it can be asked about: not when an
    /// editor has it open with another text. If it can, [`Hub::leave`] it
    /// after: several may look into one file.
    pub fn look_into(&mut self, path: &Path, text: &str) -> bool {
        let key = uri::key(path);
        match self.docs.get(&key) {
            Some(doc) if doc.edited && !same_lines(&doc.text, text) => return false,
            Some(doc) if doc.edited => {}
            Some(_) => self.set_text(path, text.to_owned()),
            None => self.add(path, text.to_owned(), None),
        }
        let Some(doc) = self.docs.get_mut(&key) else { return false };
        doc.lookers += 1;
        doc.other_text = false;
        true
    }

    /// Whether a file that is looked into still has the text it was looked
    /// into with, as far as its server knows: places in it mean the same.
    pub fn still_as_looked_into(&self, path: &Path) -> bool {
        self.docs.get(&uri::key(path)).is_some_and(|d| d.lookers > 0 && !d.other_text)
    }

    /// Whether an editor has a file open.
    pub fn is_edited(&self, path: &Path) -> bool {
        self.docs.get(&uri::key(path)).is_some_and(|d| d.edited)
    }

    /// One less looks into a file. It stays open while others do, or an
    /// editor has it.
    pub fn leave(&mut self, path: &Path) {
        let Some(doc) = self.docs.get_mut(&uri::key(path)) else { return };
        doc.lookers = doc.lookers.saturating_sub(1);
        if doc.lookers == 0 && !doc.edited {
            self.forget(path);
        }
    }

    /// `found`: for a file open in an editor, its servers.
    fn add(&mut self, path: &Path, text: String, found: Option<&LookedUp>) {
        let key = uri::key(path);
        let (primary, mut secondary) = match found {
            Some(found) => (found.primary.clone(), found.secondary.clone()),
            None => (setup::target(path), None),
        };
        let edited = found.is_some();
        let Some(target) = primary.or_else(|| secondary.take()) else { return };
        let with = self.attach(&target, found);
        let secondary = secondary.map(|t| {
            let with = self.attach(&t, found);
            (t, with)
        });
        let doc = Doc {
            path: path.to_path_buf(),
            uri: uri::from_path(path),
            target,
            edited,
            lookers: 0,
            other_text: false,
            version: 1,
            text,
            with,
            secondary,
            found: BTreeMap::new(),
            answers: BTreeMap::new(),
            told: Vec::new(),
        };
        for server in self.servers.iter_mut().filter(|s| doc.served_by(s.id)) {
            server.idle_since = None;
            if server.state == State::Ready {
                did_open(server, &key, &doc);
            }
        }
        self.docs.insert(key, doc);
    }

    /// The text of a file open in an editor changed there.
    pub fn change(&mut self, path: &Path, text: String) {
        if let Some(doc) = self.docs.get_mut(&uri::key(path)) {
            doc.other_text |= doc.lookers > 0 && !same_lines(&doc.text, &text);
        }
        self.set_text(path, text);
    }

    fn set_text(&mut self, path: &Path, text: String) {
        let key = uri::key(path);
        let Some(doc) = self.docs.get_mut(&key) else { return };
        if doc.text == text {
            return;
        }
        doc.version += 1;
        doc.text = text;
        for server in self.servers.iter_mut().filter(|s| doc.served_by(s.id) && s.state == State::Ready) {
            let params = json!({
                "textDocument": { "uri": doc.uri, "version": doc.version },
                "contentChanges": [{ "text": doc.text }],
            });
            server.notify("textDocument/didChange", params);
            if doc.with == With::Server(server.id) {
                pull(server, &key, doc);
            }
        }
    }

    /// An open file was written to disk as its text is.
    pub fn saved(&mut self, path: &Path) {
        let Some(doc) = self.docs.get(&uri::key(path)) else { return };
        for server in self.servers.iter().filter(|s| doc.served_by(s.id) && s.state == State::Ready) {
            // Only a server that said it wants to know.
            let save = server.capabilities.pointer("/textDocumentSync/save");
            if save.is_some_and(|save| !save.is_null() && save.as_bool() != Some(false)) {
                server.notify("textDocument/didSave", json!({ "textDocument": { "uri": doc.uri } }));
            }
        }
    }

    /// A file is no longer open in any editor.
    pub fn close(&mut self, path: &Path) {
        let Some(doc) = self.docs.get_mut(&uri::key(path)) else { return };
        doc.edited = false;
        if doc.lookers == 0 {
            self.forget(path);
        }
    }

    fn forget(&mut self, path: &Path) {
        let Some(doc) = self.docs.remove(&uri::key(path)) else { return };
        for server in self.servers.iter_mut().filter(|s| doc.served_by(s.id)) {
            if server.state == State::Ready {
                server.notify("textDocument/didClose", json!({ "textDocument": { "uri": doc.uri } }));
            }
            if !self.docs.values().any(|d| d.served_by(server.id)) {
                server.idle_since = Some(Instant::now());
            }
        }
    }

    /// Whether the server of open file `path` has loaded its project, so
    /// its answers are of all of it: it has had nothing to do for a while.
    pub fn settled(&self, path: &Path) -> bool {
        let Some(With::Server(id)) = self.docs.get(&uri::key(path)).map(|d| d.with) else { return false };
        self.server(id).is_some_and(|s| s.quiet_for().is_some_and(|quiet| quiet >= SETTLE))
    }

    /// Files were written, made or deleted by someone else: the servers of
    /// their projects hear, and are not [`Hub::settled`] until they had time
    /// to read them.
    pub fn changed_on_disk(&mut self, changes: &[(PathBuf, FileChange)]) {
        for server in self.servers.iter_mut().filter(|s| s.state == State::Ready) {
            let root = uri::key(&server.root);
            let inside: Vec<Value> = changes
                .iter()
                .filter(|(path, _)| uri::is_within(&uri::key(path), &root))
                .map(|(path, change)| json!({ "uri": uri::from_path(path), "type": change.code() }))
                .collect();
            if !inside.is_empty() {
                server.quiet_since = Instant::now();
                server.notify("workspace/didChangeWatchedFiles", json!({ "changes": inside }));
            }
        }
    }

    /// Whether this server completes after this punctuation (for example ':' in Rust).
    pub fn completion_trigger(&self, path: &Path, typed: char) -> bool {
        let Some(doc) = self.docs.get(&uri::key(path)) else { return false };
        self.servers.iter().any(|s| doc.served_by(s.id) && completion::is_trigger(&s.capabilities, typed))
    }

    /// Asks the server of open file `path` for something. Its answer comes
    /// as an [`Event::Answered`] with the id returned.
    pub fn request(&mut self, path: &Path, request: Request) -> Result<RequestId, Refused> {
        self.request_from(path, request, false)
    }

    /// Ask for framework-specific completions alongside the file's own language (Tailwind in HTML, for example).
    pub fn secondary_completion(&mut self, path: &Path, at: At, typed: Option<char>) -> Result<RequestId, Refused> {
        self.request_from(path, Request::Completion { at, typed }, true)
    }

    fn request_from(&mut self, path: &Path, request: Request, secondary: bool) -> Result<RequestId, Refused> {
        let key = uri::key(path);
        let doc = self.docs.get(&key).ok_or(Refused::NotServed)?;
        let (target, with) = if secondary {
            let (t, w) = doc.secondary.as_ref().ok_or(Refused::NotServed)?;
            (t, *w)
        } else {
            (&doc.target, doc.with)
        };
        let name = target.server;
        let id = match with {
            With::Server(id) => id,
            With::NotInstalled => return Err(Refused::NotInstalled(target.package)),
            With::NoProject => return Err(Refused::NotServed),
            With::Failed => return Err(Refused::Stopped(name)),
        };
        let server = self.servers.iter_mut().find(|s| s.id == id).ok_or(Refused::Stopped(name))?;
        match server.state {
            State::Starting => return Err(Refused::Starting(name)),
            State::Stopping(_) => return Err(Refused::Stopped(name)),
            State::Ready => {}
        }
        let place = |at: At| {
            let line = doc.text.split('\n').nth(at.0).unwrap_or_default();
            let line = line.strip_suffix('\r').unwrap_or(line);
            json!({ "line": at.0, "character": server.encoding.character(line, at.1) })
        };
        let file = json!({ "uri": doc.uri });
        let (method, capability, params) = match &request {
            Request::Completion { at, typed } => {
                let context = match typed.filter(|&c| completion::is_trigger(&server.capabilities, c)) {
                    Some(c) => json!({ "triggerKind": 2, "triggerCharacter": c }),
                    None => json!({ "triggerKind": 1 }),
                };
                (
                    "textDocument/completion",
                    "completionProvider",
                    json!({ "textDocument": file, "position": place(*at), "context": context }),
                )
            }
            Request::Definition(at) => (
                "textDocument/definition",
                "definitionProvider",
                json!({ "textDocument": file, "position": place(*at) }),
            ),
            Request::References(at) => (
                "textDocument/references",
                "referencesProvider",
                json!({
                    "textDocument": file,
                    "position": place(*at),
                    "context": { "includeDeclaration": true },
                }),
            ),
            Request::Occurrences(at) => (
                "textDocument/documentHighlight",
                "documentHighlightProvider",
                json!({ "textDocument": file, "position": place(*at) }),
            ),
            Request::Hover(at) => {
                ("textDocument/hover", "hoverProvider", json!({ "textDocument": file, "position": place(*at) }))
            }
            Request::PrepareRename(at) => {
                // Only a server that says it can tell is asked.
                let can = server.capabilities.get("renameProvider").and_then(|r| r.get("prepareProvider"));
                if can.and_then(Value::as_bool) != Some(true) {
                    return Err(Refused::Unsupported(name));
                }
                (
                    "textDocument/prepareRename",
                    "renameProvider",
                    json!({ "textDocument": file, "position": place(*at) }),
                )
            }
            Request::Rename(at, new_name) => (
                "textDocument/rename",
                "renameProvider",
                json!({ "textDocument": file, "position": place(*at), "newName": new_name }),
            ),
            Request::Format { tab_size, spaces } => (
                "textDocument/formatting",
                "documentFormattingProvider",
                json!({ "textDocument": file, "options": { "tabSize": tab_size, "insertSpaces": spaces } }),
            ),
        };
        if !server.can(capability) {
            return Err(Refused::Unsupported(name));
        }
        self.next_request += 1;
        let id = RequestId(self.next_request);
        server.request(method, params, Pending::Asked { id, kind: request.kind(), doc: key });
        Ok(id)
    }

    /// The server a file with `target` is with: the one that runs for its
    /// project, or one started now, as `found` says if it was looked up.
    fn attach(&mut self, target: &Target, found: Option<&LookedUp>) -> With {
        let running = |s: &&Server| s.name == target.server && !matches!(s.state, State::Stopping(_));
        let root = match &target.root {
            Root::Running => {
                return self.servers.iter().rev().find(running).map_or(With::NoProject, |s| With::Server(s.id));
            }
            Root::Dir(root) => root,
        };
        let root_key = uri::key(root);
        if let Some(server) = self.servers.iter().filter(running).find(|s| uri::key(&s.root) == root_key) {
            return With::Server(server.id);
        }
        if self.ended.get(&(target.server, root_key)).is_some_and(|n| *n >= MAX_STARTS) {
            return With::Failed;
        }
        let how = match found {
            Some(found) => found.runs.iter().find(|(t, _)| t == target).map(|(_, how)| how.clone()),
            None => how_to_run(self.installed, target),
        };
        let Some(how) = how else { return With::NotInstalled };
        self.next_server += 1;
        let id = ServerId(self.next_server);
        let server = Server::spawn(id, target.server, root, &how, self.incoming.0.clone());
        self.started(server, how.settings.as_ref());
        With::Server(id)
    }

    /// A server's process runs: it is asked how it works, and kept.
    fn started(&mut self, mut server: Server, settings: Option<&Value>) {
        server.settings = setup::settings(server.name, settings);
        let root = uri::from_path(&server.root);
        let folder = server.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "Terminal Rooster", "version": env!("CARGO_PKG_VERSION") },
            "rootUri": root,
            "rootPath": server.root.display().to_string(),
            "workspaceFolders": [{ "uri": root, "name": folder }],
            "capabilities": capabilities(),
            "initializationOptions": setup::init_options(server.name, settings),
        });
        server.request("initialize", params, Pending::Initialize);
        tracing::info!(server = server.name, "started a language server");
        self.servers.push(server);
    }

    /// Servers were installed (or removed): files whose server wasn't
    /// there get one now.
    pub fn installed_changed(&mut self) {
        self.installs += 1;
        let mut waiting = Vec::new();
        for (key, doc) in &self.docs {
            if doc.with == With::NotInstalled {
                waiting.push((key.clone(), doc.target.clone(), false));
            }
            if let Some((target, With::NotInstalled)) = &doc.secondary {
                waiting.push((key.clone(), target.clone(), true));
            }
        }
        for (key, target, secondary) in waiting {
            let with = self.attach(&target, None);
            if let Some(doc) = self.docs.get_mut(&key) {
                if secondary {
                    doc.secondary = Some((target, with));
                } else {
                    doc.with = with;
                }
            }
            self.open_in_ready(&key, with);
        }
    }

    /// Tells the server of the file with `key` of it, if it is ready to
    /// hear: one still starting is told when it is.
    fn open_in_ready(&mut self, key: &str, with: With) {
        let Some(doc) = self.docs.get(key) else { return };
        let With::Server(id) = with else { return };
        if let Some(server) = self.servers.iter_mut().find(|s| s.id == id) {
            server.idle_since = None;
            if server.state == State::Ready {
                did_open(server, key, doc);
            }
        }
    }

    /// To call now and then: servers no file has needed for a while are
    /// asked to end, and those that don't are ended.
    pub fn tick(&mut self) {
        let now = Instant::now();
        for server in &mut self.servers {
            if server.idle_since.is_some_and(|since| now.duration_since(since) > LINGER) {
                server.stop();
            }
        }
        self.servers.retain(|s| !matches!(s.state, State::Stopping(since) if now.duration_since(since) > STOP_WAIT));
    }

    /// Ends the servers whose projects are in `folder`, which is to be
    /// deleted: Windows deletes no folder a process works in. Returns their
    /// processes, to wait for. Files still open there have no server then.
    pub fn end_in(&mut self, folder: &Path) -> Vec<u32> {
        let folder = uri::key(folder);
        let mut ended = Vec::new();
        let mut gone = Vec::new();
        self.servers.retain_mut(|server| {
            let inside = uri::is_within(&uri::key(&server.root), &folder);
            if inside {
                server.stop();
                server.exit();
                ended.extend(server.end());
                gone.push(server.id);
            }
            !inside
        });
        for doc in self.docs.values_mut().filter(|d| gone.iter().any(|id| d.served_by(*id))) {
            doc.with = With::Failed;
            doc.found.clear();
            doc.answers.clear();
        }
        ended
    }

    /// Ends every server, as when the program quits.
    pub fn shutdown(&mut self) {
        for server in &mut self.servers {
            server.stop();
            server.exit();
        }
        self.servers.clear();
        self.docs.clear();
    }

    /// Takes a message from a server (see [`Hub::incoming`]), does what it
    /// asks, and returns what came of it.
    pub fn handle(&mut self, incoming: Incoming) -> Vec<Event> {
        let Some(index) = self.servers.iter().position(|s| s.id == incoming.server) else { return Vec::new() };
        let message = match incoming.what {
            Received::Closed => return self.closed(index),
            Received::Message(message) => message,
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        // Which messages go by, never what they hold: that is people's code.
        let method = message.get("method").and_then(Value::as_str);
        tracing::trace!(server = self.servers[index].name, method, answer = method.is_none(), "from a language server");
        match (method, message.get("id")) {
            (Some(method), Some(id)) => self.asked(index, id, method, &params),
            (Some(method), None) => self.told(index, method, &params),
            (None, Some(id)) => self.answered(index, id, &message),
            (None, None) => Vec::new(),
        }
    }

    /// A server's process ended.
    fn closed(&mut self, index: usize) -> Vec<Event> {
        let mut server = self.servers.remove(index);
        let mut events = vec![Event::Changed];
        let asked_to = matches!(server.state, State::Stopping(_));
        if !asked_to {
            tracing::warn!(server = server.name, "a language server ended by itself");
            *self.ended.entry((server.name, uri::key(&server.root))).or_default() += 1;
            events.push(Event::Stopped { server: server.name, root: server.root.clone() });
        }
        for (_, pending) in server.pending.drain() {
            if let Pending::Asked { id, .. } = pending {
                events.push(Event::Answered { id, answer: Err(Refused::Stopped(server.name).to_string()) });
            }
        }
        for doc in self.docs.values_mut().filter(|d| d.served_by(server.id)) {
            if doc.with != With::Server(server.id) {
                if let Some((_, with)) = &mut doc.secondary {
                    *with = With::Failed;
                }
                continue;
            }
            doc.with = With::Failed;
            doc.found.clear();
            doc.answers.clear();
            events.extend(tell(doc, server.encoding));
        }
        events
    }

    /// A server answered something it was asked.
    fn answered(&mut self, index: usize, id: &Value, message: &Value) -> Vec<Event> {
        let server = &mut self.servers[index];
        let Some(pending) = id.as_i64().and_then(|id| server.pending.remove(&id)) else { return Vec::new() };
        let error = message.get("error").map(|e| {
            e.get("message").and_then(Value::as_str).unwrap_or("the language server gave an error").to_owned()
        });
        let result = message.get("result").unwrap_or(&Value::Null);
        match pending {
            Pending::Initialize => {
                if let Some(error) = error {
                    tracing::warn!(server = server.name, %error, "a language server refused to start");
                    server.stop();
                    return vec![Event::Changed];
                }
                server.capabilities = result.get("capabilities").cloned().unwrap_or(Value::Null);
                if server.capabilities.get("positionEncoding").and_then(Value::as_str) == Some("utf-8") {
                    server.encoding = Encoding::Utf8;
                }
                // Diagnostics it gives when asked, of the kind it names.
                if let Some(provider) = server.capabilities.get("diagnosticProvider").filter(|p| !p.is_null()) {
                    let identifier = provider.get("identifier").and_then(Value::as_str).map(str::to_owned);
                    server.pulls.insert(String::new(), identifier);
                }
                server.state = State::Ready;
                server.quiet_since = Instant::now();
                server.heard = Instant::now();
                server.notify("initialized", json!({}));
                server.notify("workspace/didChangeConfiguration", json!({ "settings": server.settings }));
                let id = server.id;
                for (key, doc) in self.docs.iter().filter(|(_, d)| d.served_by(id)) {
                    did_open(server, key, doc);
                }
                vec![Event::Changed]
            }
            Pending::Shutdown => {
                server.exit();
                Vec::new()
            }
            Pending::Asked { id, kind, doc } => {
                let answer = match error {
                    Some(error) => Err(error),
                    None => Ok(answer(kind, result, server.encoding, self.docs.get(&doc))),
                };
                vec![Event::Answered { id, answer }]
            }
            Pending::Pull { doc: key, identifier, version } => {
                let Some(doc) = self.docs.get_mut(&key).filter(|d| d.version == version) else { return Vec::new() };
                // "unchanged" says so; an error says nothing new either.
                if error.is_some() || result.get("kind").and_then(Value::as_str) != Some("full") {
                    return Vec::new();
                }
                let kind = asked_kind(identifier.as_deref());
                match result.get("resultId").and_then(Value::as_str) {
                    Some(name) => doc.answers.insert(kind.clone(), name.to_owned()),
                    None => doc.answers.remove(&kind),
                };
                doc.found.insert(kind, diagnostics(result.get("items").unwrap_or(&Value::Null)));
                tell(doc, server.encoding)
            }
        }
    }

    /// A server asks something of the editor.
    fn asked(&mut self, index: usize, id: &Value, method: &str, params: &Value) -> Vec<Event> {
        let server = &mut self.servers[index];
        let list = |key: &str| params.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        match method {
            "workspace/configuration" => {
                let sections: Vec<Value> = list("items")
                    .iter()
                    .map(|item| setup::section(&server.settings, item.get("section").and_then(Value::as_str)))
                    .collect();
                server.respond(id, Value::Array(sections));
            }
            "client/registerCapability" => {
                let mut pulls = false;
                for registration in list("registrations") {
                    let name = registration.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                    if registration.get("method").and_then(Value::as_str) == Some("textDocument/diagnostic") {
                        let options = registration.get("registerOptions");
                        let identifier = options.and_then(|o| o.get("identifier")).and_then(Value::as_str);
                        server.pulls.insert(name, identifier.map(str::to_owned));
                        pulls = true;
                    }
                }
                server.respond(id, Value::Null);
                if pulls {
                    self.pull_all(index);
                }
            }
            "client/unregisterCapability" => {
                // The protocol misspells it.
                for registration in list("unregisterations") {
                    if let Some(name) = registration.get("id").and_then(Value::as_str) {
                        server.pulls.remove(name);
                    }
                }
                server.respond(id, Value::Null);
            }
            "workspace/diagnostic/refresh" => {
                server.respond(id, Value::Null);
                self.pull_all(index);
            }
            "workspace/workspaceFolders" => {
                let folder = server.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                server.respond(id, json!([{ "uri": uri::from_path(&server.root), "name": folder }]));
            }
            "workspace/applyEdit" => {
                server.respond(id, json!({ "applied": false, "failureReason": "not asked for" }));
            }
            "window/showDocument" => server.respond(id, json!({ "success": false })),
            // Nothing to say back: progress it may report, a question
            // nobody is shown, Razor files Roslyn isn't set up for.
            "window/workDoneProgress/create" | "window/showMessageRequest" | "razor/provideDynamicFileInfo" => {
                server.respond(id, Value::Null);
            }
            _ => server.refuse(id, method),
        }
        Vec::new()
    }

    /// A server says something it wants no answer to.
    fn told(&mut self, index: usize, method: &str, params: &Value) -> Vec<Event> {
        let server = &mut self.servers[index];
        let text = |key: &str| params.get(key).and_then(Value::as_str);
        match method {
            "textDocument/publishDiagnostics" => {
                let Some(path) = text("uri").and_then(uri::to_path) else { return Vec::new() };
                let id = server.id;
                let ours = |d: &&mut Doc| d.edited && d.with == With::Server(id);
                let Some(doc) = self.docs.get_mut(&uri::key(&path)).filter(ours) else {
                    return Vec::new();
                };
                // Of an earlier text: what is found in this one follows.
                let version = params.get("version").and_then(Value::as_i64);
                if version.is_some_and(|v| v != i64::from(doc.version)) {
                    return Vec::new();
                }
                doc.found.insert(String::new(), diagnostics(params.get("diagnostics").unwrap_or(&Value::Null)));
                tell(doc, server.encoding)
            }
            "$/progress" => {
                let token = match params.get("token") {
                    Some(Value::String(token)) => token.clone(),
                    Some(other) => other.to_string(),
                    None => return Vec::new(),
                };
                let value = params.get("value").unwrap_or(&Value::Null);
                let part = |key: &str| value.get(key).and_then(Value::as_str);
                let checks = server::is_check(&token);
                match part("kind") {
                    Some("begin") => {
                        server.progress.retain(|(known, _)| *known != token);
                        server.progress.push((token, part("title").unwrap_or_default().to_owned()));
                    }
                    Some("end") => {
                        server.progress.retain(|(known, _)| *known != token);
                    }
                    // It is still at it.
                    _ => {
                        server.heard = Instant::now();
                        return Vec::new();
                    }
                }
                if !checks {
                    server.quiet_since = Instant::now();
                    server.heard = Instant::now();
                }
                vec![Event::Changed]
            }
            // rust-analyzer's own word for whether it is done loading, and
            // for what keeps it from it, such as a mistake in a Cargo.toml.
            "experimental/serverStatus" => {
                server.loading = params.get("quiescent").and_then(Value::as_bool) == Some(false);
                server.quiet_since = Instant::now();
                server.heard = Instant::now();
                let trouble = text("message").filter(|_| text("health") == Some("error")).map(str::to_owned);
                let mut events = vec![Event::Changed];
                if trouble != server.trouble {
                    let said = trouble.clone().map(|message| Event::Said { server: server.name, message, error: true });
                    events.extend(said);
                    server.trouble = trouble;
                }
                events
            }
            "window/showMessage" => {
                let kind = params.get("type").and_then(Value::as_u64).unwrap_or(4);
                match (kind, text("message")) {
                    (1 | 2, Some(message)) => {
                        vec![Event::Said { server: server.name, message: message.to_owned(), error: kind == 1 }]
                    }
                    _ => Vec::new(),
                }
            }
            // Roslyn has loaded the project: what it finds in the open
            // files is only right from now on.
            "workspace/projectInitializationComplete" => {
                server.loading = false;
                server.quiet_since = Instant::now();
                server.heard = Instant::now();
                self.pull_all(index);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Asks a server again for what it finds in each of its open files.
    fn pull_all(&mut self, index: usize) {
        let server = &mut self.servers[index];
        if server.state != State::Ready {
            return;
        }
        let id = server.id;
        for (key, doc) in self.docs.iter().filter(|(_, d)| d.with == With::Server(id)) {
            pull(server, key, doc);
        }
    }
}

/// What the editor can do, as servers are told at the start.
fn capabilities() -> Value {
    json!({
        "general": { "positionEncodings": [Encoding::Utf8.name(), Encoding::Utf16.name()] },
        "textDocument": {
            "synchronization": { "didSave": true },
            "definition": { "linkSupport": true },
            "completion": {
                "contextSupport": true,
                "completionItem": { "snippetSupport": true, "insertReplaceSupport": true },
                "completionList": { "itemDefaults": ["editRange", "insertTextFormat"] }
            },
            "references": {},
            "documentHighlight": {},
            "hover": { "contentFormat": ["markdown", "plaintext"] },
            "rename": { "prepareSupport": true },
            "formatting": {},
            "publishDiagnostics": { "versionSupport": true },
            "diagnostic": { "dynamicRegistration": true },
        },
        "workspace": {
            "configuration": true,
            "workspaceFolders": true,
            "workspaceEdit": { "documentChanges": true },
            "diagnostics": { "refreshSupport": true },
        },
        "window": { "workDoneProgress": true },
        "experimental": { "serverStatusNotification": true },
    })
}

/// Tells a ready server of an open file, and asks what it finds in it.
fn did_open(server: &mut Server, key: &str, doc: &Doc) {
    let file = json!({
        "uri": doc.uri,
        "languageId": doc.target.language_id,
        "version": doc.version,
        "text": doc.text,
    });
    server.notify("textDocument/didOpen", json!({ "textDocument": file }));
    if doc.with == With::Server(server.id) {
        pull(server, key, doc);
    }
}

/// Asks a server for what it finds in a file, of each kind it gives only
/// when asked.
fn pull(server: &mut Server, key: &str, doc: &Doc) {
    if !doc.edited {
        return;
    }
    let kinds: Vec<Option<String>> = server.pulls.values().cloned().collect();
    for identifier in kinds {
        let mut params = json!({ "textDocument": { "uri": doc.uri } });
        if let Some(identifier) = &identifier {
            params["identifier"] = json!(identifier);
        }
        if let Some(last) = doc.answers.get(&asked_kind(identifier.as_deref())) {
            params["previousResultId"] = json!(last);
        }
        let pending = Pending::Pull { doc: key.to_owned(), identifier, version: doc.version };
        server.request("textDocument/diagnostic", params, pending);
    }
}

/// The kind of what a server finds when asked by `identifier`, among a
/// file's findings.
fn asked_kind(identifier: Option<&str>) -> String {
    format!("asked:{}", identifier.unwrap_or_default())
}

/// Says what a server now finds in a file, if that isn't what was last
/// said: servers answer the same again and again.
fn tell(doc: &mut Doc, encoding: Encoding) -> Vec<Event> {
    let items = found_in(doc, encoding);
    if items == doc.told {
        return Vec::new();
    }
    doc.told = items.clone();
    vec![Event::Diagnostics { path: doc.path.clone(), items }]
}

/// Whether two texts have the same lines: an editor may end them another
/// way than the file on disk does, which moves nothing.
fn same_lines(a: &str, b: &str) -> bool {
    lines_of(a.trim_end()) == lines_of(b.trim_end())
}

/// The text of each line of `text`, without its line break.
fn lines_of(text: &str) -> Vec<&str> {
    text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect()
}

/// The line and byte of `lines` that a server's place is at.
fn byte_at(lines: &[&str], pos: Pos, encoding: Encoding) -> At {
    let line = (pos.line as usize).min(lines.len().saturating_sub(1));
    // A place past the last line is the end of it.
    let character = if pos.line as usize >= lines.len() { u32::MAX } else { pos.character };
    (line, encoding.column(lines.get(line).copied().unwrap_or_default(), character))
}

/// All a server finds in a file, in the order of the text, with columns in
/// bytes.
fn found_in(doc: &Doc, encoding: Encoding) -> Vec<Diagnostic> {
    let lines = lines_of(&doc.text);
    let at = |pos: Pos| byte_at(&lines, pos, encoding);
    let mut all: Vec<Diagnostic> = doc
        .found
        .values()
        .flatten()
        .map(|(range, found)| Diagnostic { start: at(range.start), end: at(range.end), ..found.clone() })
        .collect();
    all.sort_by_key(|a| (a.start, a.severity, a.end));
    // Two kinds may hold the same finding.
    all.dedup();
    all
}

/// What a server found, read from its list of it; the places as it counts.
fn diagnostics(list: &Value) -> Vec<(Range, Diagnostic)> {
    let Some(list) = list.as_array() else { return Vec::new() };
    list.iter()
        .filter_map(|item| {
            let range = Range::of(item.get("range")?)?;
            let severity = match item.get("severity").and_then(Value::as_u64) {
                Some(2) => Severity::Warning,
                Some(3) => Severity::Info,
                Some(4) => Severity::Hint,
                // Its own to decide when it doesn't say: an error.
                _ => Severity::Error,
            };
            let code = match item.get("code") {
                Some(Value::String(code)) => Some(code.clone()),
                Some(Value::Number(code)) => Some(code.to_string()),
                _ => None,
            };
            let found = Diagnostic {
                start: (0, 0),
                end: (0, 0),
                severity,
                message: item.get("message")?.as_str()?.trim_end().to_owned(),
                source: item.get("source").and_then(Value::as_str).map(str::to_owned),
                code,
            };
            Some((range, found))
        })
        .collect()
}

/// A server's `result` for a request of `kind` about `doc`, read.
fn answer(kind: Kind, result: &Value, encoding: Encoding, doc: Option<&Doc>) -> Answer {
    match kind {
        Kind::Completion => Answer::Completion(completion::items(result), encoding),
        Kind::Definition => {
            let one = |value: &Value| {
                // A link names the file and the name in it; a location just
                // the place.
                let uri = value.get("targetUri").or_else(|| value.get("uri"))?.as_str()?;
                let range = value.get("targetSelectionRange").or_else(|| value.get("range"))?;
                Some(Location { path: uri::to_path(uri)?, range: Range::of(range)?, encoding })
            };
            let places = match result {
                Value::Array(list) => list.iter().filter_map(one).collect(),
                other => one(other).into_iter().collect(),
            };
            Answer::Definition(places)
        }
        Kind::References => {
            let one = |value: &Value| {
                let path = uri::to_path(value.get("uri")?.as_str()?)?;
                Some(Location { path, range: Range::of(value.get("range")?)?, encoding })
            };
            let mut places: Vec<Location> =
                result.as_array().map(|list| list.iter().filter_map(one).collect()).unwrap_or_default();
            // Servers list them in any order, and some a place twice.
            places.sort_by_cached_key(|place| (uri::key(&place.path), place.range.start, place.range.end));
            places.dedup_by(|a, b| uri::key(&a.path) == uri::key(&b.path) && a.range == b.range);
            Answer::References(places)
        }
        Kind::Occurrences => {
            // Closed meanwhile: there is nowhere to show them.
            let Some(doc) = doc else { return Answer::Occurrences(Vec::new()) };
            let lines = lines_of(&doc.text);
            let one = |value: &Value| {
                let range = Range::of(value.get("range")?)?;
                // Its kinds: 1 just text, 2 read, 3 written.
                let write = value.get("kind").and_then(Value::as_u64) == Some(3);
                let (start, end) = (byte_at(&lines, range.start, encoding), byte_at(&lines, range.end, encoding));
                Some(Occurrence { start, end, write })
            };
            let mut places: Vec<Occurrence> =
                result.as_array().map(|list| list.iter().filter_map(one).collect()).unwrap_or_default();
            places.sort_by_key(|place| (place.start, place.end));
            // A place listed twice is written to if either says so.
            places.dedup_by(|later, kept| {
                let same = (later.start, later.end) == (kept.start, kept.end);
                kept.write |= same && later.write;
                same
            });
            Answer::Occurrences(places)
        }
        Kind::Hover => {
            let contents = result.get("contents").unwrap_or(&Value::Null);
            let text = hover_text(contents);
            Answer::Hover(Some(text.trim().to_owned()).filter(|t| !t.is_empty()))
        }
        Kind::PrepareRename => {
            let range = Range::of(result.get("range").unwrap_or(result));
            let named = result.get("placeholder").and_then(Value::as_str);
            let at = doc.zip(range).map(|(doc, range)| {
                let lines = lines_of(&doc.text);
                let line = |n: u32| lines.get(n as usize).copied().unwrap_or_default();
                let start = (range.start.line as usize, encoding.column(line(range.start.line), range.start.character));
                let end = (range.end.line as usize, encoding.column(line(range.end.line), range.end.character));
                // What it is called is what stands there, unless the server says.
                let there = if start.0 == end.0 { line(range.start.line).get(start.1..end.1) } else { None };
                RenameAt { start, end, name: named.or(there).unwrap_or_default().to_owned() }
            });
            Answer::PrepareRename(at)
        }
        Kind::Rename => {
            let mut files: Vec<FileEdits> = Vec::new();
            let mut more = false;
            let mut add = |uri: Option<&str>, edits: &Value| {
                let Some(path) = uri.and_then(uri::to_path) else { return };
                let edits = TextEdit::list(edits);
                match files.iter_mut().find(|f| uri::key(&f.path) == uri::key(&path)) {
                    Some(file) => file.edits.extend(edits),
                    None => files.push(FileEdits { path, edits }),
                }
            };
            if let Some(changes) = result.get("documentChanges").and_then(Value::as_array) {
                for change in changes {
                    // One with a kind makes, renames or deletes a file.
                    if change.get("kind").is_some() {
                        more = true;
                    } else {
                        let uri = change.get("textDocument").and_then(|d| d.get("uri")).and_then(Value::as_str);
                        add(uri, change.get("edits").unwrap_or(&Value::Null));
                    }
                }
            } else if let Some(changes) = result.get("changes").and_then(Value::as_object) {
                for (uri, edits) in changes {
                    add(Some(uri), edits);
                }
            }
            files.retain(|f| !f.edits.is_empty());
            Answer::Rename(WorkspaceEdit { files, encoding, more })
        }
        Kind::Format => Answer::Format(TextEdit::list(result), encoding),
    }
}

/// What a server says of something, as Markdown: it may give text, code in
/// a language, or a list of both.
fn hover_text(contents: &Value) -> String {
    match contents {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts.iter().map(hover_text).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n"),
        Value::Object(part) => {
            let value = part.get("value").and_then(Value::as_str).unwrap_or_default();
            match part.get("language").and_then(Value::as_str) {
                Some(language) => format!("```{language}\n{value}\n```"),
                None => value.to_owned(),
            }
        }
        _ => String::new(),
    }
}
