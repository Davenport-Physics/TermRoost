//! An MCP (Model Context Protocol) server, through which coding agents act
//! on Terminal Rooster: list its sessions, close them, remove a git
//! worktree together with its sessions, show the user a file in its
//! editor, and add a task to a project's list (see [`Tool`]).
//!
//! It comes in two halves:
//!
//! * [`serve_stdio`] runs in a process the agent starts (`terminalrooster
//!   mcp`, registered with the agent once). It speaks MCP on its standard
//!   streams, and passes each tool call on to the app.
//! * [`Listener`] runs in the app while its MCP server is on. It takes the
//!   calls on a loopback port and hands each to the front end as a
//!   [`Call`], which answers it.
//!
//! While it listens, the app writes its port and a token to
//! `<data dir>/mcp.json`, readable by its user only like the rest of the
//! data directory. Without that file the MCP server is off (or the app is
//! not running), and tool calls say so.
//!
//! An agent on a remote host starts the same server there (the host's
//! helper, as `mcp`). The helper serving the connection listens for it as
//! the app does here, in the folder [`DIR_ENV`] names in that host's
//! terminals, and passes each call over the connection to the app (see
//! [`deliver`]), which hears which host it came from ([`Call::host`]).

pub(crate) mod guidance;
mod stdio;
pub mod tools;

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::host::proto::{new_token, token_matches};
pub use guidance::Guidance;
pub use stdio::serve_stdio;
pub use tools::{BranchChoice, Stop, Tool};

/// Longer requests and answers are taken for garbage.
const MAX_LINE: u64 = 1 << 20;
/// Set in a remote host's terminals: the folder whose `mcp.json` says how
/// to reach the helper that passes calls on to the app, in place of the
/// app's own data directory.
pub const DIR_ENV: &str = "TERMINALROOSTER_MCP_DIR";

/// Where the app's listener hands calls to the front end, for calls that
/// come from remote hosts (see [`deliver`]).
static FRONT_END: std::sync::Mutex<Option<async_channel::Sender<Call>>> = std::sync::Mutex::new(None);

fn front_end() -> std::sync::MutexGuard<'static, Option<async_channel::Sender<Call>>> {
    FRONT_END.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Makes a call that an agent on remote host `host` made, in this app, and
/// waits for the answer. Says so when the MCP server is off here.
pub(crate) fn deliver(tool: Tool, ancestors: Vec<u32>, host: &str) -> ToolResult {
    let Some(calls) = front_end().clone() else { return ToolResult::error(OFF) };
    tracing::info!(tool = ?tool.logged(), host, "an agent on a host calls");
    let (reply, answered) = async_channel::bounded(1);
    let call = Call { tool, ancestors, host: Some(host.to_owned()), reply };
    match calls.send_blocking(call) {
        Ok(()) => answered.recv_blocking().unwrap_or_else(|_| ToolResult::error("Terminal Rooster did not do it.")),
        Err(_) => ToolResult::error(OFF),
    }
}
/// Says it can't reach the app.
const OFF: &str = "Terminal Rooster isn't running, or its MCP server is off. It is turned on in Terminal Rooster's \
                   Settings, under Integrations.";

/// Where a listening app says how to reach it.
fn info_file(data_dir: &Path) -> PathBuf {
    data_dir.join("mcp.json")
}

/// How to reach the app (`<data dir>/mcp.json`).
#[derive(Debug, Serialize, Deserialize)]
struct Info {
    /// The app's process id.
    pid: u32,
    port: u16,
    /// What a call must carry.
    token: String,
}

/// A tool call on its way to the app.
#[derive(Serialize, Deserialize)]
struct Request {
    token: String,
    #[serde(flatten)]
    tool: Tool,
    /// See [`Call::ancestors`].
    ancestors: Vec<u32>,
}

/// What a tool call came to, as the agent reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    pub text: String,
    /// It was not done, or not all of it; `text` says why.
    pub is_error: bool,
}

impl ToolResult {
    pub fn ok(text: impl Into<String>) -> ToolResult {
        ToolResult { text: text.into(), is_error: false }
    }

    pub fn error(text: impl Into<String>) -> ToolResult {
        ToolResult { text: text.into(), is_error: true }
    }
}

/// A tool call from an agent, for the front end to carry out. Answer it
/// with [`Call::answer`]; one dropped unanswered (every copy of it) tells
/// the agent that nothing was done.
#[derive(Clone, Debug)]
pub struct Call {
    pub tool: Tool,
    /// The MCP server's process and those above it, nearest first: the
    /// agent, and the shell the agent was started from. A terminal whose
    /// shell is among them is the agent's.
    pub ancestors: Vec<u32>,
    /// The remote host the agent runs on, whose processes `ancestors` are
    /// and whose files its paths name; `None`: this computer.
    pub host: Option<String>,
    reply: async_channel::Sender<ToolResult>,
}

impl Call {
    /// A call made here rather than by an agent (for tests), and where its
    /// answer arrives.
    pub fn new(tool: Tool, ancestors: Vec<u32>) -> (Call, async_channel::Receiver<ToolResult>) {
        let (reply, answered) = async_channel::bounded(1);
        (Call { tool, ancestors, host: None, reply }, answered)
    }

    /// [`Call::new`], as made by an agent on remote host `host`.
    pub fn from_host(tool: Tool, ancestors: Vec<u32>, host: &str) -> (Call, async_channel::Receiver<ToolResult>) {
        let (call, answered) = Call::new(tool, ancestors);
        (Call { host: Some(host.to_owned()), ..call }, answered)
    }

    pub fn answer(&self, result: ToolResult) {
        let _ = self.reply.try_send(result);
    }
}

/// Takes tool calls while it lives (see the module docs). Dropping it stops
/// that: calls taken already can still be answered.
pub struct Listener {
    addr: SocketAddr,
    info_file: PathBuf,
    stop: Arc<AtomicBool>,
}

impl Listener {
    /// Listens for tool calls, and tells the MCP servers of `data_dir`
    /// where. They arrive on the returned receiver.
    pub fn start(data_dir: &Path) -> io::Result<(Listener, async_channel::Receiver<Call>)> {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let addr = socket.local_addr()?;
        let token = new_token();
        let info_file = info_file(data_dir);
        write_info(&info_file, &Info { pid: std::process::id(), port: addr.port(), token: token.clone() })?;
        let stop = Arc::new(AtomicBool::new(false));
        // From here on, dropping it takes the file away again.
        let listener = Listener { addr, info_file, stop: stop.clone() };
        let (tx, rx) = async_channel::unbounded();
        *front_end() = Some(tx.clone());
        std::thread::Builder::new().name("mcp".into()).spawn(move || serve(socket, &token, &tx, &stop))?;
        tracing::info!(%addr, "MCP server on");
        Ok((listener, rx))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        *front_end() = None;
        // Wakes the thread waiting for a connection, which then ends.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        if read_info(&self.info_file).is_some_and(|info| info.pid == std::process::id()) {
            let _ = std::fs::remove_file(&self.info_file);
        }
        tracing::info!("MCP server off");
    }
}

fn serve(socket: TcpListener, token: &str, calls: &async_channel::Sender<Call>, stop: &AtomicBool) {
    for conn in socket.incoming() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Ok(conn) = conn else { continue };
        let (token, calls) = (token.to_owned(), calls.clone());
        std::thread::spawn(move || {
            if let Err(e) = handle(conn, &token, &calls) {
                tracing::debug!(error = %e, "MCP connection failed");
            }
        });
    }
}

/// One call: hands it to the front end, waits for the answer and sends it
/// back. Connections without the token get nothing.
fn handle(conn: TcpStream, token: &str, calls: &async_channel::Sender<Call>) -> io::Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut line = String::new();
    BufReader::new((&conn).take(MAX_LINE)).read_line(&mut line)?;
    let req: Request = serde_json::from_str(&line)?;
    if !token_matches(&req.token, token) {
        tracing::warn!("MCP call with a wrong token");
        return Ok(());
    }
    tracing::info!(tool = ?req.tool.logged(), "an agent calls");
    let (call, answered) = Call::new(req.tool, req.ancestors);
    let result = match calls.send_blocking(call) {
        // Every copy of the call dropped unanswered ends the wait too.
        Ok(()) => answered.recv_blocking().unwrap_or_else(|_| ToolResult::error("Terminal Rooster did not do it.")),
        Err(_) => ToolResult::error("Terminal Rooster is closing."),
    };
    tracing::info!(failed = result.is_error, "answered an agent");
    let mut out = serde_json::to_vec(&result)?;
    out.push(b'\n');
    (&conn).write_all(&out)
}

/// Makes the call in the app of `data_dir`, and waits for the answer, or
/// for `wait` if given.
fn call_app(data_dir: Option<&Path>, tool: Tool, ancestors: Vec<u32>, wait: Option<Duration>) -> ToolResult {
    let Some(info) = data_dir.and_then(|d| read_info(&info_file(d))) else { return ToolResult::error(OFF) };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, info.port));
    // A file left by an app that crashed names a port nobody listens on.
    let Ok(conn) = TcpStream::connect_timeout(&addr, Duration::from_secs(5)) else { return ToolResult::error(OFF) };
    let ask = || -> io::Result<ToolResult> {
        conn.set_read_timeout(wait)?;
        let mut req = serde_json::to_vec(&Request { token: info.token, tool, ancestors })?;
        req.push(b'\n');
        (&conn).write_all(&req)?;
        // Otherwise no timeout: removing a worktree waits for git.
        let mut line = String::new();
        BufReader::new((&conn).take(MAX_LINE)).read_line(&mut line)?;
        if line.is_empty() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Terminal Rooster closed the connection"));
        }
        Ok(serde_json::from_str(&line)?)
    };
    ask().unwrap_or_else(|e| ToolResult::error(format!("Could not reach Terminal Rooster: {e}")))
}

/// The name of the copy [`keep_copy`] keeps.
pub const COPY_NAME: &str = "terminalrooster-mcp.exe";

/// Keeps `dir/terminalrooster-mcp.exe` a copy of the program `exe`, for
/// agents on Windows to start as their MCP server, and returns it. An agent
/// keeps its MCP server running as long as the agent runs, and Windows can't
/// replace a running program: a server started from `exe` itself would block
/// updating it. The copy is refreshed once `exe` changed (it has another
/// size, or was written since); one that agents still run is renamed out of
/// the way (Windows allows that) and deleted on a later refresh.
pub fn keep_copy(exe: &Path, dir: &Path) -> io::Result<PathBuf> {
    let meta = std::fs::metadata(exe)?;
    let modified = meta.modified()?.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    keep_copy_of(exe, dir, &format!("{} {modified}", meta.len()))
}

/// [`keep_copy`] of an `exe` whose time of writing doesn't tell whether it
/// changed: the helper on a host, which is touched each time it is started.
/// It is told by what it holds.
pub(crate) fn keep_copy_by_contents(exe: &Path, dir: &Path) -> io::Result<PathBuf> {
    use std::hash::Hasher;
    let bytes = std::fs::read(exe)?;
    let mut hash = std::hash::DefaultHasher::new();
    hash.write(&bytes);
    keep_copy_of(exe, dir, &format!("{} {:016x}", bytes.len(), hash.finish()))
}

/// Keeps the copy, refreshed when `stamp` is not the one it was made with.
fn keep_copy_of(exe: &Path, dir: &Path, stamp: &str) -> io::Result<PathBuf> {
    use std::time::UNIX_EPOCH;

    let stamp = format!("{stamp}\n");
    let target = dir.join(COPY_NAME);
    let stamp_file = dir.join("terminalrooster-mcp.stamp");
    if target.is_file() && std::fs::read_to_string(&stamp_file).is_ok_and(|s| s == stamp) {
        return Ok(target);
    }
    std::fs::create_dir_all(dir)?;
    if target.exists() {
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        std::fs::rename(&target, dir.join(format!("terminalrooster-mcp.{now}.old")))?;
    }
    let tmp = dir.join(format!("terminalrooster-mcp.{}.tmp", std::process::id()));
    std::fs::copy(exe, &tmp)?;
    std::fs::rename(&tmp, &target)?;
    std::fs::write(&stamp_file, stamp)?;
    tracing::info!(copy = %target.display(), "copied this program for agents' MCP servers");
    for entry in std::fs::read_dir(dir)?.flatten() {
        // One an agent still runs can't be deleted; it goes next time.
        if entry.path().extension().is_some_and(|e| e == "old") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(target)
}

fn read_info(path: &Path) -> Option<Info> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Writes the file whole or not at all, so a reader never sees half of it.
fn write_info(path: &Path, info: &Info) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(info)?)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TabId;

    #[test]
    fn calls_reach_the_front_end_and_answers_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let (listener, calls) = Listener::start(dir.path()).unwrap();
        assert!(dir.path().join("mcp.json").is_file());

        let data = dir.path().to_path_buf();
        let calling = std::thread::spawn(move || call_app(Some(&data), Tool::ListSessions, vec![42, 7], None));
        let call = calls.recv_blocking().unwrap();
        assert_eq!((&call.tool, &call.ancestors[..]), (&Tool::ListSessions, &[42, 7][..]));
        call.answer(ToolResult::ok("two sessions"));
        assert_eq!(calling.join().unwrap(), ToolResult::ok("two sessions"));

        // Dropped unanswered.
        let data = dir.path().to_path_buf();
        let calling =
            std::thread::spawn(move || call_app(Some(&data), Tool::CloseSession { session: TabId(3) }, vec![], None));
        drop(calls.recv_blocking().unwrap());
        assert_eq!(calling.join().unwrap(), ToolResult::error("Terminal Rooster did not do it."));

        // Off.
        drop(listener);
        assert!(!dir.path().join("mcp.json").exists());
        assert_eq!(call_app(Some(dir.path()), Tool::ListSessions, vec![], None), ToolResult::error(OFF));
    }

    #[test]
    fn agents_run_a_copy_that_follows_rebuilds() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("terminalrooster.exe");
        let copies = dir.path().join("mcp");
        std::fs::write(&exe, "build 1").unwrap();
        let copy = keep_copy(&exe, &copies).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "build 1");
        // The same build: left as it is.
        std::fs::write(&copy, "as it is").unwrap();
        assert_eq!(keep_copy(&exe, &copies).unwrap(), copy);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "as it is");
        // Rebuilt: copied again, and the old copy, which nothing runs, is gone.
        std::fs::write(&exe, "build 2!").unwrap();
        assert_eq!(keep_copy(&exe, &copies).unwrap(), copy);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "build 2!");
        let mut names: Vec<String> = std::fs::read_dir(&copies)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [COPY_NAME, "terminalrooster-mcp.stamp"]);
    }

    /// A host's helper is touched whenever it is started: its copy for
    /// agents is made again only when the helper is another one.
    #[test]
    fn a_touched_helper_is_not_copied_again() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("terminalrooster-remote.exe");
        let copies = dir.path().join("mcp");
        std::fs::write(&exe, "helper 1").unwrap();
        let copy = keep_copy_by_contents(&exe, &copies).unwrap();
        // Written again as it was, later: the copy stays as it is.
        std::fs::write(&copy, "as it is").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(90);
        std::fs::File::options().write(true).open(&exe).unwrap().set_modified(later).unwrap();
        assert_eq!(keep_copy_by_contents(&exe, &copies).unwrap(), copy);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "as it is");
        // Another helper of the same size: copied.
        std::fs::write(&exe, "helper 2").unwrap();
        keep_copy_by_contents(&exe, &copies).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "helper 2");
    }

    #[test]
    fn a_wrong_token_gets_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (_listener, calls) = Listener::start(dir.path()).unwrap();
        let path = info_file(dir.path());
        let mut info = read_info(&path).unwrap();
        info.token = new_token();
        write_info(&path, &info).unwrap();
        let result = call_app(Some(dir.path()), Tool::ListSessions, vec![], None);
        assert!(result.is_error && result.text.starts_with("Could not reach Terminal Rooster"), "{result:?}");
        assert!(calls.try_recv().is_err());
    }

    #[test]
    fn an_app_that_doesnt_answer_in_time_is_given_up_on() {
        let dir = tempfile::tempdir().unwrap();
        // It takes the call, and says nothing (an older app, on a host).
        let (_listener, calls) = Listener::start(dir.path()).unwrap();
        let wait = Some(Duration::from_millis(200));
        let result = call_app(Some(dir.path()), Tool::Guidance, vec![], wait);
        assert!(result.is_error, "{result:?}");
        assert_eq!(Guidance::of_answer(&result), Guidance::Plain);
        assert_eq!(calls.try_recv().map(|c| c.tool).ok(), Some(Tool::Guidance));
    }

    #[test]
    fn a_crashed_app_is_off() {
        let dir = tempfile::tempdir().unwrap();
        // Nobody listens on a port just let go of.
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        write_info(&info_file(dir.path()), &Info { pid: 1, port, token: new_token() }).unwrap();
        assert_eq!(call_app(Some(dir.path()), Tool::ListSessions, vec![], None), ToolResult::error(OFF));
        assert_eq!(call_app(None, Tool::ListSessions, vec![], None), ToolResult::error(OFF));
    }
}
