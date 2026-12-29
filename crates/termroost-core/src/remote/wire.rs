//! What Terminal Rooster and its helper on a remote host say to each other,
//! over the SSH connection's standard input and output.
//!
//! Frames as in [`crate::host::proto`]: a byte saying what the frame is, the
//! length of the payload (u32, little endian), the payload. Requests and
//! their responses carry a number that pairs them, then JSON. Terminals go
//! through channels: each is a byte stream to a terminal's helper on the
//! host, which the remote helper relays as it is.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agent::AgentSession;
use crate::detect::{ObservedAgent, Program};
use crate::git::{FileDiff, Plan, Repo};
use crate::model::PaneId;
use crate::search::engine::Query;
use crate::search::replace::Replacement;
use crate::session::GridSize;

/// The largest response sent: a larger one would be refused as a frame,
/// and break the connection. (Base64 makes file contents a third larger.)
pub(crate) const MAX_RESPONSE: usize = 48 << 20;

/// Changes whenever a message changes, and when helpers built before should
/// be replaced for another reason, such as a fix in them. Both ends are the
/// same build (the remote helper is copied from this one), so this only
/// guards against an old helper found on the host, or left here by an
/// earlier build (see [`SPEAKS`]).
pub(crate) const VERSION: u32 = 9;

/// Says in the helper's file which [`VERSION`] it speaks, so that one built
/// from other sources than this program is known without running it (it may
/// be for another system): [`SPEAKS_START`], the version in five digits, `;`.
pub(crate) static SPEAKS: [u8; 29] = speaks(VERSION);
const SPEAKS_START: &[u8] = b"TERMINALROOSTER-SPEAKS-";

const fn speaks(version: u32) -> [u8; 29] {
    let mut mark = *b"TERMINALROOSTER-SPEAKS-?????;";
    let (mut at, mut left) = (SPEAKS_START.len() + 5, version);
    while at > SPEAKS_START.len() {
        at -= 1;
        mark[at] = b'0' + (left % 10) as u8;
        left /= 10;
    }
    mark
}

/// Whether the helper with these contents speaks [`VERSION`].
pub(crate) fn speaks_this(program: &[u8]) -> bool {
    // By its rarest byte first: a program is some megabytes long, and a
    // debug build looks at each.
    let (at, rare) = (SPEAKS.len() - 1, SPEAKS[SPEAKS.len() - 1]);
    let mut from = at;
    while let Some(found) = program.get(from..).and_then(|rest| rest.iter().position(|b| *b == rare)) {
        let end = from + found;
        if program[end - at..=end] == SPEAKS {
            return true;
        }
        from = end + 1;
    }
    false
}

/// The line the remote helper prints before its first frame. What a login
/// script prints before it is skipped.
pub(crate) const MAGIC: &str = "TERMINALROOSTER-REMOTE";
/// The line the launch script prints when the helper isn't on the host,
/// followed by `uname -sm`.
pub(crate) const MISSING: &str = "TERMINALROOSTER-MISSING";

// From Terminal Rooster.
/// [`ClientHello`]: the first frame.
pub(crate) const HELLO: u8 = 1;
/// A request: its number (u64, little endian), then a [`Request`] in JSON.
pub(crate) const REQUEST: u8 = 2;
/// Bytes for a channel: its number (u32, little endian), then the bytes.
pub(crate) const DATA: u8 = 3;
/// Closes a channel: its number.
pub(crate) const CLOSE: u8 = 4;

/// The answer to a question (see [`ASK`]): an [`Answer`].
pub(crate) const ANSWER: u8 = 5;
/// What a tool call of an agent on the host came to (see [`MCP_CALL`]): an
/// [`McpResult`].
pub(crate) const MCP_RESULT: u8 = 6;

// From the remote helper.
/// [`ServerHello`]: the answer to the hello.
pub(crate) const WELCOME: u8 = 0x81;
/// A response: the request's number, then a `Result<value, String>` in JSON.
pub(crate) const RESPONSE: u8 = 0x82;
/// Bytes from a channel, as [`DATA`].
pub(crate) const OUTPUT: u8 = 0x83;
/// A channel ended (its terminal's helper closed the connection).
pub(crate) const CLOSED: u8 = 0x84;
/// git or ssh on the host asks the user something (a password, say): an
/// [`Ask`], to show and answer with [`ANSWER`].
pub(crate) const ASK: u8 = 0x85;
/// What asked is gone: the question (its number, u64 little endian) is to
/// be taken down.
pub(crate) const ASK_GONE: u8 = 0x86;
/// An agent on the host calls one of Terminal Rooster's tools (see
/// [`crate::mcp`]): an [`McpCall`], answered with [`MCP_RESULT`].
pub(crate) const MCP_CALL: u8 = 0x87;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ClientHello {
    pub version: u32,
    /// Which Terminal Rooster this is, so two computers that use the same
    /// host don't meet each other's terminals (pane ids are per computer).
    pub client: String,
    /// The host's name as the client calls it: two names of one host (or
    /// hosts sharing a home folder) keep their terminals apart too.
    #[serde(default)]
    pub host: String,
    /// The terminals of this host Terminal Rooster still has: the helpers of
    /// the others are ended (their sessions were closed meanwhile).
    pub keep: Vec<PaneId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ServerHello {
    pub version: u32,
    /// The user's home folder on the host.
    pub home: PathBuf,
    /// The host's system, as [`std::env::consts::OS`] names it (`linux`,
    /// `windows`). Empty from a helper that doesn't say.
    #[serde(default)]
    pub os: String,
    /// The program of the shell its terminals start when their project
    /// names none.
    #[serde(default)]
    pub shell: String,
}

/// A question git or ssh asked on the host (see [`crate::askpass`]).
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Ask {
    pub id: u64,
    pub text: String,
    pub kind: crate::askpass::PromptKind,
    /// The process there that asks.
    pub asker: u32,
}

/// The user's answer to an [`Ask`]; `None`: cancelled, or it can't be shown.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Answer {
    pub id: u64,
    pub answer: Option<String>,
}

/// A tool call of an agent on the host.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct McpCall {
    pub id: u64,
    pub tool: crate::mcp::Tool,
    /// The agent's MCP server and the processes above it there.
    pub ancestors: Vec<u32>,
}

/// An [`McpCall`] whose tool isn't known (one of a newer helper): its id.
#[derive(Debug, Deserialize)]
pub(crate) struct McpCallId {
    pub id: u64,
}

/// What an [`McpCall`] whose tool isn't known comes to.
pub(crate) const UNKNOWN_CALL: &str =
    "Terminal Rooster doesn't know this tool: it is older than its helper on this computer. Update Terminal Rooster.";

/// What an [`McpCall`] came to.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct McpResult {
    pub id: u64,
    pub result: crate::mcp::ToolResult,
}

/// What Terminal Rooster asks of the remote helper.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Request {
    /// Shows a terminal over channel `channel` (see [`OpenTerminal`]).
    /// Answers [`Opened`].
    OpenTerminal { channel: u32, open: Box<OpenTerminal> },
    /// Ends the helpers of these terminals, if they run.
    EndTerminals(Vec<PaneId>),
    /// Looks at what runs in these terminals (`(pane, shell pid)`). Answers [`Scan`].
    Scan(Vec<(PaneId, u32)>),
    /// Answers `Vec<FolderRead>` (see [`crate::files::FolderRead`]).
    ListDirs(Vec<PathBuf>),
    /// Answers `Result<FileMeta, FsError>`.
    Metadata(PathBuf),
    /// Answers `Result<(FileMeta, Bytes), FsError>`.
    ReadFile { path: PathBuf, max: u64 },
    /// Answers `Result<FileMeta, FsError>`.
    WriteFile { path: PathBuf, bytes: Bytes },
    /// Answers `Result<(), String>`.
    CreateFile(PathBuf),
    /// Answers `Result<(), String>`.
    CreateFolder(PathBuf),
    /// See [`crate::files::moves::rename`]. Answers `Result<PathBuf, String>`.
    Rename { path: PathBuf, name: String },
    /// See [`crate::files::moves::move_all`]. Answers `(Vec<(PathBuf, PathBuf)>, Vec<String>)`.
    MoveAll { paths: Vec<PathBuf>, into: PathBuf },
    /// See [`crate::files::moves::copy_all`]. Answers `(Vec<PathBuf>, Vec<String>)`.
    CopyAll { paths: Vec<PathBuf>, into: PathBuf },
    /// Deletes a file, or a folder and all in it, for good. Answers `Result<(), String>`.
    Delete(PathBuf),
    /// Searches the files under `root` (see [`crate::search::engine::run`]).
    /// Each [`crate::search::engine::Event`] comes as a line of JSON over
    /// channel `channel`, which then closes; closing it stops the search.
    /// Answers `Result<(), String>`: why the search can't start.
    Search { channel: u32, root: PathBuf, query: Query },
    /// See [`crate::search::engine::read_context`]. Answers `Result<Context, String>`.
    SearchContext { path: PathBuf, query: Query, line: usize, column: usize, around: usize },
    /// See [`crate::search::replace::replace_in_file`]. Answers `Result<Vec<Hit>, String>`.
    ReplaceInFile {
        path: PathBuf,
        query: Query,
        with: Replacement,
        replace: Vec<std::ops::Range<usize>>,
        keep: Vec<std::ops::Range<usize>>,
    },
    /// Answers `Result<PathBuf, String>`.
    ResolveDir(PathBuf),
    /// See [`crate::files::browse`]. Answers `Result<FolderList, String>`.
    Browse(PathBuf),
    /// Answers `Vec<String>`.
    CompleteDir { partial: String, limit: usize },
    /// Answers `Vec<bool>`.
    AreDirs(Vec<PathBuf>),
    /// Whether the agent is installed on the host (see
    /// [`crate::agent::install::is_installed`]). Answers `bool`.
    AgentInstalled(crate::agent::AgentKind),
    /// How busy the host is (see [`crate::resources::utilization`]). Answers
    /// `Option<Utilization>`.
    Utilization,
    /// Answers `Option<Status>`.
    GitStatus(PathBuf),
    /// Runs a [`Repo`] method there; answers what it returns.
    Git { repo: Repo, op: GitOp },
}

impl Request {
    /// Writes its paths with `/`, for a host that takes nothing else: this
    /// computer, if it runs Windows, puts `\` between the folders of a path
    /// it makes from one of the host's.
    pub fn with_slashes(&mut self) {
        for path in self.paths_mut() {
            *path = super::with_slashes(std::mem::take(path));
        }
    }

    /// Every path of the host in it.
    fn paths_mut(&mut self) -> Vec<&mut PathBuf> {
        match self {
            Request::OpenTerminal { open, .. } => open.start.cwd.iter_mut().collect(),
            Request::ListDirs(paths) | Request::AreDirs(paths) => paths.iter_mut().collect(),
            Request::Metadata(path)
            | Request::ReadFile { path, .. }
            | Request::WriteFile { path, .. }
            | Request::CreateFile(path)
            | Request::CreateFolder(path)
            | Request::Rename { path, .. }
            | Request::Delete(path)
            | Request::Search { root: path, .. }
            | Request::SearchContext { path, .. }
            | Request::ReplaceInFile { path, .. }
            | Request::ResolveDir(path)
            | Request::Browse(path)
            | Request::GitStatus(path) => vec![path],
            Request::MoveAll { paths, into } | Request::CopyAll { paths, into } => {
                paths.iter_mut().chain([into]).collect()
            }
            Request::Git { repo, op } => {
                let mut paths = vec![&mut repo.worktree, &mut repo.git_dir, &mut repo.common_dir];
                match op {
                    GitOp::SamePlaceIn { dir, other } => paths.extend([dir, other]),
                    GitOp::AddWorktree { path, .. }
                    | GitOp::Changes(path)
                    | GitOp::RemoveWorktree { path, .. }
                    | GitOp::HasWorktree(path)
                    | GitOp::RemoveLeftover(path)
                    | GitOp::Committed(path) => paths.push(path),
                    // The others have none, or git's own, in its repository.
                    _ => {}
                }
                paths
            }
            // What a path is completed from is as the user typed it.
            Request::CompleteDir { .. }
            | Request::EndTerminals(_)
            | Request::Scan(_)
            | Request::AgentInstalled(_)
            | Request::Utilization => Vec::new(),
        }
    }
}

/// A [`Repo`] method, with its arguments.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum GitOp {
    Head,
    Branches,
    SamePlaceIn {
        dir: PathBuf,
        other: PathBuf,
    },
    AddWorktree {
        path: PathBuf,
        branch: String,
        plan: Plan,
        base: Option<String>,
    },
    Changes(PathBuf),
    RemoveWorktree {
        path: PathBuf,
        force: bool,
    },
    HasWorktree(PathBuf),
    RemoveLeftover(PathBuf),
    Tracking {
        all: bool,
        limit: usize,
        left: Option<String>,
    },
    Remotes,
    Push,
    Pull {
        rebase: bool,
    },
    UseRemote(String),
    AddRemote {
        name: String,
        url: String,
    },
    SetRemoteUrl {
        name: String,
        url: String,
    },
    Log {
        all: bool,
        limit: usize,
    },
    RefStamp,
    CommitDetails(String),
    WorkingChanges,
    StagePaths(Vec<String>),
    UnstagePaths(Vec<String>),
    StageHunk {
        file: Box<FileDiff>,
        hunk: usize,
        lines: Option<std::collections::BTreeSet<usize>>,
    },
    UnstageHunk {
        file: Box<FileDiff>,
        hunk: usize,
        lines: Option<std::collections::BTreeSet<usize>>,
    },
    Commit {
        message: String,
        amend: bool,
    },
    LastMessage,
    Changed,
    BranchList(Option<Vec<String>>),
    BranchStanding(String),
    Unmerged,
    UnmergedStamp,
    BranchMarks,
    SetBranchMarks(crate::git::BranchMarks),
    DeleteBranches(Vec<(crate::git::Branch, String)>),
    CheckOutCommit {
        id: String,
        leave_behind: bool,
    },
    CheckOutBranch {
        branch: String,
        leave_behind: bool,
    },
    Revert(String),
    DetachedFrom,
    Detached {
        left: Option<String>,
        limit: usize,
    },
    BranchesElsewhere,
    LineNow {
        version: crate::git::Version,
        path: String,
        line: u32,
    },
    /// Answers `Result<HashMap<String, Bytes>, String>`.
    Blobs {
        ids: Vec<String>,
        max_bytes: u64,
    },
    RevertHunk {
        file: Box<FileDiff>,
        hunk: usize,
        lines: Option<std::collections::BTreeSet<usize>>,
    },
    Unrevert(String),
    IgnoreChange(Box<FileDiff>),
    StopIgnoring(Vec<String>),
    HeadId,
    Committed(PathBuf),
    Stashes,
    Stash,
    Unstash {
        id: String,
        keep: bool,
    },
    DropStash(String),
}

/// Which helper a terminal gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum OpenMode {
    /// The one that runs it, else a new one (a terminal shown again after a
    /// restart, or after the connection came back).
    ExistingOrNew,
    /// A new one, in place of any that runs it (a restart).
    New,
}

/// A terminal to show over a channel.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct OpenTerminal {
    pub pane: PaneId,
    pub mode: OpenMode,
    pub size: GridSize,
    pub start: StartSpec,
}

/// How to start a terminal's program on the host, where the shell, the
/// folder and what to type are worked out.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StartSpec {
    /// The project's shell command line; `None`: the user's login shell.
    pub shell: Option<String>,
    /// Where to start: the first of these that is a folder, else the home folder.
    pub cwd: Vec<PathBuf>,
    pub env: HashMap<String, String>,
    pub shell_integration: bool,
    pub scrollback_lines: usize,
    /// Output to show above the program's (a restored terminal's scrollback).
    pub preload: Option<String>,
    /// What to type once a new program runs.
    pub resume: Resume,
}

/// What a restored terminal types: its agent's session if that is saved on
/// the host (else the agent afresh), or else its own resume command.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Resume {
    pub agent: Option<AgentSession>,
    pub command: Option<String>,
}

/// The answer to [`Request::OpenTerminal`]. The helper's answer to the
/// hello (welcome, paused or refused) comes first on the channel.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Opened {
    /// A new helper was started.
    pub fresh: bool,
    /// What to type into its program, once it runs.
    pub then_type: Option<String>,
    /// Something to show in the terminal first (the folder was gone, say).
    pub notice: Option<String>,
}

/// The answer to [`Request::Scan`], as [`crate::session::Background::scan_terminals`] gathers it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Scan {
    pub changes: Vec<(PaneId, Option<ObservedAgent>)>,
    pub programs: HashMap<PaneId, Vec<Program>>,
}

/// Bytes, as base64 in JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Bytes(pub Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use base64::Engine;
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use base64::Engine;
        let s = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(s).map(Bytes).map_err(serde::de::Error::custom)
    }
}

/// A request or response payload: its number, then JSON.
pub(crate) fn numbered(id: u64, json: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + json.len());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(json);
    out
}

/// Splits what [`numbered`] made.
pub(crate) fn split_numbered(payload: &[u8]) -> Option<(u64, &[u8])> {
    let id = u64::from_le_bytes(payload.get(..8)?.try_into().ok()?);
    Some((id, &payload[8..]))
}

/// A channel payload: its number, then the bytes.
pub(crate) fn channel(channel: u32, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + bytes.len());
    out.extend_from_slice(&channel.to_le_bytes());
    out.extend_from_slice(bytes);
    out
}

/// Splits what [`channel`] made.
pub(crate) fn split_channel(payload: &[u8]) -> Option<(u32, &[u8])> {
    let id = u32::from_le_bytes(payload.get(..4)?.try_into().ok()?);
    Some((id, &payload[4..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_of_a_tool_not_known_here_still_has_its_id() {
        let newer = br#"{"id":7,"tool":"from_a_newer_helper","ancestors":[1]}"#;
        assert!(serde_json::from_slice::<McpCall>(newer).is_err());
        assert_eq!(serde_json::from_slice::<McpCallId>(newer).unwrap().id, 7);
    }

    #[test]
    fn bytes_go_as_base64() {
        let json = serde_json::to_string(&Bytes(b"hi\0".to_vec())).unwrap();
        assert_eq!(json, "\"aGkA\"");
        assert_eq!(serde_json::from_str::<Bytes>(&json).unwrap().0, b"hi\0");
    }

    #[test]
    fn a_program_says_which_version_it_speaks() {
        let mark = String::from_utf8(speaks(12).to_vec()).unwrap();
        assert_eq!(mark, "TERMINALROOSTER-SPEAKS-00012;");
        let program = |mark: &[u8]| [b"\x7fELF;;".as_slice(), mark, b"; more;"].concat();
        assert!(speaks_this(&program(&SPEAKS)));
        assert!(speaks_this(&SPEAKS), "nothing around it");
        assert!(!speaks_this(&program(&speaks(VERSION - 1))));
        assert!(!speaks_this(&program(SPEAKS_START)) && !speaks_this(b";") && !speaks_this(b""));
    }

    #[test]
    fn paths_go_with_the_hosts_slashes() {
        let mut copy =
            Request::CopyAll { paths: vec![r"/srv/app\a.txt".into(), "/srv/b".into()], into: r"/srv\to".into() };
        copy.with_slashes();
        let Request::CopyAll { paths, into } = &copy else { unreachable!() };
        // As text: Windows takes paths with either slash for the same.
        let shown = |path: &PathBuf| path.to_string_lossy().into_owned();
        assert_eq!(paths.iter().map(shown).collect::<Vec<_>>(), ["/srv/app/a.txt", "/srv/b"]);
        assert_eq!(shown(into), "/srv/to");
        let repo = Repo {
            machine: Default::default(),
            worktree: "/srv/app".into(),
            git_dir: "/srv/app/.git".into(),
            common_dir: "/srv/app/.git".into(),
        };
        let mut git = Request::Git { repo, op: GitOp::RemoveWorktree { path: r"/srv\app-x".into(), force: false } };
        git.with_slashes();
        let Request::Git { op: GitOp::RemoveWorktree { path, .. }, .. } = &git else { unreachable!() };
        assert_eq!(shown(path), "/srv/app-x");
        // What isn't a path stays as it is.
        let mut write = Request::Rename { path: "/a".into(), name: r"b\c".into() };
        write.with_slashes();
        assert!(matches!(&write, Request::Rename { name, .. } if name == r"b\c"));
    }

    #[test]
    fn numbers_lead_payloads() {
        assert_eq!(split_numbered(&numbered(7, b"{}")), Some((7, &b"{}"[..])));
        assert_eq!(split_channel(&channel(3, b"abc")), Some((3, &b"abc"[..])));
        assert_eq!(split_channel(b"ab"), None);
    }
}
