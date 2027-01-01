//! GUI-agnostic core of TerminalRooster.
//!
//! A front end talks to [`Core`] only:
//!
//! * [`Core::state`] — read model (projects, tabs, panes, tasks) to render lists.
//! * [`Core::dispatch`] — every change, as a [`Command`].
//! * [`Core::terminal`] — a [`TerminalHandle`] per visible pane, for drawing
//!   ([`TerminalHandle::with_content`]) and input.
//! * [`Core::events`] — asynchronous [`Event`]s; pass each one to
//!   [`Core::apply_event`] before handling it.
//!
//! All state is persisted to SQLite as it changes, so the app comes back as it
//! was after a crash or restart. No GUI, terminal-emulator or database types
//! appear in this API.

pub mod agent;
pub mod alert;
pub mod askpass;
#[cfg(feature = "code-map")]
pub mod code_map;
pub mod codex_hook;
pub mod command;
pub mod detect;
#[cfg(feature = "dictation")]
pub mod dictation;
pub mod error;
pub mod files;
pub mod follow;
pub mod git;
pub mod host;
pub mod layout;
pub mod lsp;
pub mod mcp;
pub mod model;
pub mod paths;
pub mod remote;
mod resources;
pub mod run;
pub mod search;
pub mod session;
mod start;
pub mod store;
pub mod subagents;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

pub use agent::{AgentKind, AgentSession};
pub use alert::{AgentEvent, Alert};
pub use codex_hook::CodexHookStatus;
pub use command::{Command, Event, Outcome};
pub use detect::{AgentHomes, ObservedAgent, Program};
pub use error::{Error, Result};
pub use follow::{Follow, FollowChoice, Followed};
pub use host::HostCommand;
pub use layout::{Axis, Layout};
pub use model::*;
pub use remote::{Machine, RemoteHost, RemoteStatus};
pub use resources::Utilization;
pub use run::{Invocation, Reload, ReloadState, RunSpec, RunStatus};
pub use session::input::{Key, KeyInput, Modifiers, MouseButton, MouseEventKind, MouseInput, NamedKey};
pub use session::render::{CellStyle, CursorInfo, CursorShape, Palette, RenderCell, RenderContent, Rgb};
pub use session::{Activity, GridSize, SelectionKind, TerminalHandle};

use paths::InstanceLock;
use remote::client::Remotes;
use remote::wire::Request;
use session::{Background, HostPlan, SpawnSpec, StartAs};
use start::{How, Starter};
use store::{Store, StoreOp};

/// The name of a group made by [`Command::GroupProjects`].
pub const NEW_GROUP_NAME: &str = "New group";

/// Options for [`Core::open`].
#[derive(Clone, Debug)]
pub struct Config {
    /// Where the database lives; `None` uses [`paths::default_data_dir`].
    pub data_dir: Option<PathBuf>,
    pub palette: Palette,
    /// How often changed scrollback is saved and terminals are checked for
    /// agents and other programs.
    pub autosave_interval: Duration,
    /// Where Claude Code, Codex, Grok, Antigravity and Mistral Vibe keep their session records.
    pub agent_homes: AgentHomes,
    /// How to start the helper process a terminal that keeps running when
    /// TerminalRooster quits runs under (see [`host`]). Without one, such
    /// terminals run like the others.
    pub host: Option<HostCommand>,
    /// How remote hosts are reached (over SSH, unless a test says otherwise).
    pub remote: remote::Transport,
    /// How often a line goes to the record of what takes up the computer
    /// (`logs/resources.log` in the data directory): memory, processes, what
    /// the terminals' programs hold. More often while memory runs out. It is
    /// there to read after the computer stopped answering. Zero: no record.
    pub resource_record: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data_dir: None,
            palette: Palette::default(),
            autosave_interval: Duration::from_secs(5),
            agent_homes: AgentHomes::from_env(),
            host: None,
            remote: remote::Transport::default(),
            resource_record: Duration::from_secs(60),
        }
    }
}

/// What [`Core::open`] carried over from TermRoost, the app's previous name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Renamed {
    /// TermRoost's data directory, whose contents were moved into the data directory.
    pub moved_from: Option<PathBuf>,
    /// TermRoost's Codex hook was rewritten, so Codex needs it trusted again.
    pub codex_hook_updated: bool,
}

/// What [`Core::leave_dir`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeftDir {
    /// The tabs that worked in the directory, now deleted.
    pub closed: Vec<TabId>,
    /// Terminals of other tabs whose shell is in the directory and still
    /// there, because a program or an agent runs in them.
    pub busy: Vec<PaneId>,
    /// The processes of the terminals that were stopped or restarted.
    pub pids: Vec<u32>,
    /// The directory, if it is on this computer: programs may still be
    /// starting in it.
    pub dir: Option<PathBuf>,
}

impl LeftDir {
    /// Waits until the processes that were in the directory have exited
    /// (stopping takes a moment), and those only being started in it were
    /// given up, for at most `timeout`. Returns whether they all did. Blocks,
    /// so call it off the GUI thread.
    pub fn wait(&self, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        let none_starts = self.dir.as_ref().is_none_or(|dir| start::wait_for_starts_in(dir, timeout));
        detect::wait_for_exit(&self.pids, until.saturating_duration_since(Instant::now())) && none_starts
    }
}

pub struct Core {
    state: AppState,
    store: Store,
    bg: Background,
    events_rx: async_channel::Receiver<Event>,
    palette: session::render::SharedPalette,
    next_id: i64,
    /// Panes loaded from the database whose terminal has not been started yet.
    restored: HashSet<PaneId>,
    /// Temporary terminals outside any project (negative ids), never saved.
    scratch: HashMap<PaneId, TerminalHandle>,
    next_scratch: i64,
    autosave: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
    /// Threads that write what sessions were told to do (see
    /// [`agent::key::Task`]), which quitting waits for.
    keeping: Vec<JoinHandle<()>>,
    /// Keeps the record of what takes up the computer (see [`resources`]).
    resources: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
    /// Names this Terminal Rooster to the programs in its terminals (see
    /// [`resources::INSTANCE_ENV`]).
    instance: String,
    data_dir: PathBuf,
    homes: AgentHomes,
    host: Option<HostCommand>,
    renamed: Renamed,
    /// Where the shell integration scripts are, if they could be written.
    integration: Option<PathBuf>,
    /// The remote hosts projects are on, connected as needed.
    remotes: Arc<Remotes>,
    /// What the terminals that run commands are doing.
    runs: run::Runs,
    /// The agents with an API key taken out of their terminals' settings: one
    /// may run on, or get its key after all.
    cleared: HashMap<PaneId, AgentSession>,
    _lock: InstanceLock,
}

impl Core {
    /// Opens the database (creating it if needed), restores the previous state
    /// and starts the terminals of the visible tab. With the default data
    /// directory, TermRoost's data is moved over first.
    pub fn open(config: Config) -> Result<Core> {
        let mut renamed = Renamed::default();
        let data_dir = match config.data_dir {
            Some(d) => d,
            None => {
                let dir = paths::default_data_dir()?;
                if std::env::var_os(paths::DATA_DIR_ENV).is_none()
                    && let Some(legacy) = paths::legacy_data_dir()
                    && paths::migrate_legacy(&legacy, &dir)?
                {
                    renamed.moved_from = Some(legacy);
                }
                dir
            }
        };
        std::fs::create_dir_all(&data_dir)?;
        let lock = InstanceLock::acquire(&data_dir)?;
        // Checked on every start, so a failed rewrite is retried next time.
        match codex_hook::migrate(&config.agent_homes.codex, &data_dir) {
            Ok(updated) => renamed.codex_hook_updated = updated,
            Err(e) => tracing::warn!(error = %e, "could not update TermRoost's Codex hook"),
        }
        let (store, mut state) = Store::open(&data_dir.join(paths::DB_FILE))?;
        let integration = session::integration::install(&data_dir)
            .map_err(|e| tracing::warn!(error = %e, "could not write the shell integration scripts"))
            .ok();

        let mut next_id = max_id(&state).max(store.max_note_id()?) + 1;
        let repairs = repair(&mut state, &mut next_id);
        if !repairs.is_empty() {
            tracing::warn!("repaired {} inconsistencies in saved state", repairs.len());
            store.write(repairs);
        }
        store.write(adopt_hosts(&mut state, &mut next_id));
        if let Some(dir) = &integration {
            // Archived terminals keep their history for when they are back.
            let archived: HashSet<PaneId> = state.archived.iter().flat_map(|a| a.panes.iter().map(|p| p.id)).collect();
            session::integration::forget_history(dir, |pane| {
                state.panes.contains_key(&pane) || archived.contains(&pane)
            });
        }
        let panes = state.panes.values().chain(state.archived.iter().flat_map(|a| &a.panes));
        let waiting: HashSet<&str> = panes
            .filter_map(|p| p.agent.as_ref().filter(|a| a.asks_key)?.session_id.as_deref())
            .filter(|id| !config.agent_homes.claude_has_saved(id))
            .collect();
        agent::key::forget_tasks(&data_dir, |id| waiting.contains(id));

        let (events_tx, events_rx) = async_channel::unbounded();
        let instance = client_id(&data_dir);
        let remotes = Arc::new(Remotes::new(remote::client::Shared {
            client: instance.clone(),
            transport: config.remote,
            events: events_tx.clone(),
            keep: Mutex::new(HashMap::new()),
        }));
        let bg = Background {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            detector: Arc::new(Mutex::new(detect::Detector::new(config.agent_homes.clone()))),
            data_dir: data_dir.clone(),
            started: SystemTime::now(),
            last_codex_report: Arc::new(Mutex::new(None)),
            store: store.writer(),
            events: events_tx,
            saved_lines: Arc::new(AtomicUsize::new(state.settings.saved_scrollback_lines)),
            ptys: Arc::new(AtomicUsize::new(0)),
        };
        codex_hook::set_running(&data_dir, true);
        let (stop_tx, stop_rx) = mpsc::channel();
        let autosave = bg.clone().spawn(stop_rx, config.autosave_interval);
        let (stop_record, stopped) = mpsc::channel();
        let record =
            resources::Watch { sessions: bg.sessions.clone(), data_dir: data_dir.clone(), instance: instance.clone() };
        let resources = record.spawn(stopped, config.resource_record).map(|thread| (stop_record, thread));

        let restored = state.panes.keys().copied().collect();
        let mut core = Core {
            state,
            store,
            bg,
            events_rx,
            palette: Arc::new(std::sync::RwLock::new(config.palette)),
            next_id,
            restored,
            scratch: HashMap::new(),
            next_scratch: 1,
            autosave: Some((stop_tx, autosave)),
            keeping: Vec::new(),
            resources,
            instance,
            data_dir,
            homes: config.agent_homes,
            host: config.host,
            renamed,
            integration,
            remotes,
            runs: run::Runs::default(),
            cleared: HashMap::new(),
            _lock: lock,
        };
        core.refresh_remote_terminals();
        tracing::info!(
            data_dir = %core.data_dir.display(),
            projects = core.state.projects.len(),
            archived = core.state.archived.len(),
            tabs = core.state.tabs.len(),
            terminals = core.state.panes.len(),
            tasks = core.state.tasks.len(),
            "core opened"
        );
        core.end_stray_helpers();
        if let Some(tab) = core.state.active_tab().map(|t| t.id) {
            core.activate_tab(tab);
        }
        Ok(core)
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// The computer a folder of `host` is on: this one for `None`. A remote
    /// one connects when first asked something (see [`Machine`]).
    pub fn machine(&self, host: Option<&str>) -> Machine {
        match host {
            None => Machine::Local,
            Some(h) => Machine::Remote(self.remotes.host(h)),
        }
    }

    /// The computer a project's folder is on.
    pub fn project_machine(&self, project: ProjectId) -> Machine {
        self.machine(self.state.project(project).and_then(|p| p.host.as_deref()))
    }

    /// The computer a session's folder is on: its project's.
    pub fn tab_machine(&self, tab: TabId) -> Machine {
        self.state.tab(tab).map(|t| self.project_machine(t.project)).unwrap_or_default()
    }

    /// Where the connection to `host` stands.
    pub fn remote_status(&self, host: &str) -> RemoteStatus {
        self.remotes.host(host).status()
    }

    /// Connects to `host` now, on a thread, though an attempt may just have
    /// failed: the user asked, so SSH may ask them what it needs to log in.
    pub fn connect(&self, host: &str) {
        let host = self.remotes.host(host);
        host.let_ask_again();
        std::thread::spawn(move || {
            let _ = host.conn(true);
        });
    }

    /// Drops the connection to `host`, if there is one. Its terminals run on
    /// there and connect again by themselves, as after a broken connection.
    pub fn reconnect(&self, host: &str) {
        tracing::info!(host, "dropping the connection to a remote host");
        self.remotes.host(host).disconnect();
    }

    /// The host of a pane's project, for a pane of a remote project.
    fn remote_of(&self, pane: PaneId) -> Option<RemoteHost> {
        let tab = self.state.tab(self.state.pane(pane)?.tab)?;
        let host = self.state.project(tab.project)?.host.as_deref()?;
        Some(self.remotes.host(host))
    }

    /// Tells each host which of its terminals there still are (see
    /// [`remote::wire::ClientHello::keep`]).
    fn refresh_remote_terminals(&self) {
        let mut keep: HashMap<String, Vec<PaneId>> = HashMap::new();
        for pane in self.state.panes.values() {
            let host =
                self.state.tab(pane.tab).and_then(|t| self.state.project(t.project)).and_then(|p| p.host.clone());
            if let Some(host) = host {
                keep.entry(host).or_default().push(pane.id);
            }
        }
        self.remotes.set_keep(keep);
    }

    /// What this start carried over from TermRoost (usually nothing).
    pub fn renamed(&self) -> &Renamed {
        &self.renamed
    }

    /// Receiver of asynchronous events (clone it freely).
    pub fn events(&self) -> async_channel::Receiver<Event> {
        self.events_rx.clone()
    }

    /// Replaces the terminal color palette (e.g. on a theme change). All
    /// terminals pick it up on their next redraw, and color queries from
    /// programs (OSC 10/11) answer with the new colors.
    pub fn set_palette(&self, palette: Palette) {
        tracing::debug!("terminal palette replaced");
        *self.palette.write().unwrap() = palette;
        for h in self.bg.sessions.lock().unwrap().values() {
            h.invalidate();
        }
    }

    /// Whether Codex is installed and TerminalRooster's Codex hook is set up.
    pub fn codex_hook_status(&self) -> CodexHookStatus {
        codex_hook::status(&self.homes.codex)
    }

    /// When the Codex hook last reported (since TerminalRooster started).
    pub fn codex_hook_last_report(&self) -> Option<SystemTime> {
        *self.bg.last_codex_report.lock().unwrap()
    }

    /// Adds TerminalRooster's hook to Codex (`~/.codex/hooks.json`) so Codex
    /// sessions are tracked exactly. Codex asks the user to trust it once
    /// (`/hooks`). Returns the file that was changed.
    pub fn install_codex_hook(&self) -> Result<PathBuf> {
        Ok(codex_hook::install(&self.homes.codex, &self.data_dir)?)
    }

    /// Removes TerminalRooster's Codex hook, leaving any other hooks in place.
    pub fn remove_codex_hook(&self) -> Result<()> {
        Ok(codex_hook::remove(&self.homes.codex)?)
    }

    /// The terminal of a pane, if it has been started in this run.
    pub fn terminal(&self, pane: PaneId) -> Option<TerminalHandle> {
        self.bg.sessions.lock().unwrap().get(&pane).cloned()
    }

    /// What the command a pane runs is doing, besides running: `None` for a
    /// pane that runs none, or hasn't run it since Terminal Rooster started.
    pub fn run_status(&self, pane: PaneId) -> Option<RunStatus> {
        self.runs.get(pane).map(|l| l.status())
    }

    /// Process ids of the running shells of all terminals.
    pub fn shell_pids(&self) -> Vec<u32> {
        let sessions = self.bg.sessions.lock().unwrap();
        sessions.values().chain(self.scratch.values()).filter_map(|h| h.shell_pid()).collect()
    }

    /// Records the effects of an event on the state. Call for every event.
    pub fn apply_event(&mut self, event: &Event) {
        match event {
            Event::AgentObserved { pane, agent } => self.record_agent(*pane, agent.as_ref()),
            Event::ProcessExited { pane, .. } => self.runs.ended(*pane),
            Event::CwdChanged { pane, dir } => {
                // A file shown in the terminal can say this too, and looking
                // at a network share logs in to its server.
                let start = self.state.pane_start(*pane);
                let dir = dir.clone().filter(|d| start.is_some_and(|s| paths::is_local_or_on_share_of(d, &s)));
                if let Some(p) = self.state.panes.get_mut(pane)
                    && p.cwd != dir
                {
                    tracing::debug!(%pane, ?dir, "working directory changed");
                    p.cwd = dir;
                    self.store.write(vec![StoreOp::UpsertPane(p.clone())]);
                }
            }
            _ => {}
        }
    }

    /// Updates a pane's agent from what the detector saw running in it.
    fn record_agent(&mut self, pane: PaneId, observed: Option<&ObservedAgent>) {
        let handle = self.terminal(pane);
        if observed.is_none() && handle.as_ref().is_some_and(|h| h.asks_for_key() || h.runs_with_key()) {
            // That was the one before the terminal started anew. The shell
            // itself says when the one with the key ends.
            return;
        }
        let runs_with_key = handle.as_ref().is_some_and(|h| h.runs_with_key());
        let Some(p) = self.state.panes.get_mut(&pane) else { return };
        let old = p.agent.as_ref().or_else(|| self.cleared.get(&pane));
        let new = observed.map(|obs| {
            // One the user started instead of giving the key runs with their
            // login. The one with the key may be in another session by now
            // (after a /clear).
            let has_key = |a: &AgentSession| obs.session_id == a.session_id || runs_with_key;
            let same_kind = old.filter(|a| a.kind == obs.kind && (!a.asks_key || has_key(a)));
            // Only Codex can be running before it names its thread. A Vibe
            // observed without an id may have just run /clear: keeping the
            // previous session would follow the session it left behind.
            let inherited_session =
                (obs.kind == AgentKind::Codex).then(|| same_kind.and_then(|a| a.session_id.clone())).flatten();
            AgentSession {
                kind: obs.kind,
                session_id: obs.session_id.clone().or(inherited_session),
                args: same_kind.map(|a| a.args.clone()).unwrap_or_default(),
                // Or else it would be resumed with the user's login.
                asks_key: same_kind.is_some_and(|a| a.asks_key)
                    || (old.is_none() && runs_with_key && obs.kind == AgentKind::Claude),
            }
        });
        let has_key = new.as_ref().is_some_and(|a| a.asks_key);
        if p.agent != new {
            p.agent = new;
            self.store.write(vec![StoreOp::UpsertPane(p.clone())]);
        }
        if let Some(h) = handle {
            h.observe_agent(observed, has_key, &self.homes);
        }
        self.sync_resume(pane);
    }

    /// Tells a terminal that the user changed what it resumes: one whose
    /// program is only being started does as they say now.
    fn change_resume(&self, pane: PaneId) {
        self.sync_resume(pane);
        if let (Some(h), Some(p)) = (self.terminal(pane), self.state.pane(pane)) {
            h.change_resume(Some(start::remote_resume(p)).filter(|r| *r != Default::default()));
        }
    }

    /// Tells a remote terminal what it types should it start anew there.
    fn sync_resume(&self, pane: PaneId) {
        if let Some(h) = self.terminal(pane).filter(|h| h.remote().is_some())
            && let Some(p) = self.state.pane(pane)
        {
            h.set_resume(start::remote_resume(p));
        }
    }

    /// The programs running in each terminal (below its shell), for asking
    /// before quitting. Terminals with nothing running are left out.
    /// Inspects every process, so it can take a moment.
    pub fn running_programs(&self) -> Vec<(PaneId, Vec<Program>)> {
        let shells: Vec<(PaneId, u32)> =
            self.bg.sessions.lock().unwrap().values().filter_map(|h| Some((h.pane(), h.shell_pid()?))).collect();
        let mut found: Vec<(PaneId, Vec<Program>)> =
            self.bg.detector.lock().unwrap().programs(&shells).into_iter().filter(|(_, n)| !n.is_empty()).collect();
        // Remote ones as their host's last scan saw them.
        let remote: Vec<TerminalHandle> =
            self.bg.sessions.lock().unwrap().values().filter(|h| h.remote().is_some()).cloned().collect();
        found.extend(
            remote.iter().map(|h| (h.pane(), h.activity().programs)).filter(|(_, programs)| !programs.is_empty()),
        );
        found.sort_by_key(|(p, _)| *p);
        found
    }

    /// Finds the command that would install `kind` in `pane`'s terminal, when
    /// the agent isn't installed and can be installed from that terminal's
    /// shell (not from WSL, say): show it before [`Command::InstallAgent`].
    /// `None`: start the agent with [`Command::StartAgent`]. What this
    /// returns looks through the folders programs are in, or asks the
    /// terminal's host: run it off the GUI thread.
    pub fn agent_install_check(
        &self,
        pane: PaneId,
        kind: AgentKind,
    ) -> impl FnOnce() -> Option<String> + Send + 'static {
        let host = self.remote_of(pane);
        let shell = match &host {
            Some(host) => self.remote_install_shell(pane, host),
            None => self.pane_shell(pane).as_ref().and_then(agent::install::InstallShell::of),
        };
        move || {
            let shell = shell?;
            let installed = match host {
                // Only of a connected host: when it can't be told, the agent
                // is started as it is.
                Some(host) => host.call_if_up(Request::AgentInstalled(kind), Duration::from_secs(5))?,
                None => agent::install::is_installed(kind, &std::env::var_os("PATH").unwrap_or_default()),
            };
            (!installed).then(|| agent::install::install_command(kind, shell.windows))
        }
    }

    /// Leaves a directory that is about to be deleted, such as a git worktree.
    /// Tabs working in it (or below it), in any project, are deleted as
    /// [`Command::DeleteTab`] does. Terminals of other tabs whose shell is in
    /// it restart in their tab's directory when idle; ones running a program
    /// stay, see [`LeftDir::busy`]. Wait with [`LeftDir::wait`] before
    /// deleting the directory: Windows cannot delete a folder that a process
    /// is still working in (other programs: [`detect::processes_in`]).
    /// `host`: the computer the directory is on (`None`: this one); only
    /// that computer's sessions are in it.
    pub fn leave_dir(&mut self, host: Option<&str>, dir: &std::path::Path) -> LeftDir {
        let s = &self.state;
        let on_host =
            |tab: TabId| s.tab(tab).and_then(|t| s.project(t.project)).is_some_and(|p| p.host.as_deref() == host);
        let closed: Vec<TabId> = s
            .tabs
            .iter()
            .filter(|t| on_host(t.id) && git::is_within(&s.tab_working_dir(t), dir))
            .map(|t| t.id)
            .collect();
        let strays: Vec<PaneId> = s
            .panes
            .values()
            .filter(|p| on_host(p.tab) && !closed.contains(&p.tab))
            .filter(|p| p.cwd.as_deref().is_some_and(|c| git::is_within(c, dir)))
            .map(|p| p.id)
            .collect();

        let shell_of = |pane: &PaneId| self.terminal(*pane).filter(|h| h.is_running()).and_then(|h| h.shell_pid());
        let mut stopped: Vec<u32> =
            s.panes.values().filter(|p| closed.contains(&p.tab)).filter_map(|p| shell_of(&p.id)).collect();
        let running_strays: Vec<(PaneId, u32)> = strays.iter().filter_map(|p| Some((*p, shell_of(p)?))).collect();
        let mut idle = detect::idle_shells(&running_strays);
        let remote_strays: Vec<PaneId> = strays
            .iter()
            .copied()
            .filter(|p| self.terminal(*p).is_some_and(|h| h.remote().is_some() && h.is_running()))
            .collect();
        idle.extend(
            remote_strays.iter().copied().filter(|p| self.terminal(*p).is_some_and(|h| h.activity().is_idle())),
        );
        // Those whose program isn't there yet, unless another can as well be
        // started instead.
        let starting = strays.iter().copied().filter(|p| {
            shell_of(p).is_none()
                && self.terminal(*p).is_some_and(|h| h.remote().is_none() && h.is_running() && !h.starts_blank())
        });
        let busy: Vec<PaneId> = running_strays
            .iter()
            .map(|(p, _)| *p)
            .chain(remote_strays.iter().copied())
            .filter(|p| !idle.contains(p) || s.pane(*p).is_some_and(|p| p.agent.is_some()))
            .chain(starting)
            .collect();
        stopped.extend(running_strays.iter().filter(|(p, _)| !busy.contains(p)).map(|(_, pid)| *pid));
        let pids = detect::process_trees(&stopped);

        self.show_staying(&closed);
        for tab in &closed {
            if let Err(e) = self.dispatch(Command::DeleteTab(*tab)) {
                tracing::warn!(%tab, error = %e, "could not close a session in a folder being removed");
            }
        }
        // The other terminals forget the directory, and idle ones leave it now.
        for pane in strays.iter().filter(|p| !busy.contains(p)) {
            if let Some(p) = self.state.panes.get_mut(pane)
                && p.cwd.take().is_some()
            {
                self.store.write(vec![StoreOp::UpsertPane(p.clone())]);
            }
            if let Some(handle) = self.terminal(*pane).filter(|h| h.is_running()) {
                let notice = format!("─── left {}, which is being removed ───", dir.display());
                self.start_process(*pane, &handle, false, Some(&notice));
            }
        }
        // And so does this process.
        if host.is_none()
            && let (Ok(cwd), Some(parent)) = (std::env::current_dir(), dir.parent())
            && git::is_within(&cwd, dir)
            && let Err(e) = std::env::set_current_dir(parent)
        {
            tracing::warn!(error = %e, "could not leave a folder being removed");
        }
        tracing::info!(dir = %dir.display(), closed = closed.len(), busy = busy.len(), "left a directory");
        LeftDir { closed, busy, pids, dir: host.is_none().then(|| dir.to_path_buf()) }
    }

    /// Shows, in each project showing one of the tabs `closing`, the nearest
    /// tab that stays (or none), which is where deleting them one after
    /// another ends up. Deleting them that way would show each in turn,
    /// starting the terminals of those not started yet just as they close.
    fn show_staying(&mut self, closing: &[TabId]) {
        let shown: Vec<(ProjectId, TabId)> = self
            .state
            .projects
            .iter()
            .filter_map(|p| Some((p.id, p.active_tab.filter(|t| closing.contains(t))?)))
            .collect();
        for (project, tab) in shown {
            let siblings: Vec<TabId> = self.state.tabs_of(project).map(|t| t.id).collect();
            let at = siblings.iter().position(|t| *t == tab).unwrap_or(0);
            let (before, after) = siblings.split_at(at);
            let next = after.iter().chain(before.iter().rev()).find(|t| !closing.contains(t)).copied();
            let p = self.state.project_mut(project).expect("listed");
            p.active_tab = next;
            self.store.write(vec![StoreOp::UpsertProject(p.clone())]);
            if self.state.selected_project == Some(project)
                && let Some(next) = next
            {
                self.activate_tab(next);
            }
        }
    }

    /// Blocks until all queued database writes are committed.
    pub fn flush(&self) {
        self.store.flush();
    }

    /// Saves the scrollback of every running terminal now and waits for it.
    pub fn save_scrollback_now(&self) {
        self.bg.save_dirty(true);
        self.store.flush();
    }

    /// Applies a command. Changes are persisted before the next command runs.
    pub fn dispatch(&mut self, cmd: Command) -> Result<Outcome> {
        match &cmd {
            // Not the text: people paste passwords and keys into notes.
            Command::SetNoteText { note, text } => tracing::debug!(%note, bytes = text.len(), "dispatch SetNoteText"),
            Command::StartMythos { pane, permission, task } => {
                tracing::debug!(%pane, ?permission, bytes = task.len(), "dispatch StartMythos");
            }
            _ => tracing::debug!(?cmd, "dispatch"),
        }
        let mut ops = Vec::new();
        let result = self.apply(cmd, &mut ops);
        if let Err(e) = &result {
            tracing::debug!(error = %e, "command rejected");
        }
        self.store.write(ops);
        self.refresh_remote_terminals();
        result
    }

    /// `host` as a connection keeps it, if `ssh` can take it and no
    /// connection but `own` has it.
    fn free_host(&self, host: &str, own: Option<ConnectionId>) -> Result<String> {
        let host = host.trim().to_owned();
        remote::check_host(&host).map_err(Error::Invalid)?;
        match self.state.connection_to(&host) {
            Some(c) if Some(c.id) != own => Err(Error::Invalid(format!("there is a connection to {host} already"))),
            _ => Ok(host),
        }
    }

    /// Adds a connection to `host`, which has none.
    fn connect_to(&mut self, name: String, host: String, ops: &mut Vec<StoreOp>) -> ConnectionId {
        let id = ConnectionId(self.alloc());
        let connection = SshConnection { id, name, host, created_at: model::now() };
        ops.push(StoreOp::UpsertConnection(connection.clone()));
        self.state.connections.push(connection);
        self.state.sort();
        id
    }

    fn alloc(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn apply(&mut self, cmd: Command, ops: &mut Vec<StoreOp>) -> Result<Outcome> {
        use Command as C;
        match cmd {
            C::CreateProject { name, working_dir, shell, host } => {
                let name = non_empty(&name, "project name")?;
                let host = host.map(|h| h.trim().to_owned()).filter(|h| !h.is_empty());
                if let Some(h) = &host {
                    remote::check_host(h).map_err(Error::Invalid)?;
                    if self.state.connection_to(h).is_none() {
                        self.connect_to(String::new(), h.clone(), ops);
                    }
                }
                let id = ProjectId(self.alloc());
                let sort_order = self.state.projects.iter().map(|p| p.sort_order + 1).max().unwrap_or(0);
                let project = Project {
                    id,
                    name,
                    working_dir,
                    shell: shell.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
                    host,
                    sort_order,
                    active_tab: None,
                    group: None,
                    created_at: model::now(),
                };
                ops.push(StoreOp::UpsertProject(project.clone()));
                self.state.projects.push(project);
                self.state.sort();
                self.create_tab(id, None, None, None, ops)?;
                Ok(Outcome::Project(id))
            }
            C::RenameProject { project, name } => {
                let name = non_empty(&name, "project name")?;
                let p = self.state.project_mut(project).ok_or(Error::NotFound("project"))?;
                p.name = name;
                ops.push(StoreOp::UpsertProject(p.clone()));
                Ok(Outcome::None)
            }
            C::SetProjectDir { project, working_dir } => {
                let changes = !git::same_path(
                    &self.state.project(project).ok_or(Error::NotFound("project"))?.working_dir,
                    &working_dir,
                );
                if changes
                    && self.state.tabs_of(project).any(|tab| tab.working_dir.is_none() && self.tab_has_follow_view(tab))
                {
                    return Err(Error::Invalid(
                        "the project folder cannot change while one of its sessions shows sub-agents".into(),
                    ));
                }
                let p = self.state.project_mut(project).expect("checked");
                p.working_dir = working_dir;
                ops.push(StoreOp::UpsertProject(p.clone()));
                Ok(Outcome::None)
            }
            C::SetProjectShell { project, shell } => {
                let p = self.state.project_mut(project).ok_or(Error::NotFound("project"))?;
                p.shell = shell.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
                ops.push(StoreOp::UpsertProject(p.clone()));
                Ok(Outcome::None)
            }
            C::DeleteProject(project) => {
                if self.state.archived(project).is_some() {
                    self.delete_archived(&[project], ops);
                } else {
                    self.state.project(project).ok_or(Error::NotFound("project"))?;
                    self.take_out(&[project], ops, |core, project, ops| core.delete_listed(project, ops));
                }
                Ok(Outcome::None)
            }
            C::ArchiveProject(project) => {
                self.state.project(project).ok_or(Error::NotFound("project"))?;
                self.archive(&[project], ops);
                Ok(Outcome::None)
            }
            C::RestoreProject(project) => {
                let archived = &self.state.archived(project).ok_or(Error::NotFound("archived project"))?.project;
                // A folder on another computer isn't looked for here.
                let dir = &archived.working_dir;
                if archived.host.is_none() && !dir.is_dir() {
                    return Err(Error::Invalid(format!("{} no longer exists", dir.display())));
                }
                self.restore(&[project], ops)?;
                Ok(Outcome::None)
            }
            C::MoveProject { project, to_index, group } => {
                if let Some(g) = group {
                    self.state.group(g).ok_or(Error::NotFound("group"))?;
                }
                let mut ids: Vec<ProjectId> = self.state.projects.iter().map(|p| p.id).collect();
                reorder(&mut ids, project, to_index).ok_or(Error::NotFound("project"))?;
                self.arrange(ids, &[(project, group)], None, ops)?;
                Ok(Outcome::None)
            }
            C::SelectProject(project) => {
                self.state.project(project).ok_or(Error::NotFound("project"))?;
                self.select_project(Some(project), ops);
                Ok(Outcome::None)
            }

            C::GroupProjects { project, with } => {
                self.state.project(project).ok_or(Error::NotFound("project"))?;
                let joined = self.state.project(with).ok_or(Error::NotFound("project"))?.group;
                if project == with {
                    return Err(Error::Invalid("a project can't be grouped with itself".into()));
                }
                let mut ids: Vec<ProjectId> =
                    self.state.projects.iter().map(|p| p.id).filter(|p| *p != project).collect();
                let at = ids.iter().position(|p| *p == with).expect("listed") + 1;
                ids.insert(at, project);
                let (group, new) = match joined {
                    Some(g) => (g, None),
                    None => {
                        let id = GroupId(self.alloc());
                        let name = NEW_GROUP_NAME.to_owned();
                        (id, Some(ProjectGroup { id, name, collapsed: false, created_at: model::now() }))
                    }
                };
                let outcome = if new.is_some() { Outcome::Group(group) } else { Outcome::None };
                self.arrange(ids, &[(project, Some(group)), (with, Some(group))], new, ops)?;
                Ok(outcome)
            }
            C::MoveGroup { group, to_index } => {
                self.state.group(group).ok_or(Error::NotFound("group"))?;
                let members: Vec<ProjectId> = self.state.projects_in(group).map(|p| p.id).collect();
                let mut ids: Vec<ProjectId> =
                    self.state.projects.iter().map(|p| p.id).filter(|p| !members.contains(p)).collect();
                let at = to_index.min(ids.len());
                ids.splice(at..at, members);
                self.arrange(ids, &[], None, ops)?;
                Ok(Outcome::None)
            }
            C::RenameGroup { group, name } => {
                let name = non_empty(&name, "group name")?;
                let g = self.state.group_mut(group).ok_or(Error::NotFound("group"))?;
                g.name = name;
                ops.push(StoreOp::UpsertGroup(g.clone()));
                Ok(Outcome::None)
            }
            C::SetGroupCollapsed { group, collapsed } => {
                let g = self.state.group_mut(group).ok_or(Error::NotFound("group"))?;
                if g.collapsed != collapsed {
                    g.collapsed = collapsed;
                    ops.push(StoreOp::UpsertGroup(g.clone()));
                }
                Ok(Outcome::None)
            }
            C::ArchiveGroup(group) => {
                self.state.group(group).ok_or(Error::NotFound("group"))?;
                let listed: Vec<ProjectId> = self.state.projects_in(group).map(|p| p.id).collect();
                if listed.is_empty() {
                    return Err(Error::Invalid("the group has no projects in the list".into()));
                }
                self.archive(&listed, ops);
                Ok(Outcome::None)
            }
            C::RestoreGroup(group) => {
                self.state.group(group).ok_or(Error::NotFound("group"))?;
                let found: Vec<ProjectId> = self
                    .state
                    .archived_in(group)
                    .filter(|a| a.project.host.is_some() || a.project.working_dir.is_dir())
                    .map(|a| a.project.id)
                    .collect();
                if found.is_empty() {
                    return Err(Error::Invalid("the group has no archived project whose directory exists".into()));
                }
                self.restore(&found, ops)?;
                Ok(Outcome::None)
            }
            C::DeleteGroup { group, archived } => {
                self.state.group(group).ok_or(Error::NotFound("group"))?;
                if archived {
                    let projects: Vec<ProjectId> = self.state.archived_in(group).map(|a| a.project.id).collect();
                    if projects.is_empty() {
                        return Err(Error::Invalid("the group has no archived projects".into()));
                    }
                    self.delete_archived(&projects, ops);
                } else {
                    let listed: Vec<ProjectId> = self.state.projects_in(group).map(|p| p.id).collect();
                    if listed.is_empty() {
                        return Err(Error::Invalid("the group has no projects in the list".into()));
                    }
                    self.take_out(&listed, ops, |core, project, ops| core.delete_listed(project, ops));
                }
                Ok(Outcome::None)
            }

            C::CreateTab { project, title, working_dir } => {
                self.state.project(project).ok_or(Error::NotFound("project"))?;
                let tab = self.create_tab(project, title, working_dir, None, ops)?;
                Ok(Outcome::Tab(tab))
            }
            C::AddTab { project, title, working_dir, after, follow } => {
                self.state.project(project).ok_or(Error::NotFound("project"))?;
                let tab = self.insert_tab(project, title, working_dir, None, ops)?;
                if let Some(follow) = follow {
                    let pane = self.state.tab(tab).expect("just added").layout.first_pane();
                    let p = self.state.panes.get_mut(&pane).expect("just added");
                    p.follow = Some(follow);
                    ops.push(StoreOp::UpsertPane(p.clone()));
                    // The sessions list says that they work before anyone looks.
                    self.ensure_session(pane, GridSize::default());
                }
                let mut ids: Vec<TabId> = self.state.tabs_of(project).map(|t| t.id).collect();
                if let Some(at) = after.and_then(|a| ids.iter().position(|t| *t == a)) {
                    reorder(&mut ids, tab, at + 1).expect("just added");
                    for (i, id) in ids.iter().enumerate() {
                        let t = self.state.tab_mut(*id).expect("exists");
                        if t.sort_order != i as i64 {
                            t.sort_order = i as i64;
                            ops.push(StoreOp::UpsertTab(t.clone()));
                        }
                    }
                    self.state.sort();
                }
                // A project with no session shows the new one.
                let p = self.state.project_mut(project).expect("checked");
                if p.active_tab.is_none() {
                    p.active_tab = Some(tab);
                    ops.push(StoreOp::UpsertProject(p.clone()));
                    if self.state.selected_project == Some(project) {
                        self.activate_tab(tab);
                    }
                }
                Ok(Outcome::Tab(tab))
            }
            C::FollowTab { tab, follow } => {
                let (panes, working_dir) = {
                    let tab = self.state.tab(tab).ok_or(Error::NotFound("session"))?;
                    (tab.layout.panes(), self.state.tab_working_dir(tab))
                };
                if !git::same_path(&working_dir, &follow.folder) || follow::home(follow.agent, &self.homes).is_none() {
                    return Err(Error::Invalid("the follow view does not match this local session".into()));
                }
                for pane in &panes {
                    let p = self.state.pane(*pane).ok_or(Error::NotFound("terminal"))?;
                    if self.remote_of(*pane).is_some()
                        || self.terminal(*pane).is_some()
                        || p.run.is_some()
                        || p.agent.is_some()
                        || p.keep_running
                    {
                        return Err(Error::Invalid(
                            "only a session with no started terminals or saved state can follow sub-agents".into(),
                        ));
                    }
                    match p.follow.as_ref() {
                        // The same view saved by an earlier run: start its reader
                        // again without selecting it or displacing anything.
                        Some(existing) if existing.as_ref() == follow.as_ref() => {}
                        Some(_) => {
                            return Err(Error::Invalid(
                                "the session already follows sub-agents of another agent or session".into(),
                            ));
                        }
                        None if self.restored.contains(pane) => {
                            return Err(Error::Invalid(
                                "only a session with no started terminals or saved state can follow sub-agents".into(),
                            ));
                        }
                        None => {}
                    }
                }
                for pane in panes {
                    let p = self.state.panes.get_mut(&pane).expect("checked above");
                    p.follow = Some(follow.clone());
                    ops.push(StoreOp::UpsertPane(p.clone()));
                    self.ensure_session(pane, GridSize::default());
                }
                Ok(Outcome::None)
            }
            C::RenameTab { tab, title } => {
                let title = non_empty(&title, "session name")?;
                let t = self.state.tab_mut(tab).ok_or(Error::NotFound("session"))?;
                t.title = title;
                ops.push(StoreOp::UpsertTab(t.clone()));
                Ok(Outcome::None)
            }
            C::SetTabDir { tab, working_dir } => {
                let t = self.state.tab(tab).ok_or(Error::NotFound("session"))?;
                let next = working_dir.filter(|d| !d.as_os_str().is_empty());
                let current = self.state.tab_working_dir(t);
                let next_dir = next
                    .clone()
                    .or_else(|| self.state.project(t.project).map(|project| project.working_dir.clone()))
                    .unwrap_or_else(|| current.clone());
                if self.tab_has_follow_view(t) && !git::same_path(&current, &next_dir) {
                    return Err(Error::Invalid(
                        "a session showing sub-agents cannot change its working directory".into(),
                    ));
                }
                let t = self.state.tab_mut(tab).expect("checked");
                t.working_dir = next;
                ops.push(StoreOp::UpsertTab(t.clone()));
                Ok(Outcome::None)
            }
            C::RelocateTab { tab, working_dir } => {
                let t = self.state.tab(tab).ok_or(Error::NotFound("session"))?;
                if self.state.tab_working_dir(t) == working_dir {
                    return Ok(Outcome::Relocated { left_running: 0 });
                }
                if self.tab_has_follow_view(t) {
                    return Err(Error::Invalid("a session showing sub-agents cannot be relocated".into()));
                }
                let follows_project = self.state.project(t.project).is_some_and(|p| p.working_dir == working_dir);
                let panes = t.layout.panes();
                let t = self.state.tab_mut(tab).expect("checked");
                t.working_dir = (!follows_project).then(|| working_dir.clone());
                ops.push(StoreOp::UpsertTab(t.clone()));

                // Terminals not started yet, or exited, start in the new directory anyway.
                let running: Vec<(PaneId, TerminalHandle)> = panes
                    .iter()
                    .filter_map(|p| Some((*p, self.terminal(*p)?)))
                    .filter(|(_, h)| h.is_running())
                    .collect();
                let shells: Vec<(PaneId, u32)> =
                    running.iter().filter_map(|(p, h)| Some((*p, h.shell_pid()?))).collect();
                let mut idle = detect::idle_shells(&shells);
                // Nothing is lost with one that is only being started, unless
                // it resumes something or shows what a helper kept running.
                idle.extend(running.iter().filter(|(_, h)| h.starts_blank()).map(|(p, _)| *p));
                // A remote one as its host's last scan saw it.
                idle.extend(
                    running.iter().filter(|(_, h)| h.remote().is_some() && h.activity().is_idle()).map(|(p, _)| *p),
                );
                // A command runs where it was made to, whatever it looks like.
                let stay: HashSet<PaneId> = running
                    .iter()
                    .map(|(p, _)| *p)
                    .filter(|p| {
                        !idle.contains(p) || self.state.pane(*p).is_some_and(|p| p.agent.is_some() || p.run.is_some())
                    })
                    .collect();
                // The others forget where their old shell was.
                for pane in panes.iter().filter(|p| !stay.contains(p)) {
                    if let Some(p) = self.state.panes.get_mut(pane)
                        && p.cwd.take().is_some()
                    {
                        ops.push(StoreOp::UpsertPane(p.clone()));
                    }
                }
                for (pane, handle) in running {
                    if !stay.contains(&pane) {
                        let notice = format!("─── moved to {} ───", working_dir.display());
                        self.start_process(pane, &handle, false, Some(&notice));
                    }
                    // Terminals that stay get nothing printed: it would garble a running program's screen.
                }
                let left_running = stay.len();
                tracing::info!(%tab, dir = %working_dir.display(), left_running, "session relocated");
                Ok(Outcome::Relocated { left_running })
            }
            C::DeleteTab(tab) => {
                let project = self.state.tab(tab).ok_or(Error::NotFound("session"))?.project;
                let siblings: Vec<TabId> = self.state.tabs_of(project).map(|t| t.id).collect();
                let index = siblings.iter().position(|t| *t == tab).expect("tab in project");
                self.stop_tab_sessions(tab);
                self.state.panes.retain(|_, p| p.tab != tab);
                for task in self.state.tasks.iter_mut().filter(|t| t.tab == Some(tab)) {
                    task.tab = None; // the database does this via ON DELETE SET NULL
                }
                self.state.tabs.retain(|t| t.id != tab);
                ops.push(StoreOp::DeleteTab(tab));

                let p = self.state.project_mut(project).expect("project exists");
                if p.active_tab == Some(tab) {
                    let next =
                        siblings.get(index + 1).or_else(|| index.checked_sub(1).and_then(|i| siblings.get(i))).copied();
                    p.active_tab = next;
                    ops.push(StoreOp::UpsertProject(p.clone()));
                    if self.state.selected_project == Some(project)
                        && let Some(next) = next
                    {
                        self.activate_tab(next);
                    }
                }
                Ok(Outcome::None)
            }
            C::DeleteAllTabs(project) => {
                self.state.project(project).ok_or(Error::NotFound("project"))?;
                let tabs: Vec<TabId> = self.state.tabs_of(project).map(|t| t.id).collect();
                // All at once: deleting the shown tab by itself shows the
                // next one, starting its terminals just as it goes too.
                for tab in &tabs {
                    self.stop_tab_sessions(*tab);
                }
                self.state.panes.retain(|_, p| !tabs.contains(&p.tab));
                for task in self.state.tasks.iter_mut().filter(|t| t.tab.is_some_and(|t| tabs.contains(&t))) {
                    task.tab = None; // as for one tab, the database does this itself
                }
                self.state.tabs.retain(|t| t.project != project);
                ops.extend(tabs.iter().map(|t| StoreOp::DeleteTab(*t)));

                let p = self.state.project_mut(project).expect("checked");
                if p.active_tab.take().is_some() {
                    ops.push(StoreOp::UpsertProject(p.clone()));
                }
                Ok(Outcome::None)
            }
            C::MoveTab { tab, to_index } => {
                let project = self.state.tab(tab).ok_or(Error::NotFound("session"))?.project;
                let mut ids: Vec<TabId> = self.state.tabs_of(project).map(|t| t.id).collect();
                reorder(&mut ids, tab, to_index).ok_or(Error::NotFound("session"))?;
                for (i, id) in ids.iter().enumerate() {
                    let t = self.state.tab_mut(*id).expect("exists");
                    t.sort_order = i as i64;
                    ops.push(StoreOp::UpsertTab(t.clone()));
                }
                self.state.sort();
                Ok(Outcome::None)
            }
            C::SelectTab(tab) => {
                let project = self.state.tab(tab).ok_or(Error::NotFound("session"))?.project;
                let p = self.state.project_mut(project).expect("project exists");
                if p.active_tab != Some(tab) {
                    p.active_tab = Some(tab);
                    ops.push(StoreOp::UpsertProject(p.clone()));
                }
                if self.state.selected_project != Some(project) {
                    self.state.selected_project = Some(project);
                    ops.push(StoreOp::SelectedProject(Some(project)));
                }
                self.activate_tab(tab);
                Ok(Outcome::None)
            }

            C::SplitPane { pane, axis } => {
                let tab_id = self.state.pane(pane).ok_or(Error::NotFound("pane"))?.tab;
                let new = PaneId(self.alloc());
                let tab = self.state.tab_mut(tab_id).ok_or(Error::NotFound("session"))?;
                if !tab.layout.split(pane, axis, new) {
                    return Err(Error::Invalid("pane is not in its tab layout".into()));
                }
                tab.focused_pane = Some(new);
                ops.push(StoreOp::UpsertTab(tab.clone()));
                let record = Pane {
                    id: new,
                    tab: tab_id,
                    resume_command: None,
                    agent: None,
                    cwd: None,
                    keep_running: false,
                    run: None,
                    follow: None,
                    created_at: model::now(),
                };
                ops.push(StoreOp::UpsertPane(record.clone()));
                self.state.panes.insert(new, record);

                let size = self.terminal(pane).map(|h| h.size()).unwrap_or_default();
                let size = match axis {
                    Axis::Vertical => GridSize { cols: (size.cols / 2).max(2), ..size },
                    Axis::Horizontal => GridSize { rows: (size.rows / 2).max(1), ..size },
                };
                self.ensure_session(new, size);
                Ok(Outcome::Pane(new))
            }
            C::ClosePane(pane) => {
                let tab_id = self.state.pane(pane).ok_or(Error::NotFound("pane"))?.tab;
                let tab = self.state.tab_mut(tab_id).ok_or(Error::NotFound("session"))?;
                if !tab.layout.remove(pane) {
                    return Err(Error::Invalid(
                        "the last terminal of a session cannot be closed; delete the session".into(),
                    ));
                }
                if tab.focused_pane == Some(pane) || !tab.focused_pane.is_some_and(|f| tab.layout.contains(f)) {
                    tab.focused_pane = Some(tab.layout.first_pane());
                }
                ops.push(StoreOp::UpsertTab(tab.clone()));
                ops.push(StoreOp::DeletePane(pane));
                self.state.panes.remove(&pane);
                self.stop_session(pane);
                Ok(Outcome::None)
            }
            C::FocusPane(pane) => {
                let tab_id = self.state.pane(pane).ok_or(Error::NotFound("pane"))?.tab;
                let tab = self.state.tab_mut(tab_id).ok_or(Error::NotFound("session"))?;
                if tab.focused_pane != Some(pane) {
                    tab.focused_pane = Some(pane);
                    ops.push(StoreOp::UpsertTab(tab.clone()));
                }
                Ok(Outcome::None)
            }
            C::SetLayout { tab, mut layout } => {
                let t = self.state.tab_mut(tab).ok_or(Error::NotFound("session"))?;
                let mut a = t.layout.panes();
                let mut b = layout.panes();
                a.sort();
                b.sort();
                if a != b {
                    return Err(Error::Invalid("layout must contain exactly the tab's panes".into()));
                }
                layout.sanitize();
                if t.layout != layout {
                    t.layout = layout;
                    ops.push(StoreOp::UpsertTab(t.clone()));
                }
                Ok(Outcome::None)
            }
            C::SetResumeCommand { pane, command } => {
                let p = self.state.panes.get_mut(&pane).ok_or(Error::NotFound("pane"))?;
                p.resume_command = command.map(|c| c.trim().to_owned()).filter(|c| !c.is_empty());
                ops.push(StoreOp::UpsertPane(p.clone()));
                self.change_resume(pane);
                Ok(Outcome::None)
            }
            C::StartAgent { pane, kind, args } => self.start_agent(pane, kind, args, false, ops),
            C::InstallAgent { pane, kind, args } => self.start_agent(pane, kind, args, true, ops),
            C::StartMythos { pane, permission, task } => self.start_mythos(pane, permission, &task, ops),
            C::ClearAgent(pane) => {
                let p = self.state.panes.get_mut(&pane).ok_or(Error::NotFound("pane"))?;
                let agent = p.agent.take();
                ops.push(StoreOp::UpsertPane(p.clone()));
                if let Some(agent) = agent.filter(|a| a.asks_key) {
                    self.cleared.insert(pane, agent);
                }
                if let Some(h) = self.terminal(pane) {
                    h.set_agent(None);
                }
                self.change_resume(pane);
                Ok(Outcome::None)
            }
            C::SetKeepRunning { pane, on } => {
                let p = self.state.panes.get_mut(&pane).ok_or(Error::NotFound("pane"))?;
                if p.keep_running == on {
                    return Ok(Outcome::None);
                }
                if on && p.run.is_some() {
                    return Err(Error::Invalid(
                        "a terminal that runs a command stops when Terminal Rooster quits".into(),
                    ));
                }
                p.keep_running = on;
                ops.push(StoreOp::UpsertPane(p.clone()));
                tracing::info!(%pane, on, "keep running changed");
                if p.follow.is_some() {
                    // Nothing runs in it: this is for the shell to come.
                    return Ok(Outcome::None);
                }
                if let Some(handle) = self.terminal(pane).filter(|h| h.remote().is_some()) {
                    // It runs under a helper there either way; quitting ends it or not.
                    handle.print_notice(if on {
                        "─── keeps running when Terminal Rooster quits ───"
                    } else {
                        "─── stops when Terminal Rooster quits ───"
                    });
                } else if let Some(handle) = self.terminal(pane) {
                    // Shown elsewhere, the helper isn't this process's to end.
                    if handle.is_shown_elsewhere() {
                        // Before its terminal starts anew, with a helper of its own.
                        let file = host::proto::conn_file(&self.data_dir, pane);
                        handle.later(move |_| end_helper_of(pane, &file));
                    }
                    let notice = if on {
                        "─── keeps running when Terminal Rooster quits ───"
                    } else {
                        "─── stops when Terminal Rooster quits ───"
                    };
                    self.start_process(pane, &handle, true, Some(notice));
                } else if !on && self.remote_of(pane).is_none() {
                    // Its session isn't open: the helper from an earlier run.
                    self.end_helper(pane);
                }
                Ok(Outcome::None)
            }
            C::Run { project, from, spec } => self.run(project, from, spec, ops),
            C::StopRun(pane) => {
                self.state.pane(pane).ok_or(Error::NotFound("pane"))?;
                if let Some(live) = self.runs.get(pane) {
                    live.stop();
                }
                Ok(Outcome::None)
            }
            C::RestartPane(pane) => {
                self.state.pane(pane).ok_or(Error::NotFound("pane"))?;
                let followed = self.stop_following(pane, ops);
                match self.terminal(pane) {
                    Some(handle) => {
                        let notice = (!followed).then_some("─── restarted ───");
                        self.start_process(pane, &handle, true, notice);
                    }
                    None => {
                        self.ensure_session(pane, GridSize::default());
                    }
                }
                Ok(Outcome::None)
            }

            C::CreateTask { project, title, tab } => {
                let title = non_empty(&title, "task title")?;
                self.state.project(project).ok_or(Error::NotFound("project"))?;
                self.check_tab_in_project(tab, project)?;
                let id = TaskId(self.alloc());
                let sort_order = self.state.tasks_of(project).map(|t| t.sort_order + 1).max().unwrap_or(0);
                let task = Task {
                    id,
                    project,
                    tab,
                    title,
                    notes: String::new(),
                    done: false,
                    sort_order,
                    created_at: model::now(),
                    completed_at: None,
                };
                ops.push(StoreOp::UpsertTask(task.clone()));
                self.state.tasks.push(task);
                self.state.sort();
                Ok(Outcome::Task(id))
            }
            C::EditTask { task, title, notes } => {
                let title = non_empty(&title, "task title")?;
                let t = self.state.task_mut(task).ok_or(Error::NotFound("task"))?;
                t.title = title;
                t.notes = notes;
                ops.push(StoreOp::UpsertTask(t.clone()));
                Ok(Outcome::None)
            }
            C::SetTaskDone { task, done } => {
                let t = self.state.task_mut(task).ok_or(Error::NotFound("task"))?;
                t.done = done;
                t.completed_at = done.then(model::now);
                ops.push(StoreOp::UpsertTask(t.clone()));
                Ok(Outcome::None)
            }
            C::AssignTask { task, tab } => {
                let project = self.state.task(task).ok_or(Error::NotFound("task"))?.project;
                self.check_tab_in_project(tab, project)?;
                let t = self.state.task_mut(task).expect("checked");
                t.tab = tab;
                ops.push(StoreOp::UpsertTask(t.clone()));
                Ok(Outcome::None)
            }
            C::MoveTask { task, to_index } => {
                let project = self.state.task(task).ok_or(Error::NotFound("task"))?.project;
                let mut ids: Vec<TaskId> = self.state.tasks_of(project).map(|t| t.id).collect();
                reorder(&mut ids, task, to_index).ok_or(Error::NotFound("task"))?;
                for (i, id) in ids.iter().enumerate() {
                    let t = self.state.task_mut(*id).expect("exists");
                    t.sort_order = i as i64;
                    ops.push(StoreOp::UpsertTask(t.clone()));
                }
                self.state.sort();
                Ok(Outcome::None)
            }
            C::DeleteTask(task) => {
                let before = self.state.tasks.len();
                self.state.tasks.retain(|t| t.id != task);
                if self.state.tasks.len() == before {
                    return Err(Error::NotFound("task"));
                }
                ops.push(StoreOp::DeleteTask(task));
                Ok(Outcome::None)
            }

            C::CreateNote { project, title } => {
                self.state.project(project).ok_or(Error::NotFound("project"))?;
                let title = title
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| new_note_title(self.state.notes_of(project)));
                let id = NoteId(self.alloc());
                let sort_order = self.state.notes_of(project).map(|n| n.sort_order + 1).max().unwrap_or(0);
                let note = Note { id, project, title, text: String::new(), sort_order, created_at: model::now() };
                ops.push(StoreOp::UpsertNote(note.clone()));
                self.state.notes.push(note);
                self.state.sort();
                Ok(Outcome::Note(id))
            }
            C::RenameNote { note, title } => {
                let title = non_empty(&title, "note name")?;
                let n = self.state.note_mut(note).ok_or(Error::NotFound("note"))?;
                n.title = title;
                ops.push(StoreOp::UpsertNote(n.clone()));
                Ok(Outcome::None)
            }
            C::SetNoteText { note, text } => {
                let n = self.state.note_mut(note).ok_or(Error::NotFound("note"))?;
                if n.text != text {
                    n.text = text;
                    ops.push(StoreOp::UpsertNote(n.clone()));
                }
                Ok(Outcome::None)
            }
            C::CloseNote(note) => {
                let before = self.state.notes.len();
                self.state.notes.retain(|n| n.id != note);
                if self.state.notes.len() == before {
                    return Err(Error::NotFound("note"));
                }
                ops.push(StoreOp::DeleteNote(note));
                Ok(Outcome::None)
            }
            C::CloseAllNotes(project) => {
                self.state.project(project).ok_or(Error::NotFound("project"))?;
                let (closed, kept): (Vec<Note>, _) =
                    std::mem::take(&mut self.state.notes).into_iter().partition(|n| n.project == project);
                self.state.notes = kept;
                ops.extend(closed.into_iter().map(|n| StoreOp::DeleteNote(n.id)));
                Ok(Outcome::None)
            }

            C::CreateCommand { project, name, line, folder } => {
                self.state.project(project).ok_or(Error::NotFound("project"))?;
                let (name, line, folder) = command_fields(&name, &line, folder)?;
                let id = RunCommandId(self.alloc());
                let sort_order = self.state.commands_of(project).map(|c| c.sort_order + 1).max().unwrap_or(0);
                let command = RunCommand { id, project, name, line, folder, sort_order, created_at: model::now() };
                ops.push(StoreOp::UpsertCommand(command.clone()));
                self.state.commands.push(command);
                self.state.sort();
                Ok(Outcome::Command(id))
            }
            C::EditCommand { command, name, line, folder } => {
                let (name, line, folder) = command_fields(&name, &line, folder)?;
                let c = self.state.command_mut(command).ok_or(Error::NotFound("command"))?;
                (c.name, c.line, c.folder) = (name, line, folder);
                ops.push(StoreOp::UpsertCommand(c.clone()));
                Ok(Outcome::None)
            }
            C::MoveCommand { command, to_index } => {
                let project = self.state.command(command).ok_or(Error::NotFound("command"))?.project;
                let mut ids: Vec<RunCommandId> = self.state.commands_of(project).map(|c| c.id).collect();
                reorder(&mut ids, command, to_index).ok_or(Error::NotFound("command"))?;
                for (i, id) in ids.iter().enumerate() {
                    let c = self.state.command_mut(*id).expect("exists");
                    c.sort_order = i as i64;
                    ops.push(StoreOp::UpsertCommand(c.clone()));
                }
                self.state.sort();
                Ok(Outcome::None)
            }
            C::DeleteCommand(command) => {
                let before = self.state.commands.len();
                self.state.commands.retain(|c| c.id != command);
                if self.state.commands.len() == before {
                    return Err(Error::NotFound("command"));
                }
                ops.push(StoreOp::DeleteCommand(command));
                Ok(Outcome::None)
            }

            C::AddConnection { name, host } => {
                let host = self.free_host(&host, None)?;
                Ok(Outcome::Connection(self.connect_to(name.trim().to_owned(), host, ops)))
            }
            C::EditConnection { connection, name, host } => {
                let was = self.state.connection(connection).ok_or(Error::NotFound("connection"))?.host.clone();
                let host = self.free_host(&host, Some(connection))?;
                if host != was && self.state.projects_on(&was).next().is_some() {
                    return Err(Error::Invalid(format!("projects are on {was}, so its host can't be changed")));
                }
                let c = self.state.connections.iter_mut().find(|c| c.id == connection).expect("exists");
                (c.name, c.host) = (name.trim().to_owned(), host.clone());
                ops.push(StoreOp::UpsertConnection(c.clone()));
                self.state.sort();
                if host != was {
                    self.remotes.host(&was).disconnect();
                }
                Ok(Outcome::None)
            }
            C::RemoveConnection(connection) => {
                let host = self.state.connection(connection).ok_or(Error::NotFound("connection"))?.host.clone();
                if self.state.projects_on(&host).next().is_some() {
                    return Err(Error::Invalid(format!("projects are on {host}")));
                }
                self.state.connections.retain(|c| c.id != connection);
                ops.push(StoreOp::DeleteConnection(connection));
                self.remotes.host(&host).disconnect();
                Ok(Outcome::None)
            }

            C::SetDefaultShell(shell) => {
                self.state.settings.default_shell = shell.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
                ops.push(StoreOp::Settings(self.state.settings.clone()));
                Ok(Outcome::None)
            }
            C::SetShellIntegration(on) => {
                if self.state.settings.shell_integration != on {
                    self.state.settings.shell_integration = on;
                    ops.push(StoreOp::Settings(self.state.settings.clone()));
                }
                Ok(Outcome::None)
            }
            C::SetGuiValue { key, value } => {
                if self.state.gui.get(&key) != Some(&value) {
                    ops.push(StoreOp::Gui(key.clone(), value.clone()));
                    self.state.gui.insert(key, value);
                }
                Ok(Outcome::None)
            }
        }
    }

    /// [`Command::Run`].
    fn run(
        &mut self,
        project: ProjectId,
        from: Option<TabId>,
        spec: Box<RunSpec>,
        ops: &mut Vec<StoreOp>,
    ) -> Result<Outcome> {
        let p = self.state.project(project).ok_or(Error::NotFound("project"))?;
        if p.host.is_some() {
            return Err(Error::Invalid("commands run only in projects on this computer, for now".into()));
        }
        self.check_tab_in_project(from, project)?;
        if spec.name.trim().is_empty() {
            return Err(Error::Invalid("a command needs a name".into()));
        }
        if !spec.cwd.is_dir() {
            return Err(Error::Invalid(format!("{} doesn't exist", spec.cwd.display())));
        }
        let folder = match from.and_then(|t| self.state.tab(t)) {
            Some(tab) => self.state.tab_working_dir(tab),
            None => p.working_dir.clone(),
        };
        // Its session in that folder, if it has one.
        let s = &self.state;
        let existing = s
            .tabs_of(project)
            .filter(|t| s.tab_working_dir(t) == folder)
            .flat_map(|t| t.layout.panes())
            .find(|pane| s.pane(*pane).and_then(|p| p.run.as_ref()).is_some_and(|r| r.key == spec.key));
        let Some(pane) = existing else {
            tracing::info!(%project, key = %spec.key, "running a command in a new session");
            let name = spec.name.clone();
            let tab = self.create_tab(project, Some(name), Some(folder), Some(spec), ops)?;
            return Ok(Outcome::Tab(tab));
        };
        tracing::info!(%project, %pane, key = %spec.key, "running a command again");
        let record = self.state.panes.get_mut(&pane).expect("found");
        let tab = record.tab;
        record.run = Some(spec);
        ops.push(StoreOp::UpsertPane(record.clone()));
        self.apply(Command::SelectTab(tab), ops)?;
        // Selecting it showed it, not started it: a restored one waits to be run.
        let handle = self.ensure_session(pane, GridSize::default());
        self.start_process(pane, &handle, false, Some("─── restarted ───"));
        Ok(Outcome::Tab(tab))
    }

    fn check_tab_in_project(&self, tab: Option<TabId>, project: ProjectId) -> Result<()> {
        match tab {
            Some(t) if self.state.tab(t).map(|t| t.project) != Some(project) => {
                Err(Error::Invalid("tab belongs to another project".into()))
            }
            _ => Ok(()),
        }
    }

    /// A new tab, selected and started, with one terminal, which runs `run`
    /// if given (else a shell).
    fn create_tab(
        &mut self,
        project: ProjectId,
        title: Option<String>,
        working_dir: Option<PathBuf>,
        run: Option<Box<RunSpec>>,
        ops: &mut Vec<StoreOp>,
    ) -> Result<TabId> {
        let tab_id = self.insert_tab(project, title, working_dir, run, ops)?;
        let p = self.state.project_mut(project).ok_or(Error::NotFound("project"))?;
        p.active_tab = Some(tab_id);
        ops.push(StoreOp::UpsertProject(p.clone()));
        if self.state.selected_project != Some(project) {
            self.state.selected_project = Some(project);
            ops.push(StoreOp::SelectedProject(Some(project)));
        }
        self.activate_tab(tab_id);
        Ok(tab_id)
    }

    /// A new tab at the end of `project`'s, with one terminal, which runs
    /// `run` if given (else a shell). Nothing is selected or started.
    fn insert_tab(
        &mut self,
        project: ProjectId,
        title: Option<String>,
        working_dir: Option<PathBuf>,
        run: Option<Box<RunSpec>>,
        ops: &mut Vec<StoreOp>,
    ) -> Result<TabId> {
        let project_dir = &self.state.project(project).ok_or(Error::NotFound("project"))?.working_dir;
        // The project's own directory is stored as "follow the project".
        let working_dir = working_dir.filter(|d| !d.as_os_str().is_empty() && d != project_dir);
        let tab_id = TabId(self.alloc());
        let pane_id = PaneId(self.alloc());
        let count = self.state.tabs_of(project).count();
        let sort_order = self.state.tabs_of(project).map(|t| t.sort_order + 1).max().unwrap_or(0);
        let title = title
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("Session {}", count + 1));
        let tab = Tab {
            id: tab_id,
            project,
            title,
            working_dir,
            layout: Layout::Pane(pane_id),
            focused_pane: Some(pane_id),
            sort_order,
            created_at: model::now(),
        };
        let pane = Pane {
            id: pane_id,
            tab: tab_id,
            resume_command: None,
            agent: None,
            cwd: None,
            keep_running: false,
            run,
            follow: None,
            created_at: model::now(),
        };
        ops.push(StoreOp::UpsertTab(tab.clone()));
        ops.push(StoreOp::UpsertPane(pane.clone()));
        self.state.tabs.push(tab);
        self.state.panes.insert(pane_id, pane);
        self.state.sort();
        Ok(tab_id)
    }

    fn select_project(&mut self, project: Option<ProjectId>, ops: &mut Vec<StoreOp>) {
        if self.state.selected_project != project {
            self.state.selected_project = project;
            ops.push(StoreOp::SelectedProject(project));
        }
        if let Some(tab) = self.state.active_tab().map(|t| t.id) {
            self.activate_tab(tab);
        }
    }

    /// Puts the projects in the order of `ids` (all of them), moving those
    /// in `regroup` into the given groups, and creates `new` first if some
    /// join it. Refused, with nothing changed, if a group's projects wouldn't
    /// be together. Groups left without projects are deleted.
    fn arrange(
        &mut self,
        ids: Vec<ProjectId>,
        regroup: &[(ProjectId, Option<GroupId>)],
        new: Option<ProjectGroup>,
        ops: &mut Vec<StoreOp>,
    ) -> Result<()> {
        let group_of = |id: ProjectId| match regroup.iter().find(|(p, _)| *p == id) {
            Some((_, g)) => *g,
            None => self.state.project(id).and_then(|p| p.group),
        };
        let groups: Vec<Option<GroupId>> = ids.iter().map(|p| group_of(*p)).collect();
        if !together(&groups) {
            return Err(Error::Invalid("a group's projects have to stay together".into()));
        }
        if let Some(g) = new {
            // Saved before the projects that refer to it.
            ops.push(StoreOp::UpsertGroup(g.clone()));
            self.state.groups.push(g);
        }
        for (i, (id, group)) in ids.iter().zip(groups).enumerate() {
            let p = self.state.project_mut(*id).expect("exists");
            if p.sort_order != i as i64 || p.group != group {
                p.sort_order = i as i64;
                p.group = group;
                ops.push(StoreOp::UpsertProject(p.clone()));
            }
        }
        self.drop_empty_groups(ops);
        self.state.sort();
        Ok(())
    }

    /// Deletes the groups no project is in, listed or archived.
    fn drop_empty_groups(&mut self, ops: &mut Vec<StoreOp>) {
        let s = &self.state;
        let used: HashSet<GroupId> =
            s.projects.iter().map(|p| p.group).chain(s.archived.iter().map(|a| a.project.group)).flatten().collect();
        self.state.groups.retain(|g| {
            if !used.contains(&g.id) {
                ops.push(StoreOp::DeleteGroup(g.id));
            }
            used.contains(&g.id)
        });
    }

    /// Takes listed `projects` out of the list with `take`, which deletes or
    /// archives each. Groups left without projects are deleted. If the
    /// selected project goes, the first after it that stays is selected,
    /// else the last before it.
    fn take_out(
        &mut self,
        projects: &[ProjectId],
        ops: &mut Vec<StoreOp>,
        mut take: impl FnMut(&mut Self, ProjectId, &mut Vec<StoreOp>),
    ) {
        let order: Vec<ProjectId> = self.state.projects.iter().map(|p| p.id).collect();
        for &project in projects {
            take(self, project, ops);
        }
        self.drop_empty_groups(ops);
        if let Some(selected) = self.state.selected_project.filter(|p| projects.contains(p)) {
            let at = order.iter().position(|p| *p == selected).unwrap_or(0);
            let stays = |p: &&ProjectId| !projects.contains(p);
            let next = order[at..].iter().find(stays).or_else(|| order[..at].iter().rev().find(stays)).copied();
            self.select_project(next, ops);
        }
    }

    /// Deletes a listed project; see [`Core::take_out`].
    fn delete_listed(&mut self, project: ProjectId, ops: &mut Vec<StoreOp>) {
        let tabs: Vec<TabId> = self.state.tabs_of(project).map(|t| t.id).collect();
        for tab in &tabs {
            self.stop_tab_sessions(*tab);
        }
        self.state.panes.retain(|_, p| !tabs.contains(&p.tab));
        self.state.tabs.retain(|t| t.project != project);
        self.state.tasks.retain(|t| t.project != project);
        self.state.notes.retain(|n| n.project != project);
        self.state.commands.retain(|c| c.project != project);
        self.state.projects.retain(|p| p.id != project);
        ops.push(StoreOp::DeleteProject(project));
    }

    /// Deletes archived projects, and groups left without projects.
    fn delete_archived(&mut self, projects: &[ProjectId], ops: &mut Vec<StoreOp>) {
        self.state.archived.retain(|a| !projects.contains(&a.project.id));
        ops.extend(projects.iter().map(|p| StoreOp::DeleteProject(*p)));
        self.drop_empty_groups(ops);
    }

    /// Moves listed `projects` into the archive, each with its place in the
    /// list as its `sort_order`, for restoring it there. Their terminals
    /// stop, their scrollback saved first.
    fn archive(&mut self, projects: &[ProjectId], ops: &mut Vec<StoreOp>) {
        // A last look at which conversation each agent is in, as on quitting.
        for (pane, agent) in self.bg.scan_terminals() {
            self.record_agent(pane, agent.as_ref());
        }
        let places: HashMap<ProjectId, usize> =
            self.state.projects.iter().enumerate().map(|(i, p)| (p.id, i)).collect();
        let at = model::now();
        self.take_out(projects, ops, |core, project, ops| {
            let tabs: Vec<TabId> = core.state.tabs_of(project).map(|t| t.id).collect();
            let panes: Vec<PaneId> =
                core.state.panes.values().filter(|p| tabs.contains(&p.tab)).map(|p| p.id).collect();
            core.bg.save_now(&panes);
            for tab in &tabs {
                core.stop_tab_sessions(*tab);
            }
            let p = core.state.project_mut(project).expect("listed");
            p.sort_order = places[&project] as i64;
            ops.push(StoreOp::UpsertProject(p.clone()));
            ops.push(StoreOp::ArchiveProject(project, Some(at)));
            core.state.take_into_archive(project, at);
        });
        tracing::info!(projects = ?projects, "archived");
    }

    /// Puts archived `projects` back in the list, each about where it was
    /// and in its group, and selects the first. Their terminals start as
    /// after a restart: with their saved scrollback and resume commands.
    fn restore(&mut self, projects: &[ProjectId], ops: &mut Vec<StoreOp>) -> Result<()> {
        // In the order they were listed in.
        let mut restoring: Vec<(i64, ProjectId)> =
            projects.iter().filter_map(|p| Some((self.state.archived(*p)?.project.sort_order, *p))).collect();
        restoring.sort();
        for &(was, project) in &restoring {
            let mut ids: Vec<ProjectId> = self.state.projects.iter().map(|p| p.id).collect();
            let groups: Vec<Option<GroupId>> = self.state.projects.iter().map(|p| p.group).collect();
            let archived_at = self.state.take_from_archive(project).expect("archived");
            // An older version may have deleted its group.
            let group = self.state.project(project).and_then(|p| p.group).filter(|g| self.state.group(*g).is_some());
            ids.insert(restore_place(&groups, group, was.max(0) as usize), project);
            if let Err(e) = self.arrange(ids, &[(project, group)], None, ops) {
                self.state.take_into_archive(project, archived_at);
                return Err(e);
            }
            ops.push(StoreOp::ArchiveProject(project, None));
            let tabs: Vec<TabId> = self.state.tabs_of(project).map(|t| t.id).collect();
            self.restored.extend(self.state.panes.values().filter(|p| tabs.contains(&p.tab)).map(|p| p.id));
        }
        tracing::info!(projects = ?projects, "restored from the archive");
        self.select_project(restoring.first().map(|r| r.1), ops);
        Ok(())
    }

    /// Starts the terminals of a tab that are not running yet.
    fn activate_tab(&mut self, tab: TabId) {
        let Some(panes) = self.state.tab(tab).map(|t| t.layout.panes()) else { return };
        for pane in panes {
            self.ensure_session(pane, GridSize::default());
        }
    }

    /// Returns the pane's terminal, creating and starting it if needed.
    fn ensure_session(&mut self, pane: PaneId, size: GridSize) -> TerminalHandle {
        if let Some(h) = self.terminal(pane) {
            return h;
        }
        let handle = TerminalHandle::new(
            pane,
            self.bg.events.clone(),
            self.palette.clone(),
            self.state.settings.scrollback_lines,
            size,
            self.bg.ptys.clone(),
        );
        let restored = self.restored.remove(&pane);
        // All of what they did so far shows again, too. A remote or
        // unsupported record takes the ordinary launch path below: these
        // readers use this computer's files and processes.
        let follow = self
            .state
            .pane(pane)
            .and_then(|p| p.follow.as_deref())
            .filter(|_| self.remote_of(pane).is_none())
            .and_then(|follow| follow::home(follow.agent, &self.homes).map(|home| (follow, home)));
        if let Some((follow, home)) = follow {
            follow::start(follow.clone(), home.to_path_buf(), &handle);
            self.bg.sessions.lock().unwrap().insert(pane, handle.clone());
            return handle;
        }
        // A coding agent shows its conversation again when it resumes, so its
        // terminal starts clean instead of under a copy of its old screen.
        let had_agent = self.state.pane(pane).is_some_and(|p| p.agent.is_some());
        // What a command printed is worth showing, one line as much as more.
        let runs = self.state.pane(pane).is_some_and(|p| p.run.is_some());
        if restored && !had_agent {
            let saved = self.store.reader();
            handle.restore(move || {
                let (data, _) = saved.load_scrollback(pane)?;
                (runs || !session::just_a_prompt(&data)).then(|| session::without_restore_banners(&data))
            });
        }
        // A command isn't run again on its own (it may build and install
        // something): what it printed shows, and it waits to be run.
        if restored && runs {
            handle.set_worth_saving();
            handle.set_ended();
            self.bg.sessions.lock().unwrap().insert(pane, handle.clone());
            return handle;
        }
        handle.set_agent(self.state.pane(pane).and_then(|p| p.agent.as_ref()).map(|a| a.kind));
        if let Some(host) = self.remote_of(pane) {
            // Before it is listed, so no scan takes its shell for one here.
            handle.set_remote(host);
        }
        self.bg.sessions.lock().unwrap().insert(pane, handle.clone());
        // Here a helper is looked for even if this isn't a restart: it may
        // run from before its terminal was last switched over.
        let existing = restored || handle.remote().is_none();
        self.launch(pane, &handle, How { resume: restored, existing, notice: None });
        handle
    }

    /// Whether any terminal of `tab` shows a read-only sub-agent view.
    fn tab_has_follow_view(&self, tab: &Tab) -> bool {
        tab.layout.panes().into_iter().any(|pane| self.state.pane(pane).is_some_and(|pane| pane.follow.is_some()))
    }

    /// What a terminal is to follow to show the work that the sub-agents of
    /// the agent in `pane` do in `folder`. `None` when there is no telling:
    /// for agents other than Claude Code, Antigravity or Mistral Vibe, and on
    /// a remote host. See [`Self::follow_choice`] when an unresolved supported
    /// agent must not be mistaken for an ordinary shell.
    pub fn sub_agents_of(&self, pane: PaneId, folder: &std::path::Path) -> Option<Follow> {
        match self.follow_choice(pane, folder) {
            FollowChoice::Follow(follow) => Some(follow),
            FollowChoice::OrdinaryShell | FollowChoice::Unresolved(_) => None,
        }
    }

    /// What opening a session in `folder` should do for the agent in `pane`:
    /// follow a resolved supported session, use an ordinary shell, or wait for
    /// a live supported agent to reveal the session it is in now.
    pub fn follow_choice(&self, pane: PaneId, folder: &std::path::Path) -> FollowChoice {
        if self.remote_of(pane).is_some() {
            return FollowChoice::OrdinaryShell;
        }
        let recorded = self.state.pane(pane).and_then(|pane| pane.agent.clone());
        let vibe_recorded = recorded.as_ref().is_some_and(|agent| agent.kind == AgentKind::Vibe);
        // Vibe's /clear keeps the process but changes its session id. Prefer
        // what is alive now, including an unsupported replacement, over a
        // stale Vibe record. Other agents keep their recorded-first behavior.
        let live = if vibe_recorded { self.live_agent(pane) } else { None };
        if vibe_recorded && let Some(observed) = live.as_ref() {
            return self.observed_choice(observed, folder);
        }
        if let Some(agent) = recorded {
            if follow::home(agent.kind, &self.homes).is_none() {
                return FollowChoice::OrdinaryShell;
            }
            if let Some(session) = agent.session_id {
                return FollowChoice::Follow(Follow { agent: agent.kind, folder: folder.to_path_buf(), session });
            }
            if vibe_recorded {
                // A Vibe record without an id and without a live observation
                // cannot be followed: retry instead of silently opening a
                // shell in its place.
                return FollowChoice::Unresolved(AgentKind::Vibe);
            }
        }
        // Antigravity's conversation id and agents started by hand are
        // discovered on periodic scans; if the agent calls before the next
        // tick, inspect live terminals right away. A recorded Vibe already
        // scanned above; no live agent then leaves its record as a fallback.
        let observed = if vibe_recorded { live } else { self.live_agent(pane) };
        match observed {
            Some(observed) => self.observed_choice(&observed, folder),
            None if vibe_recorded => FollowChoice::Unresolved(AgentKind::Vibe),
            None => FollowChoice::OrdinaryShell,
        }
    }

    fn live_agent(&self, pane: PaneId) -> Option<ObservedAgent> {
        let shells: Vec<(PaneId, u32)> =
            self.bg.sessions.lock().unwrap().values().filter_map(|h| Some((h.pane(), h.shell_pid()?))).collect();
        if !shells.iter().any(|(p, _)| *p == pane) {
            return None;
        }
        detect::Detector::new(self.homes.clone())
            .scan(&shells)
            .into_iter()
            .find_map(|(p, agent)| (p == pane).then_some(agent).flatten())
    }

    fn observed_choice(&self, observed: &ObservedAgent, folder: &std::path::Path) -> FollowChoice {
        if follow::home(observed.kind, &self.homes).is_none() {
            return FollowChoice::OrdinaryShell;
        }
        match &observed.session_id {
            Some(session) => FollowChoice::Follow(Follow {
                agent: observed.kind,
                folder: folder.to_path_buf(),
                session: session.clone(),
            }),
            None if observed.kind == AgentKind::Vibe => FollowChoice::Unresolved(AgentKind::Vibe),
            None => FollowChoice::OrdinaryShell,
        }
    }

    /// Has the pane run a shell again, once one is started, instead of
    /// showing sub-agents. Returns whether it showed them.
    fn stop_following(&mut self, pane: PaneId, ops: &mut Vec<StoreOp>) -> bool {
        let Some(p) = self.state.panes.get_mut(&pane).filter(|p| p.follow.is_some()) else { return false };
        p.follow = None;
        ops.push(StoreOp::UpsertPane(p.clone()));
        if let Some(handle) = self.terminal(pane) {
            handle.stop_following();
        }
        true
    }

    /// What it takes to start a pane's program (see [`Starter`]).
    fn starter(&self, pane: PaneId) -> Option<Starter> {
        let record = self.state.pane(pane)?;
        let tab = self.state.tab(record.tab)?;
        Some(Starter {
            pane: record.clone(),
            project: self.state.project(tab.project)?.clone(),
            dir: self.state.tab_working_dir(tab),
            settings: self.state.settings.clone(),
            data_dir: self.data_dir.clone(),
            instance: self.instance.clone(),
            homes: self.homes.clone(),
            host: self.host.clone(),
            integration: self.integration.clone(),
        })
    }

    /// Has the pane's program start, in place of what runs in its terminal,
    /// on the terminal's own thread: it waits for the disk.
    fn launch(&mut self, pane: PaneId, handle: &TerminalHandle, how: How) {
        let Some(starter) = self.starter(pane) else { return };
        // What ran stops first: what it still sent would land below the
        // notice, or over it.
        handle.shutdown();
        let start_as = starter.start_as(&how);
        if let Some(host) = handle.remote().cloned() {
            handle.set_resume(start::remote_resume(&starter.pane));
            handle.start(start_as, move |start| starter.start_there(start, how, host));
            return;
        }
        let live = starter.pane.run.as_ref().map(|run| {
            handle.set_worth_saving();
            self.runs.start(run, handle, self.bg.events.clone())
        });
        let follows = live.clone();
        let run = handle.start(start_as, move |start| starter.start_here(start, how, follows));
        if let Some(live) = live {
            live.started(Some(run));
        }
    }

    /// Ends the helper of a pane, if one runs, whether this process shows
    /// its terminal or not (it may be shown elsewhere, or not shown yet).
    fn end_helper(&self, pane: PaneId) {
        let file = host::proto::conn_file(&self.data_dir, pane);
        std::thread::spawn(move || end_helper_of(pane, &file));
    }

    /// How helper processes are started, if they can be.
    pub fn host_command(&self) -> Option<&HostCommand> {
        self.host.as_ref()
    }

    /// Shows a terminal here again that is shown elsewhere (see
    /// [`Event::ShownElsewhere`]). The other client lets go.
    pub fn bring_back(&mut self, pane: PaneId) {
        let Some(handle) = self.terminal(pane) else { return };
        if handle.take_back() {
            tracing::info!(%pane, "bringing a terminal back");
            return;
        }
        let file = host::proto::conn_file(&self.data_dir, pane);
        let asks_key = self.agent_asks_key(pane);
        let start_as = StartAs { asks_key: asks_key == Some(true), reattaches: true, ..StartAs::default() };
        handle.start(start_as, move |start| {
            let existing = host::proto::read_conn(&file).map(|info| (file.clone(), info));
            tracing::info!(%pane, found = existing.is_some(), "bringing a terminal back");
            if !start.attach_host(HostPlan { existing, steal: true, start: None, asks_key }) {
                start::end_if_closed(start, pane, &file);
            }
        });
    }

    /// Ends the helpers of terminals that no longer keep running (their
    /// pane was deleted, or switched over while TerminalRooster was down).
    fn end_stray_helpers(&self) {
        let Ok(entries) = std::fs::read_dir(host::proto::hosts_dir(&self.data_dir)) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if name.ends_with(".tmp") {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let Some(id) = name.strip_suffix(".json").and_then(|id| id.parse().ok()) else { continue };
            let pane = PaneId(id);
            // Not `keeps_running`: without a way to start helpers, those
            // that run are still shown.
            if !self.state.pane(pane).is_some_and(|p| p.keep_running) {
                tracing::info!(%pane, "a terminal helper runs for a terminal that doesn't keep running");
                self.end_helper(pane);
            }
        }
    }

    /// [`Command::StartAgent`], and with `install` [`Command::InstallAgent`].
    fn start_agent(
        &mut self,
        pane: PaneId,
        kind: AgentKind,
        args: String,
        install: bool,
        ops: &mut Vec<StoreOp>,
    ) -> Result<Outcome> {
        self.state.pane(pane).ok_or(Error::NotFound("pane"))?;
        self.stop_following(pane, ops);
        let handle = self.ensure_session(pane, GridSize::default());
        if handle.may_reattach() {
            // It would be typed into whatever runs there.
            return Err(Error::Invalid(
                "this terminal may still be running something, which isn't shown yet; try again in a moment".into(),
            ));
        }
        // A shell that asks for an API key would take the line for that.
        let asks = handle.asks_for_key();
        let fresh = asks || !handle.is_running();
        if fresh {
            self.start_process(pane, &handle, false, asks.then_some("─── restarted ───"));
        }
        let session = AgentSession::new(kind, args);
        tracing::info!(%pane, agent = kind.as_str(), session = ?session.session_id, install, "starting agent");
        let mut line = session.launch_command();
        let shell = match self.remote_of(pane) {
            Some(host) => self.remote_install_shell(pane, &host),
            None => self.pane_shell(pane).as_ref().and_then(agent::install::InstallShell::of),
        };
        if install && let Some(shell) = shell {
            line = agent::install::install_line(kind, shell, &line);
        }
        if fresh {
            handle.type_soon(line)
        } else {
            handle.type_line(&line)
        }
        handle.set_agent(Some(kind));
        let p = self.state.panes.get_mut(&pane).expect("checked");
        p.agent = Some(session);
        ops.push(StoreOp::UpsertPane(p.clone()));
        self.sync_resume(pane);
        Ok(Outcome::None)
    }

    /// [`Command::StartMythos`].
    fn start_mythos(
        &mut self,
        pane: PaneId,
        permission: agent::key::Permission,
        task: &str,
        ops: &mut Vec<StoreOp>,
    ) -> Result<Outcome> {
        self.state.pane(pane).ok_or(Error::NotFound("pane"))?;
        if agent::key::too_long(task) {
            return Err(Error::Invalid(format!("the task is longer than {} characters", agent::key::MAX_TASK)));
        }
        let args = agent::key::mythos_args(permission);
        let session = AgentSession { asks_key: true, ..AgentSession::new(AgentKind::Claude, args) };
        tracing::info!(%pane, ?permission, session = ?session.session_id, "starting Mythos");
        let task = session.session_id.as_deref().and_then(|id| agent::key::Task::new(&self.data_dir, id, task));
        let starter = self.starter(pane).ok_or(Error::NotFound("pane"))?;
        let file = task.as_ref().map(|t| t.file.as_path());
        let line = starter.ask_line(&session.launch_command(), file)?;
        self.stop_following(pane, ops);
        let handle = self.ensure_session(pane, GridSize::default());
        if !handle.is_running() {
            self.start_process(pane, &handle, false, None);
        }
        // Its session was made for it, so the shell has only just started.
        handle.expect_key_question();
        let run = handle.run_id();
        // Kept at once: quitting waits for that, not for the terminal.
        let (kept, hears) = mpsc::channel();
        self.keeping.retain(|thread| !thread.is_finished());
        self.keeping.push(std::thread::spawn(move || {
            let _ = kept.send(task.map_or(Ok(()), |t| t.keep()));
        }));
        let events = self.bg.events.clone();
        handle.later(move |terminal| {
            let kept = hears.recv().unwrap_or_else(|_| Err(std::io::Error::other("saving it stopped")));
            // Not into what was started in its place meanwhile.
            let Some(run) = run.filter(|_| terminal.run_id() == run) else { return };
            match kept {
                Ok(()) => terminal.type_soon_into(run, line),
                Err(e) => {
                    tracing::warn!(%pane, error = %e, "could not keep a session's task");
                    terminal.expect_no_key_question();
                    terminal.print_notice(&format!("could not save the task, so Claude Code isn't started: {e}"));
                    // Nor is it to be started again without its task.
                    let _ = events.try_send(Event::AgentObserved { pane, agent: None });
                }
            }
        });
        handle.set_agent(Some(AgentKind::Claude));
        let p = self.state.panes.get_mut(&pane).expect("checked");
        p.agent = Some(session);
        ops.push(StoreOp::UpsertPane(p.clone()));
        Ok(Outcome::None)
    }

    /// Whether the pane's agent gets an API key its terminal asks for; `None`
    /// without an agent.
    fn agent_asks_key(&self, pane: PaneId) -> Option<bool> {
        Some(self.state.pane(pane)?.agent.as_ref()?.asks_key)
    }

    /// How the shell of a project's terminals asks for an API key, or why it
    /// can't (that of a project on another computer can't).
    pub fn key_shell(&self, project: ProjectId) -> Result<agent::key::KeyShell> {
        let p = self.state.project(project).ok_or(Error::NotFound("project"))?;
        let (shell, _) = start::key_shell(p, &self.project_shell(project), self.integration.as_deref())?;
        Ok(shell)
    }

    /// The shell agents are installed from in `pane`'s terminal on `host`,
    /// if they can be. A host's shell is taken for a POSIX one, as its
    /// terminals are, unless the host runs Windows: there it is the
    /// project's shell, or else the one the host starts by itself.
    fn remote_install_shell(&self, pane: PaneId, host: &RemoteHost) -> Option<agent::install::InstallShell> {
        if !host.is_windows() {
            return Some(agent::install::InstallShell::POSIX);
        }
        let tab = self.state.tab(self.state.pane(pane)?.tab)?;
        let named = self.state.project(tab.project)?.shell.as_deref().and_then(session::shell::split_command_line);
        let program = named.map(|shell| shell.program).or_else(|| host.default_shell())?;
        agent::install::InstallShell::of_windows_host(&program)
    }

    /// The shell a project's terminals start, which runs its commands too
    /// (see [`run::list`]).
    pub fn project_shell(&self, project: ProjectId) -> session::shell::ShellCommand {
        let named = self.state.project(project).and_then(|p| p.shell.as_deref());
        session::shell::resolve(named, self.state.settings.default_shell.as_deref())
    }

    /// The shell `pane`'s terminal starts.
    fn pane_shell(&self, pane: PaneId) -> Option<session::shell::ShellCommand> {
        Some(self.starter(pane)?.shell())
    }

    /// Opens a terminal that belongs to no project: it is not saved, not
    /// restored and not checked for agents. `command` is typed into its shell
    /// once it has started (e.g. `codex`). Close it with [`Core::close_scratch_terminal`].
    pub fn open_scratch_terminal(&mut self, cwd: &std::path::Path, command: Option<&str>) -> TerminalHandle {
        let handle = self.new_scratch(GridSize::default());
        let pane = handle.pane();
        let spec = SpawnSpec {
            shell: session::shell::resolve(None, self.state.settings.default_shell.as_deref()),
            cwd: cwd.to_path_buf(),
            env: base_env(),
            raw_args: false,
        };
        handle.start(StartAs::default(), move |start| start::start_or_say(start, &spec, None));
        if let Some(command) = command {
            handle.type_soon(command.to_owned());
        }
        self.scratch.insert(pane, handle.clone());
        handle
    }

    /// Runs `command` itself, without a shell, in a terminal that belongs to
    /// no project (as [`Core::open_scratch_terminal`] does), with `env` added
    /// to the usual environment. Programs such as an editor end the terminal
    /// when they quit: [`Event::ProcessExited`] says so (with no exit code for
    /// one that couldn't be started), and then the terminal is closed with
    /// [`Core::close_scratch_terminal`].
    pub fn open_program_terminal(
        &mut self,
        cwd: &std::path::Path,
        command: session::shell::ShellCommand,
        env: Vec<(String, String)>,
        size: GridSize,
    ) -> TerminalHandle {
        let handle = self.new_scratch(size);
        let mut all = base_env();
        all.extend(env);
        tracing::info!(pane = %handle.pane(), program = %command.program, cwd = %cwd.display(), "starting program");
        let spec = SpawnSpec { shell: command, cwd: cwd.to_path_buf(), env: all, raw_args: false };
        handle.start(StartAs::default(), move |start| start::start_or_say(start, &spec, None));
        self.scratch.insert(handle.pane(), handle.clone());
        handle
    }

    /// A terminal for [`Core::open_scratch_terminal`] and the like, with nothing running yet.
    fn new_scratch(&mut self, size: GridSize) -> TerminalHandle {
        let pane = PaneId(-self.next_scratch);
        self.next_scratch += 1;
        TerminalHandle::new(
            pane,
            self.bg.events.clone(),
            self.palette.clone(),
            self.state.settings.scrollback_lines,
            size,
            self.bg.ptys.clone(),
        )
    }

    /// Stops a terminal opened with [`Core::open_scratch_terminal`].
    pub fn close_scratch_terminal(&mut self, pane: PaneId) {
        if let Some(h) = self.scratch.remove(&pane) {
            h.shutdown();
        }
    }

    /// Starts the pane's shell, ending what ran in the terminal before.
    /// `resume`: types the pane's resume command (its agent's, say) once
    /// the shell runs. `notice`: printed first, below what ran before.
    fn start_process(&mut self, pane: PaneId, handle: &TerminalHandle, resume: bool, notice: Option<&str>) {
        self.launch(pane, handle, How { resume, existing: false, notice: notice.map(str::to_owned) });
    }

    fn stop_session(&mut self, pane: PaneId) {
        self.runs.remove(pane);
        let handle = self.bg.sessions.lock().unwrap().remove(&pane);
        if let Some(h) = &handle {
            h.shutdown();
        }
        let remote = handle.as_ref().and_then(|h| h.remote().cloned()).or_else(|| self.remote_of(pane));
        if let Some(host) = remote {
            // Also when it wasn't shown in this run: its helper there may run.
            std::thread::spawn(move || {
                let _ = host.call_if_up::<()>(Request::EndTerminals(vec![pane]), Duration::from_secs(10));
            });
        } else if handle.is_none_or(|h| h.is_shown_elsewhere()) {
            // A helper this process doesn't show is ended through its file.
            self.end_helper(pane);
        }
        self.restored.remove(&pane);
    }

    fn stop_tab_sessions(&mut self, tab: TabId) {
        let panes: Vec<PaneId> = self.state.panes.values().filter(|p| p.tab == tab).map(|p| p.id).collect();
        for pane in panes {
            self.stop_session(pane);
        }
    }
}

impl Core {
    /// Saves all scrollback, commits pending writes and stops every terminal.
    /// Idempotent; also run on drop. The core should not be used afterwards.
    pub fn shutdown(&mut self) {
        let Some((stop, thread)) = self.autosave.take() else { return };
        tracing::info!(terminals = self.bg.sessions.lock().unwrap().len(), "shutting down; saving scrollback");
        let _ = stop.send(());
        let _ = thread.join();
        if let Some((stop, thread)) = self.resources.take() {
            let _ = stop.send(());
            let _ = thread.join();
        }
        // Last look at what runs where, while the agents are still alive.
        for (pane, agent) in self.bg.scan_terminals() {
            self.record_agent(pane, agent.as_ref());
        }
        codex_hook::set_running(&self.data_dir, false);
        for thread in self.keeping.drain(..) {
            let _ = thread.join();
        }
        self.bg.save_dirty(true);
        self.store.flush();
        // Terminals under helpers run on; the next start shows them again.
        // Remote ones run under helpers anyway: those that don't keep
        // running end now.
        let mut ending: HashMap<String, (RemoteHost, Vec<PaneId>)> = HashMap::new();
        for h in self.bg.sessions.lock().unwrap().drain().map(|(_, h)| h) {
            match h.remote() {
                Some(host) if !self.state.pane(h.pane()).is_some_and(|p| p.keep_running) => {
                    h.shutdown();
                    ending.entry(host.name().to_owned()).or_insert_with(|| (host.clone(), Vec::new())).1.push(h.pane());
                }
                _ => h.detach(),
            }
        }
        for (host, panes) in ending.into_values() {
            let _ = host.call_if_up::<()>(Request::EndTerminals(panes), Duration::from_secs(3));
        }
        for host in self.remotes.all() {
            host.disconnect();
        }
        for (_, h) in self.scratch.drain() {
            h.shutdown();
        }
        // Their threads close the terminals, and end shells closing left
        // running; this process may exit right after.
        let deadline = Instant::now() + PTY_CLOSE_WAIT;
        while self.bg.ptys.load(std::sync::atomic::Ordering::Acquire) > 0 {
            if Instant::now() >= deadline {
                tracing::warn!("terminals still closing at shutdown");
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// How long [`Core::shutdown`] waits for the terminals to close, longer
/// than a closed terminal's shell gets to exit.
const PTY_CLOSE_WAIT: Duration = Duration::from_secs(7);

impl Drop for Core {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Ends the helper whose connection `file` holds, if there is one.
fn end_helper_of(pane: PaneId, file: &std::path::Path) {
    let Some(info) = host::proto::read_conn(file) else { return };
    tracing::info!(%pane, helper = info.pid, "ending the terminal's helper");
    if let Err(e) = host::client::end(&info) {
        tracing::debug!(%pane, error = %e, "could not end the terminal's helper (gone already?)");
        host::proto::remove_conn_of(file, info.pid);
    }
}

/// Identifies this Terminal Rooster to remote hosts (see
/// [`remote::wire::ClientHello::client`]): made once, kept in the data directory.
fn client_id(data_dir: &std::path::Path) -> String {
    let file = data_dir.join("remote-client-id");
    if let Ok(id) = std::fs::read_to_string(&file)
        && !id.trim().is_empty()
    {
        return id.trim().to_owned();
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    if let Err(e) = std::fs::write(&file, &id) {
        tracing::warn!(error = %e, "could not save this computer's id for remote hosts");
    }
    id
}

/// Environment every terminal gets.
fn base_env() -> HashMap<String, String> {
    let mut env = base_env_with(|k| std::env::var_os(k).is_some());
    let path = terminal_path();
    // An agent installed while Terminal Rooster runs is found right away,
    // also in the terminal that installed it (see `agent::install`).
    let path = agent::install::path_with_install_dirs(&path, &agent::install::install_dirs()).unwrap_or(path);
    if let Ok(path) = path.into_string() {
        env.insert("PATH".to_owned(), path);
    }
    env
}

/// `PATH` as terminals get it: without the folders cargo adds (see
/// [`without_cargo_build_dirs`]).
pub(crate) fn terminal_path() -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let exe = std::env::current_exe().ok();
    exe.and_then(|exe| without_cargo_build_dirs(&path, &exe)).unwrap_or(path)
}

/// `path` without the folders `cargo run` and `cargo test` put in front of
/// it, those of build scripts' native libraries, when `exe` runs from a
/// cargo target folder; `None` when it has none. whisper.cpp's build alone
/// adds some 16,000 characters, more than cmd.exe takes (it then finds no
/// programs), and none of them belong in a user's shell.
fn without_cargo_build_dirs(path: &std::ffi::OsStr, exe: &std::path::Path) -> Option<std::ffi::OsString> {
    // The profile folder (target/debug) holds cargo's lock file.
    let profile = exe.ancestors().find(|a| a.join(".cargo-lock").is_file())?;
    let key = |p: &std::path::Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.trim_end_matches('/');
        if cfg!(windows) { s.to_ascii_lowercase() } else { s.to_owned() }
    };
    let build = key(&profile.join("build")) + "/";
    let dirs: Vec<PathBuf> = std::env::split_paths(path).collect();
    let kept: Vec<&PathBuf> = dirs.iter().filter(|d| !(key(d) + "/").starts_with(&build)).collect();
    if kept.len() == dirs.len() {
        return None;
    }
    std::env::join_paths(kept).ok()
}

fn base_env_with(is_set: impl Fn(&str) -> bool) -> HashMap<String, String> {
    let mut env = HashMap::new();
    set_term(&mut env, cfg!(windows));
    env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
    env.insert("TERM_PROGRAM".to_owned(), "terminalrooster".to_owned());
    // Antigravity (`agy`) probes OSC 7501 with `OSC 7501;?` before emitting
    // status updates, and Windows ConPTY drops OSC replies sent back on the
    // PTY input stream. Tell it this terminal reads OSC 7501 unless the user
    // already set the variable (e.g. `AGY_CLI_OSC7501=off`). Mistral Vibe
    // needs no equivalent: it skips the probe on Windows and emits regardless.
    if !is_set("AGY_CLI_OSC7501") {
        env.insert("AGY_CLI_OSC7501".to_owned(), "on".to_owned());
    }
    env
}

/// Gives a terminal's environment the `TERM` for the computer its program
/// runs on, which may not be this one. `windows`: that computer runs
/// Windows, where programs know their terminal without it.
pub(crate) fn set_term(env: &mut HashMap<String, String>, windows: bool) {
    if windows {
        env.remove("TERM");
    } else {
        env.insert("TERM".to_owned(), "xterm-256color".to_owned());
    }
}

/// A command's name, line and folder as kept: trimmed, the folder relative
/// and inside the session's (`None` for the session's own).
fn command_fields(name: &str, line: &str, folder: Option<PathBuf>) -> Result<(String, String, Option<PathBuf>)> {
    let name = non_empty(name, "command name")?;
    let line = non_empty(line, "command line")?;
    let folder = folder
        .map(|f| PathBuf::from(f.to_string_lossy().trim()))
        .filter(|f| !f.as_os_str().is_empty() && f != std::path::Path::new("."));
    if let Some(f) = &folder
        && (f.has_root()
            || f.is_absolute()
            || f.components().any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)))
    {
        return Err(Error::Invalid(format!("{} isn't a folder inside the session's", f.display())));
    }
    Ok((name, line, folder))
}

fn non_empty(s: &str, what: &str) -> Result<String> {
    let s = s.trim();
    if s.is_empty() { Err(Error::Invalid(format!("{what} cannot be empty"))) } else { Ok(s.to_owned()) }
}

fn reorder<T: PartialEq + Copy>(ids: &mut Vec<T>, id: T, to: usize) -> Option<()> {
    let from = ids.iter().position(|x| *x == id)?;
    let item = ids.remove(from);
    ids.insert(to.min(ids.len()), item);
    Some(())
}

/// Whether each group's projects are next to each other, given the group of
/// each project in list order.
fn together(groups: &[Option<GroupId>]) -> bool {
    let mut passed = HashSet::new();
    let mut current = None;
    for &g in groups {
        if g != current {
            passed.extend(current);
            if g.is_some_and(|g| passed.contains(&g)) {
                return false;
            }
            current = g;
        }
    }
    true
}

/// Where a project restored from the archive goes in a list whose projects
/// are in `groups`: at `was`, its place when it was archived, if that is
/// among its group's projects (when the list has some) or between groups;
/// else as near as that allows.
fn restore_place(groups: &[Option<GroupId>], group: Option<GroupId>, was: usize) -> usize {
    let was = was.min(groups.len());
    if let Some(g) = group
        && let Some(first) = groups.iter().position(|x| *x == Some(g))
    {
        let last = groups.iter().rposition(|x| *x == Some(g)).expect("found");
        return was.clamp(first, last + 1);
    }
    // Not between two projects of a group, but past them.
    let mut at = was;
    while at > 0 && at < groups.len() && groups[at].is_some() && groups[at - 1] == groups[at] {
        at += 1;
    }
    at
}

fn max_id(s: &AppState) -> i64 {
    let p = s.projects.iter().map(|x| x.id.0);
    let g = s.groups.iter().map(|x| x.id.0);
    let t = s.tabs.iter().map(|x| x.id.0);
    let pa = s.panes.keys().map(|x| x.0);
    let ta = s.tasks.iter().map(|x| x.id.0);
    let n = s.notes.iter().map(|x| x.id.0);
    let c = s.commands.iter().map(|x| x.id.0).chain(s.connections.iter().map(|x| x.id.0));
    let a = s.archived.iter().flat_map(|a| {
        let ids = a.tabs.iter().map(|x| x.id.0).chain(a.panes.iter().map(|x| x.id.0));
        let ids = ids.chain(a.tasks.iter().map(|x| x.id.0)).chain(a.notes.iter().map(|x| x.id.0));
        let ids = ids.chain(a.commands.iter().map(|x| x.id.0));
        std::iter::once(a.project.id.0).chain(ids)
    });
    p.chain(g).chain(t).chain(pa).chain(ta).chain(n).chain(c).chain(a).max().unwrap_or(0)
}

/// Gives the hosts of projects a connection where they have none: those of
/// projects made before there were connections, or by an older version since.
/// Returns the writes that keep them.
fn adopt_hosts(state: &mut AppState, next_id: &mut i64) -> Vec<StoreOp> {
    let projects = state.projects.iter().chain(state.archived.iter().map(|a| &a.project));
    let hosts: std::collections::BTreeSet<String> =
        projects.filter_map(|p| p.host.clone()).filter(|h| state.connection_to(h).is_none()).collect();
    let mut ops = Vec::new();
    for host in hosts {
        tracing::info!(host, "a host of projects gets a connection");
        let id = ConnectionId(*next_id);
        *next_id += 1;
        let connection = SshConnection { id, name: String::new(), host, created_at: model::now() };
        ops.push(StoreOp::UpsertConnection(connection.clone()));
        state.connections.push(connection);
    }
    state.sort();
    ops
}

/// "Note N", with the lowest N none of `notes` is named.
fn new_note_title<'a>(notes: impl Iterator<Item = &'a Note>) -> String {
    let taken: HashSet<&str> = notes.map(|n| n.title.as_str()).collect();
    (1..).map(|n| format!("Note {n}")).find(|t| !taken.contains(t.as_str())).expect("a free number")
}

/// Fixes saved state that does not hang together (e.g. after a crash between
/// writes or a manual database edit). Returns the writes that persist the fixes.
fn repair(state: &mut AppState, next_id: &mut i64) -> Vec<StoreOp> {
    // Archived projects are repaired with the others, so that they are whole
    // when they come back.
    let archived: Vec<(ProjectId, i64)> = state.archived.iter().map(|a| (a.project.id, a.archived_at)).collect();
    for (project, _) in &archived {
        state.take_from_archive(*project);
    }
    let mut ops = Vec::new();
    let project_ids: HashSet<ProjectId> = state.projects.iter().map(|p| p.id).collect();
    state.tabs.retain(|t| project_ids.contains(&t.project));
    let tab_ids: HashSet<TabId> = state.tabs.iter().map(|t| t.id).collect();
    state.panes.retain(|_, p| tab_ids.contains(&p.tab));

    for tab in &mut state.tabs {
        let mut owned: Vec<PaneId> = state.panes.values().filter(|p| p.tab == tab.id).map(|p| p.id).collect();
        owned.sort();
        let before = tab.clone();
        let leaves = tab.layout.panes();
        let unique: HashSet<PaneId> = leaves.iter().copied().collect();
        let valid = unique.len() == leaves.len() && leaves.iter().all(|l| owned.contains(l));
        if !valid {
            if let Some(l) = Layout::chain(&owned) {
                tab.layout = l;
            }
        } else {
            for p in owned.iter().filter(|p| !unique.contains(p)) {
                let last = *tab.layout.panes().last().expect("non-empty");
                tab.layout.split(last, Axis::Vertical, *p);
            }
        }
        if owned.is_empty() {
            let id = PaneId(*next_id);
            *next_id += 1;
            let pane = Pane {
                id,
                tab: tab.id,
                resume_command: None,
                agent: None,
                cwd: None,
                keep_running: false,
                run: None,
                follow: None,
                created_at: model::now(),
            };
            state.panes.insert(id, pane.clone());
            tab.layout = Layout::Pane(id);
            ops.push(StoreOp::UpsertTab(tab.clone()));
            ops.push(StoreOp::UpsertPane(pane));
        }
        tab.layout.sanitize();
        if !tab.focused_pane.is_some_and(|f| tab.layout.contains(f)) {
            tab.focused_pane = Some(tab.layout.first_pane());
        }
        if *tab != before {
            ops.push(StoreOp::UpsertTab(tab.clone()));
        }
    }

    for project in &mut state.projects {
        let valid = project.active_tab.is_some_and(|t| state.tabs.iter().any(|x| x.id == t && x.project == project.id));
        if !valid {
            let first = state.tabs.iter().find(|t| t.project == project.id).map(|t| t.id);
            if first != project.active_tab {
                project.active_tab = first;
                ops.push(StoreOp::UpsertProject(project.clone()));
            }
        }
    }

    for task in &mut state.tasks {
        if let Some(tab) = task.tab
            && !state.tabs.iter().any(|t| t.id == tab && t.project == task.project)
        {
            task.tab = None;
            ops.push(StoreOp::UpsertTask(task.clone()));
        }
    }

    let group_ids: HashSet<GroupId> = state.groups.iter().map(|g| g.id).collect();
    for project in &mut state.projects {
        if project.group.is_some_and(|g| !group_ids.contains(&g)) {
            project.group = None;
            ops.push(StoreOp::UpsertProject(project.clone()));
        }
    }
    let projects = &state.projects;
    state.groups.retain(|g| {
        let used = projects.iter().any(|p| p.group == Some(g.id));
        if !used {
            ops.push(StoreOp::DeleteGroup(g.id));
        }
        used
    });
    state.sort();
    // Each goes in first: the last one first keeps them in their order.
    for (project, at) in archived.into_iter().rev() {
        state.take_into_archive(project, at);
    }

    // Not an archived one, which an older version may have selected.
    let selected_ok = state.selected_project.is_some_and(|p| state.project(p).is_some());
    if !selected_ok {
        let first = state.projects.first().map(|p| p.id);
        if first != state.selected_project {
            state.selected_project = first;
            ops.push(StoreOp::SelectedProject(first));
        }
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_env_enables_agy_osc7501_unless_already_set() {
        let env = base_env_with(|_| false);
        assert_eq!(env.get("AGY_CLI_OSC7501").map(String::as_str), Some("on"));

        let env = base_env_with(|k| k == "AGY_CLI_OSC7501");
        assert!(!env.contains_key("AGY_CLI_OSC7501"));
    }

    #[test]
    fn term_is_for_the_computer_the_program_runs_on() {
        let term = |env: &HashMap<String, String>| env.get("TERM").cloned();
        let here = base_env_with(|_| false);
        assert_eq!(term(&here).is_none(), cfg!(windows));
        // Whatever this computer runs, its terminals may be on any other.
        let (mut mac, mut windows) = (here.clone(), here);
        set_term(&mut mac, false);
        assert_eq!(term(&mac).as_deref(), Some("xterm-256color"));
        set_term(&mut windows, true);
        assert_eq!(term(&windows), None);
    }

    #[test]
    fn restored_projects_go_back_where_they_were_unless_that_splits_a_group() {
        const G: Option<GroupId> = Some(GroupId(1));
        const H: Option<GroupId> = Some(GroupId(2));
        // a, then G's b and c, then d.
        let list = [None, G, G, None];
        assert_eq!(restore_place(&list, None, 0), 0);
        assert_eq!(restore_place(&list, None, 1), 1, "just before a group");
        assert_eq!(restore_place(&list, None, 2), 3, "not inside a group: past it");
        assert_eq!(restore_place(&list, None, 9), 4, "past the end: last");
        assert_eq!(restore_place(&list, G, 2), 2, "in its group, where it was");
        assert_eq!(restore_place(&list, G, 0), 1, "in its group: its first");
        assert_eq!(restore_place(&list, G, 4), 3, "in its group: its last");
        assert_eq!(restore_place(&list, H, 2), 3, "its group isn't listed: as if it had none");
        assert_eq!(restore_place(&[], G, 5), 0);
    }

    #[test]
    fn terminals_get_no_cargo_build_folders() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("target").join("debug");
        std::fs::create_dir_all(&profile).unwrap();
        let system = if cfg!(windows) { PathBuf::from(r"C:\Windows\System32") } else { PathBuf::from("/usr/bin") };
        let lib = profile.join("build").join("whisper-rs-sys").join("0e6a60d55a18773e").join("out").join("build");
        // Not a build script's: kept.
        let deps = profile.join("deps");
        let builder = root.path().join("buildtools");
        let path = std::env::join_paths([&lib, &deps, &system, &builder]).unwrap();
        let exe = profile.join("terminalrooster.exe");

        assert_eq!(without_cargo_build_dirs(&path, &exe), None, "not in a cargo target folder");
        std::fs::write(profile.join(".cargo-lock"), "").unwrap();
        let kept = without_cargo_build_dirs(&path, &exe).unwrap();
        assert_eq!(std::env::split_paths(&kept).collect::<Vec<_>>(), [deps, system, builder]);
        // Tests run from inside the build folder.
        let test_exe = profile.join("build").join("termroost-core").join("1a2b").join("out").join("core.exe");
        assert!(without_cargo_build_dirs(&path, &test_exe).is_some());
        let clean = std::env::join_paths([root.path().join("bin")]).unwrap();
        assert_eq!(without_cargo_build_dirs(&clean, &exe), None);
    }
}
