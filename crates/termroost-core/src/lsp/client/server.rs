//! One language server: its process, the threads that carry messages to
//! and from it, and what is known of it.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::text::Encoding;
use super::{Incoming, Kind, Received, RequestId, ServerId, wire};

/// How long a server that says when it has loaded its project may say
/// nothing at all before it is taken to have: it may find none to load.
const NEVER_SAYS: Duration = Duration::from_secs(90);
/// How long a server may say nothing more of what it said it is at before
/// it is taken to have forgotten: some leave an error standing that way.
const NEVER_ENDS: Duration = Duration::from_secs(180);

/// Where a server stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    /// Asked how it works; no answer yet.
    Starting,
    Ready,
    /// Asked to end, at this time.
    Stopping(Instant),
}

/// What a request to a server was for, to know what its answer is.
#[derive(Debug)]
pub(super) enum Pending {
    Initialize,
    Shutdown,
    /// Something the editor asked about the file with this key.
    Asked {
        id: RequestId,
        kind: Kind,
        doc: String,
    },
    /// A file's diagnostics of one kind (by its identifier), at a version of
    /// the file.
    Pull {
        doc: String,
        identifier: Option<String>,
        version: i32,
    },
}

/// Whether the progress with this token is of looking for mistakes
/// (rust-analyzer's `cargo clippy`, minutes long for a project built for the
/// first time): what is defined where is known without.
pub(super) fn is_check(token: &str) -> bool {
    token.contains("/flycheck/")
}

/// A server's process.
enum Process {
    /// A thread is starting it.
    Starting,
    Runs(Child),
    /// It ended, isn't wanted any more, or never was one (a test's).
    Over,
}

pub(super) struct Server {
    pub id: ServerId,
    pub name: &'static str,
    pub root: PathBuf,
    /// To the thread that writes to the server; `None` once it is told to
    /// exit, which ends that thread and closes the server's input.
    out: Option<mpsc::Sender<Value>>,
    process: Arc<Mutex<Process>>,
    pub state: State,
    next_id: i64,
    pub pending: HashMap<i64, Pending>,
    /// What it can do, as it said when it started.
    pub capabilities: Value,
    pub encoding: Encoding,
    /// The settings it may ask for.
    pub settings: Value,
    /// The kinds of diagnostics it gives when asked, by registration (its
    /// own, at the start, is ""), each with the identifier to ask by.
    pub pulls: BTreeMap<String, Option<String>>,
    /// What it says it is busy with, each by its token, the latest last.
    pub progress: Vec<(String, String)>,
    /// Since when no open file is its to serve.
    pub idle_since: Option<Instant>,
    /// It said it is loading its project, or will say when it has.
    pub loading: bool,
    /// When it was last heard to start or finish something.
    pub quiet_since: Instant,
    /// When it last said anything of how far it is.
    pub heard: Instant,
    /// What it last said keeps it from working.
    pub trouble: Option<String>,
}

impl Server {
    /// Starts the installed server in `root` with its environment, and the
    /// threads that pass its messages on to `incoming`. One of them starts
    /// the program, which waits for the disk; one that doesn't start counts
    /// as one that ended.
    pub fn spawn(
        id: ServerId,
        name: &'static str,
        root: &Path,
        how: &crate::lsp::Server,
        incoming: async_channel::Sender<Incoming>,
    ) -> Server {
        let (program, args) = how.cmd.split_first().map_or(("", &[][..]), |(program, args)| (program.as_str(), args));
        let mut cmd = Command::new(program);
        cmd.envs(&how.env);
        cmd.args(args).current_dir(root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if !how.path.is_empty() {
            let old = std::env::var_os("PATH").unwrap_or_default();
            let all = how.path.iter().map(PathBuf::from).chain(std::env::split_paths(&old));
            if let Ok(path) = std::env::join_paths(all) {
                cmd.env("PATH", path);
            }
        }
        // .NET, for Roslyn: nothing sent home, and nothing of the user's
        // changed on its first run.
        cmd.env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .env("DOTNET_NOLOGO", "1")
            .env("DOTNET_ADD_GLOBAL_TOOLS_TO_PATH", "false")
            .env("DOTNET_GENERATE_ASPNET_CERTIFICATE", "false");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(crate::session::shell::CREATE_NO_WINDOW);
        }
        let (out, to_write) = mpsc::channel::<Value>();
        let process = Arc::new(Mutex::new(Process::Starting));
        let kept = process.clone();
        let dir = root.to_path_buf();
        std::thread::spawn(move || {
            let starting = crate::start::UnderWay::new(&dir);
            if matches!(*kept.lock().unwrap(), Process::Over) {
                return;
            }
            let mut child = match cmd.spawn() {
                Ok(child) => child,
                Err(e) => {
                    tracing::warn!(server = name, error = %e, "could not start a language server");
                    *kept.lock().unwrap() = Process::Over;
                    let _ = incoming.send_blocking(Incoming { server: id, what: Received::Closed });
                    return;
                }
            };
            let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
            {
                let mut process = kept.lock().unwrap();
                if matches!(*process, Process::Over) {
                    drop(process);
                    end(child);
                    return;
                }
                *process = Process::Runs(child);
            }
            drop(starting);
            std::thread::spawn(move || {
                let Some(stdout) = stdout else { return };
                let mut stdout = BufReader::new(stdout);
                loop {
                    match wire::read(&mut stdout) {
                        Ok(Some(message)) => {
                            let message = Incoming { server: id, what: Received::Message(message) };
                            if incoming.send_blocking(message).is_err() {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            tracing::warn!(server = name, error = %e, "a language server's messages stopped making sense");
                            break;
                        }
                    }
                }
                let _ = incoming.send_blocking(Incoming { server: id, what: Received::Closed });
            });
            std::thread::spawn(move || {
                let Some(stderr) = stderr else { return };
                // What a server writes for people; never what is in files.
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    tracing::debug!(server = name, "{line}");
                }
            });
            let Some(mut stdin) = stdin else { return };
            for message in to_write {
                if wire::write(&mut stdin, &message).is_err() {
                    break;
                }
            }
        });
        Server::new(id, name, root, out, process)
    }

    fn new(
        id: ServerId,
        name: &'static str,
        root: &Path,
        out: mpsc::Sender<Value>,
        process: Arc<Mutex<Process>>,
    ) -> Server {
        Server {
            id,
            name,
            root: root.to_path_buf(),
            out: Some(out),
            process,
            state: State::Starting,
            next_id: 0,
            pending: HashMap::new(),
            capabilities: Value::Null,
            encoding: Encoding::default(),
            settings: Value::Null,
            pulls: BTreeMap::new(),
            progress: Vec::new(),
            idle_since: None,
            // These two say when they have; of the others, their progress
            // is all there is to go by.
            loading: matches!(name, "rust-analyzer" | "roslyn"),
            quiet_since: Instant::now(),
            heard: Instant::now(),
            trouble: None,
        }
    }

    /// A server that is no process: what is sent to it comes out of the
    /// receiver returned.
    #[cfg(test)]
    pub fn fake(id: ServerId, name: &'static str, root: &Path) -> (Server, mpsc::Receiver<Value>) {
        let (out, sent) = mpsc::channel();
        (Server::new(id, name, root, out, Arc::new(Mutex::new(Process::Over))), sent)
    }

    fn send(&self, message: Value) {
        if let Some(out) = &self.out {
            let _ = out.send(message);
        }
    }

    /// Tells the server something it doesn't answer.
    pub fn notify(&self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// Asks the server something; its answer is known by `pending`.
    pub fn request(&mut self, method: &str, params: Value, pending: Pending) {
        self.next_id += 1;
        self.pending.insert(self.next_id, pending);
        self.send(json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params }));
    }

    /// Answers something the server asked.
    pub fn respond(&self, id: &Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    /// Answers that what the server asked isn't known here.
    pub fn refuse(&self, id: &Value, method: &str) {
        let error = json!({ "code": -32601, "message": format!("{method} is not supported") });
        self.send(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
    }

    /// Whether it said it can do what `capability` names
    /// (`definitionProvider`): `true`, or options for it.
    pub fn can(&self, capability: &str) -> bool {
        self.capabilities.get(capability).is_some_and(|c| !c.is_null() && c.as_bool() != Some(false))
    }

    /// Asks the server to end. It answers, is then told to exit, and goes.
    pub fn stop(&mut self) {
        if matches!(self.state, State::Stopping(_)) {
            return;
        }
        self.state = State::Stopping(Instant::now());
        self.request("shutdown", Value::Null, Pending::Shutdown);
    }

    /// Tells a server that agreed to end to go, and lets go of its input.
    pub fn exit(&mut self) {
        self.notify("exit", Value::Null);
        self.out = None;
    }

    /// Ends its process at once, and those it started: `opam exec` and
    /// rustup's stand-ins start the server proper. Returns them all.
    pub fn end(&mut self) -> Vec<u32> {
        self.out = None;
        // One still being started ends as soon as it is.
        match std::mem::replace(&mut *self.process.lock().unwrap(), Process::Over) {
            Process::Runs(child) => end(child),
            Process::Starting | Process::Over => Vec::new(),
        }
    }

    /// How long it has had its project loaded and nothing it says it is
    /// busy with; `None` while it hasn't.
    pub fn quiet_for(&self) -> Option<Duration> {
        let silent = self.heard.elapsed();
        let loading = self.loading && silent < NEVER_SAYS;
        let busy = silent < NEVER_ENDS && self.progress.iter().any(|(token, _)| !is_check(token));
        (self.state == State::Ready && !loading && !busy).then(|| self.quiet_since.elapsed())
    }

    /// What it is busy with, for the user: "Indexing" or the like.
    pub fn busy_with(&self) -> Option<&str> {
        self.progress.last().map(|(_, title)| title.as_str())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Its input closes, which ends most servers; one that lingers is
        // ended.
        self.end();
    }
}

/// Ends a process and those it started, and returns them all.
fn end(mut child: Child) -> Vec<u32> {
    let ended = crate::detect::end_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
    ended
}
