//! One terminal: an alacritty `Term`, its PTY and the PTY reader thread.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use alacritty_terminal::event::{Event as AEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Grid, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::term::{self, Term, TermMode, viewport_to_point};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::Rgb as ARgb;

use crate::agent::AgentKind;
use crate::alert::{AgentEvent, Alert, Tracker};
use crate::command::Event;
use crate::detect::{AgentHomes, ObservedAgent, Program};
use crate::follow::{Followed, Stage};
use crate::host::client::{self, Connected, Connection, Duplex, HostCommand, HostLink, LinkQueue};
use crate::host::proto::{self, ConnInfo, Exited, FrameReader, Refusal, Spec, Welcome};
use crate::model::PaneId;
use crate::remote::RemoteHost;
use crate::remote::client::OpenError;
use crate::remote::wire::{OpenMode, OpenTerminal, Resume};
use crate::session::input::{self, KeyInput, MouseInput};
use crate::session::key_question::{KeyQuestion, Said};
use crate::session::osc::{Cwd, OscScanner, Signal};
use crate::session::render::{RenderContent, SharedPalette};
use crate::session::shell::ShellCommand;
use crate::session::snapshot;
use crate::session::tap::TapPty;
use crate::start::UnderWay;
use alacritty_terminal::vte::ansi::Processor;
use std::time::{Duration, Instant};

/// How long a remote terminal's helper gets to answer once found.
const REMOTE_ANSWER_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a program that just started has before a line is typed into it.
const TYPED_AFTER: Duration = Duration::from_millis(400);
/// How long a program gets to end that was closed before it was there.
const DROPPED_ENDS_WITHIN: Duration = Duration::from_secs(5);
/// How long after a shell says that it asks for a key it surely hides what is
/// typed (it says so first).
const KEY_HIDDEN_AFTER: Duration = Duration::from_millis(150);
/// The longest wait between attempts to reach a host again.
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// How long a host that needs a helper isn't asked again while there is none
/// here for it. It may get one another way (see `remote::bootstrap`), but it
/// is most likely being built, which keeps this computer busy: Windows' `ssh`
/// started then may never answer.
const HELPER_WAIT: Duration = Duration::from_secs(5 * 60);

/// Size of the terminal grid and of one cell in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Default for GridSize {
    fn default() -> Self {
        Self { cols: 100, rows: 30, cell_width: 8, cell_height: 16 }
    }
}

impl GridSize {
    pub(crate) fn window_size(self) -> WindowSize {
        WindowSize {
            num_lines: self.rows,
            num_cols: self.cols,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
        }
    }
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.cols as usize
    }
}

/// How a mouse selection grows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    /// Character-wise (single click and drag).
    Simple,
    /// Word-wise (double click).
    Word,
    /// Line-wise (triple click).
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcState {
    NotStarted,
    Running(u64),
    Exited(Option<i32>),
}

/// What to run in the PTY.
#[derive(Clone, Debug)]
pub(crate) struct SpawnSpec {
    pub shell: ShellCommand,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    /// On Windows the arguments go on the command line as they are, not
    /// quoted the usual way (cmd reads its own by rules of its own).
    pub raw_args: bool,
}

/// Sees what the program prints, as it comes (see [`TerminalHandle::set_output_hook`]).
pub(crate) type OutputHook = Box<dyn FnMut(&[u8]) + Send>;

/// What waits for a program that is being started (see [`TerminalHandle::start`]).
struct Waiting {
    /// The run it will be.
    run: u64,
    since: Instant,
    /// Sent meanwhile, but for what the user types (see [`Opening`]).
    input: Vec<u8>,
    /// Set when the program is ended before it runs (see [`Start::is_ended`]).
    ended: Arc<AtomicBool>,
}

/// Finds the line that resumes what ran in a terminal before. Waits for the disk.
pub(crate) type Resumer = Box<dyn Fn(&Resume) -> Option<String> + Send>;

/// How a program is started (see [`TerminalHandle::start`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct StartAs {
    /// Its shell will be told to ask for an API key: what the user types
    /// waits for that.
    pub asks_key: bool,
    /// What ran before, to be resumed by the line typed first.
    pub resume: Option<Resume>,
    /// A helper may have kept a program running, which is shown instead.
    pub reattaches: bool,
}

/// What a program gets first: the line typed for it (that resumes an agent,
/// say), then what the user typed since it was asked for. Typed the other
/// way round, what is meant for the agent would be run by the shell.
struct Opening {
    /// The run of the terminal it is for.
    run: u64,
    /// Since when what the user types waits; `None` once all of it was sent.
    since: Option<Instant>,
    how: StartAs,
    /// The line to type, in place of one that resumes what ran before.
    line: Option<String>,
    typed: Vec<u8>,
}

/// Where a running program's input goes.
enum Link {
    /// The program is being started.
    Starting(Waiting),
    /// A PTY of this process, read by alacritty's event loop.
    Local(EventLoopSender),
    /// A helper process that owns the PTY (see [`crate::host`]).
    Hosted(HostLink),
}

impl Link {
    fn input(&mut self, bytes: Cow<'static, [u8]>) {
        match self {
            Link::Starting(w) => w.input.extend_from_slice(&bytes),
            Link::Local(s) => {
                let _ = s.send(Msg::Input(bytes));
            }
            Link::Hosted(h) => h.input(bytes.into_owned()),
        }
    }

    fn resize(&self, size: GridSize) {
        match self {
            // It gets the size there is once it runs.
            Link::Starting(_) => {}
            Link::Local(s) => {
                let _ = s.send(Msg::Resize(size.window_size()));
            }
            Link::Hosted(h) => h.resize(size),
        }
    }

    /// Ends the program.
    fn end(&self) {
        match self {
            // What starts it sees that it isn't wanted any more.
            Link::Starting(w) => w.ended.store(true, Ordering::Release),
            Link::Local(s) => {
                let _ = s.send(Msg::Shutdown);
            }
            Link::Hosted(h) => h.end(),
        }
    }

    /// Leaves the program: a helper's runs on, one of this process ends.
    fn detach(&self) {
        match self {
            Link::Starting(_) => {}
            Link::Local(s) => {
                let _ = s.send(Msg::Shutdown);
            }
            Link::Hosted(h) => h.detach(),
        }
    }
}

/// How a terminal gets to the helper that runs its program (see
/// [`Start::attach_host`]).
pub(crate) struct HostPlan {
    /// The helper that runs it, if one should: its connection file and what
    /// that holds.
    pub existing: Option<(PathBuf, ConnInfo)>,
    /// Push off a client attached elsewhere (a console window).
    pub steal: bool,
    /// Starts a helper if none runs.
    pub start: Option<NewHost>,
    /// Whether the terminal's agent gets an API key its shell asks for (see
    /// [`TerminalHandle::expect_key_question`]); `None` without an agent.
    pub asks_key: Option<bool>,
}

/// How a terminal of a remote host is shown (see [`Start::attach_remote`]).
pub(crate) struct RemotePlan {
    pub host: RemoteHost,
    pub open: OpenTerminal,
    /// How much of the scrollback a helper started anew gets, after the
    /// connection broke and the helper was gone.
    pub preload_lines: usize,
}

/// How to start a helper for a terminal.
pub(crate) struct NewHost {
    pub command: HostCommand,
    pub spec: Spec,
    /// The helper's working directory.
    pub cwd: PathBuf,
    /// Finds what to type into the program once it runs (a restored agent's
    /// resume command).
    pub resume: Option<Resumer>,
}

/// Work of a terminal for its own thread (see [`TerminalHandle::later`]).
type Job = Box<dyn FnOnce(&TerminalHandle) + Send>;

/// Work of one terminal that waits for the disk (see [`TerminalHandle::later`]).
#[derive(Default)]
struct Later {
    jobs: VecDeque<Job>,
    /// A thread does them.
    running: bool,
}

/// State shared between the handle, the term's event proxy and the PTY thread.
pub(crate) struct Shared {
    pane: PaneId,
    events: async_channel::Sender<Event>,
    /// Where the program's input goes, while one runs here.
    link: Mutex<Option<Link>>,
    /// History kept by the term, for a term made anew.
    scrollback_lines: usize,
    /// The program runs under a helper that shows it in another client (a
    /// console window of its own).
    elsewhere: AtomicBool,
    /// A `TerminalDirty` event is outstanding.
    render_pending: AtomicBool,
    /// Content changed since the last scrollback save.
    pub(crate) save_dirty: AtomicBool,
    /// What was saved of it is still being read (see [`TerminalHandle::restore`]).
    restoring: AtomicBool,
    later: Mutex<Later>,
    /// The user typed into this terminal (keys, text or a paste) since it was
    /// created. Until then its content is no more than what the shell printed
    /// by itself, which isn't worth saving.
    typed: AtomicBool,
    generation: AtomicU64,
    proc: Mutex<ProcState>,
    run_counter: AtomicU64,
    /// When the user last pressed Enter (newest last), to match Codex hook
    /// reports to the terminal that submitted the prompt.
    submits: Mutex<VecDeque<std::time::SystemTime>>,
    /// Process id of the shell, 0 when none is running.
    shell_pid: std::sync::atomic::AtomicU32,
    title: Mutex<Option<String>>,
    size: Mutex<GridSize>,
    palette: SharedPalette,
    /// Turns what the program sends into alerts (failed commands, finished agents).
    tracker: Mutex<Tracker>,
    /// Where to look up the sub-agents of the agent running here.
    subagents: Mutex<Option<Arc<crate::subagents::Watch>>>,
    /// What runs below the shell, as the background scan last saw it.
    programs: Mutex<Vec<Program>>,
    /// Where the shell last said it is (shells say so at every prompt).
    cwd: Mutex<Option<Cwd>>,
    /// Locked after the term, never before.
    pin: Mutex<Pin>,
    /// How long the history was when the shell started under earlier output,
    /// until its first prompt was looked at (see [`Shared::drop_repeated_prompt`]).
    /// Locked after the term, never before.
    earlier: Mutex<Option<usize>>,
    /// PTYs of the core's terminals that are open, or closed with their shell
    /// not seen gone yet (see `tap::EndShell`).
    pub(crate) ptys: Arc<std::sync::atomic::AtomicUsize>,
    /// The host it runs on, for a terminal of a remote project.
    remote: std::sync::OnceLock<RemoteHost>,
    /// What a remote terminal types should its helper there be gone when
    /// the connection comes back (the host restarted): as after a restart.
    resume: Mutex<Resume>,
    /// Sees the program's output (a command's run looks for what it says).
    /// Called on the PTY thread: it must not take the term lock.
    output_hook: Mutex<Option<OutputHook>>,
    /// Holds back what the user types until the shell asks for an API key.
    /// Locked before `opening`, never after.
    key_question: Mutex<KeyQuestion>,
    /// Holds back what the user types until the program got its first line.
    /// Locked before the link, never after.
    opening: Mutex<Opening>,
    /// When the program that runs, or ran last, was there.
    ran: Mutex<Option<Instant>>,
    /// How often the user typed or pasted into this terminal.
    inputs: AtomicU64,
    /// Why the last program could not be started.
    start_error: Mutex<Option<String>>,
    /// The sub-agents it shows, while it does that instead of running a
    /// program. Locked before the term, never after.
    following: Mutex<Option<Following>>,
}

/// See [`TerminalHandle::start_following`].
struct Following {
    run: u64,
    agent: AgentKind,
    shown: Vec<Followed>,
}

impl Shared {
    fn send(&self, ev: Event) {
        let _ = self.events.try_send(ev);
    }

    fn alert(&self, alert: Option<Alert>) {
        let Some(alert) = alert else { return };
        // The end of a Claude Code or Grok turn may only mean it waits for its
        // sub-agents. Their records take a moment to read: not on this thread.
        if let Alert::Agent { agent: Some(kind), event: AgentEvent::Done, message } = &alert
            && let Some(watch) = self.subagents.lock().unwrap().clone().filter(|w| w.kind() == *kind)
        {
            let (events, pane, ended) = (self.events.clone(), self.pane, std::time::SystemTime::now());
            let (kind, message) = (*kind, message.clone());
            let spawned = std::thread::Builder::new().name("terminalrooster-subagents".into()).spawn(move || {
                let event = if watch.running(ended) { AgentEvent::WaitingOnSubagents } else { AgentEvent::Done };
                let alert = Alert::Agent { agent: Some(kind), event, message };
                tracing::debug!(%pane, ?alert, "alert");
                let _ = events.try_send(Event::Alert { pane, alert });
            });
            match spawned {
                Ok(_) => return,
                Err(e) => tracing::warn!(error = %e, "could not look up sub-agents"),
            }
        }
        tracing::debug!(pane = %self.pane, ?alert, "alert");
        self.send(Event::Alert { pane: self.pane, alert });
    }

    /// Output of the program, as the PTY tap read it.
    pub(crate) fn on_output(&self, bytes: &[u8]) {
        if let Some(hook) = self.output_hook.lock().unwrap().as_mut() {
            hook(bytes);
        }
    }

    /// A sequence found in the output by the PTY tap. Runs while the PTY
    /// thread may hold the term lock, so it must not take it.
    pub(crate) fn on_signal(self: &Arc<Self>, signal: Signal) {
        match signal {
            Signal::Cwd(cwd) => self.shell_is_in(cwd),
            Signal::Cleared => self.pin.lock().unwrap().screen_cleared(),
            Signal::StatusQuery => {
                // OSC 7501 capability response so agents like Antigravity (`agy`)
                // know this terminal reads their status sequences.
                self.reply(Cow::Borrowed(crate::session::osc::STATUS_QUERY_REPLY));
            }
            Signal::UserVar { name, value } => match name.as_str() {
                crate::lsp::usages::USER_VAR => self.send(Event::UsagesListed(self.pane)),
                crate::agent::key::USER_VAR => {
                    if let Some(said) = Said::parse(&value) {
                        self.on_key_question(said);
                    }
                }
                _ => {}
            },
            signal => {
                let alert = self.track(|t| t.signal(signal));
                self.alert(alert);
            }
        }
    }

    /// The terminal shows a shell that ran on under its helper, as run `run`
    /// (see [`KeyQuestion::ran_on`]).
    fn ran_on(&self, run: u64, said: Option<Said>, asks_key: Option<bool>) {
        let mut question = self.key_question.lock().unwrap();
        self.write(Cow::Owned(question.ran_on(said, asks_key, Instant::now())));
        // No line of its first asks for the key: the question stays as the
        // shell said it is.
        let mut opening = self.opening.lock().unwrap();
        if opening.run == run {
            opening.how.asks_key = false;
        }
    }

    /// How far the shell is with asking for an API key (see [`KeyQuestion`]).
    fn on_key_question(self: &Arc<Self>, said: Said) {
        match said {
            Said::Asks => {
                let (shared, run) = (self.clone(), self.run_counter.load(Ordering::Acquire));
                std::thread::spawn(move || {
                    std::thread::sleep(KEY_HIDDEN_AFTER);
                    // Locked until it is written, so what is typed now comes after it.
                    let mut question = shared.key_question.lock().unwrap();
                    if shared.is_run(run) {
                        shared.write(Cow::Owned(question.asked()));
                    }
                });
            }
            Said::Runs => self.key_question.lock().unwrap().answered(),
            Said::Ended => self.key_question.lock().unwrap().ended(),
        }
    }

    /// Records where the shell says it is; tells the front end if that changed.
    fn shell_is_in(&self, cwd: Cwd) {
        let mut current = self.cwd.lock().unwrap();
        if current.as_ref() != Some(&cwd) {
            *current = Some(cwd.clone());
            drop(current);
            self.send(Event::CwdChanged { pane: self.pane, dir: cwd.dir() });
        }
    }

    /// Runs `f` on the tracker, and tells the front end when that started or
    /// ended an agent's turn or a command typed at the prompt.
    fn track<R>(&self, f: impl FnOnce(&mut Tracker) -> R) -> R {
        let mut tracker = self.tracker.lock().unwrap();
        let was = (tracker.busy(), tracker.running().map(str::to_owned));
        let out = f(&mut tracker);
        let changed = (tracker.busy(), tracker.running()) != (was.0, was.1.as_deref());
        drop(tracker);
        if changed {
            self.send(Event::ActivityChanged(self.pane));
        }
        out
    }

    /// Records what runs below the shell; tells the front end if that changed.
    fn set_programs(&self, programs: Vec<Program>) {
        let mut current = self.programs.lock().unwrap();
        if *current != programs {
            *current = programs;
            drop(current);
            self.send(Event::ActivityChanged(self.pane));
        }
    }

    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Takes the old shell's last prompt out of the earlier output if the
    /// new shell's first one reads the same (see
    /// [`snapshot::drop_repeated_prompt`]). Returns whether it did.
    fn drop_repeated_prompt(&self, term: &mut Term<Proxy>) -> bool {
        snapshot::drop_repeated_prompt(term, &mut self.earlier.lock().unwrap(), self.scrollback_lines)
    }

    fn wake(&self) {
        self.save_dirty.store(true, Ordering::Relaxed);
        self.redraw();
    }

    fn redraw(&self) {
        self.bump();
        if !self.render_pending.swap(true, Ordering::AcqRel) {
            self.send(Event::TerminalDirty(self.pane));
        }
    }

    fn write(&self, bytes: Cow<'static, [u8]>) {
        if bytes.is_empty() {
            return;
        }
        if let Some(link) = self.link.lock().unwrap().as_mut() {
            link.input(bytes);
        }
    }

    /// Answers what the program asked the terminal: nothing to a program that
    /// is only being started, which asked nothing yet.
    fn reply(&self, bytes: Cow<'static, [u8]>) {
        match self.link.lock().unwrap().as_mut() {
            None | Some(Link::Starting(_)) => {}
            Some(link) => link.input(bytes),
        }
    }

    /// Forgets what is known of the program that ran, as another starts.
    fn forget_program(&self) {
        self.elsewhere.store(false, Ordering::Release);
        self.track(Tracker::reset);
        self.set_programs(Vec::new());
        // The new shell reports its directory afresh.
        *self.cwd.lock().unwrap() = None;
    }

    fn is_run(&self, run: u64) -> bool {
        matches!(*self.proc.lock().unwrap(), ProcState::Running(r) if r == run)
    }

    /// Another client of the program's helper shows the terminal now (see
    /// [`crate::host`]). `connected`: this one stays connected, paused, and
    /// shows it again when the other leaves.
    fn shown_elsewhere(&self, run: u64, connected: bool) {
        if !self.is_run(run) {
            return;
        }
        if !connected && let Some(link) = self.link.lock().unwrap().take() {
            link.detach();
        }
        self.elsewhere.store(true, Ordering::Release);
        tracing::info!(pane = %self.pane, "terminal shown elsewhere");
        self.send(Event::ShownElsewhere(self.pane));
        self.wake();
    }

    fn mark_exited(&self, run: Option<u64>, code: Option<i32>) {
        {
            let mut proc = self.proc.lock().unwrap();
            // Locked together, so a start in between keeps its link.
            let mut link = self.link.lock().unwrap();
            match (*proc, run) {
                (ProcState::Running(cur), Some(r)) if cur == r => {}
                // That was the one before it: this one hasn't started.
                (ProcState::Running(_), None) if matches!(*link, Some(Link::Starting(_))) => return,
                (ProcState::Running(_), None) => {}
                _ => return,
            }
            *proc = ProcState::Exited(code);
            *link = None;
        }
        self.elsewhere.store(false, Ordering::Release);
        self.shell_pid.store(0, Ordering::Release);
        tracing::info!(pane = %self.pane, ?code, "process exited");
        self.send(Event::ProcessExited { pane: self.pane, code });
        // Nothing runs in it any more (see `TerminalHandle::activity`).
        self.programs.lock().unwrap().clear();
        self.send(Event::ActivityChanged(self.pane));
        self.wake();
    }
}

/// Event listener for the term (`run: None`) and for each PTY event loop.
#[derive(Clone)]
pub(crate) struct Proxy {
    shared: Arc<Shared>,
    run: Option<u64>,
}

impl EventListener for Proxy {
    fn send_event(&self, event: AEvent) {
        let s = &self.shared;
        match event {
            AEvent::Wakeup => s.wake(),
            AEvent::Title(t) => {
                *s.title.lock().unwrap() = Some(t.clone());
                let alert = s.track(|tracker| tracker.title(&t));
                s.send(Event::TitleChanged { pane: s.pane, title: t });
                s.alert(alert);
            }
            AEvent::ResetTitle => {
                *s.title.lock().unwrap() = None;
                s.track(|tracker| tracker.title(""));
                s.send(Event::TitleChanged { pane: s.pane, title: String::new() });
            }
            AEvent::Bell => {
                s.send(Event::Bell(s.pane));
                let alert = s.tracker.lock().unwrap().bell();
                s.alert(alert);
            }
            AEvent::PtyWrite(text) => s.reply(Cow::Owned(text.into_bytes())),
            AEvent::ClipboardStore(_, text) => s.send(Event::ClipboardStore(text)),
            AEvent::ColorRequest(index, fmt) => {
                let c = s.palette.read().unwrap().get(index);
                s.reply(Cow::Owned(fmt(ARgb { r: c.r, g: c.g, b: c.b }).into_bytes()));
            }
            AEvent::TextAreaSizeRequest(fmt) => {
                let size = *s.size.lock().unwrap();
                s.reply(Cow::Owned(fmt(size.window_size()).into_bytes()));
            }
            AEvent::ChildExit(status) => s.mark_exited(self.run, status.code()),
            AEvent::Exit => s.mark_exited(None, None),
            // Reading the clipboard from programs is not allowed.
            AEvent::ClipboardLoad(..) | AEvent::MouseCursorDirty | AEvent::CursorBlinkingChange => {}
        }
    }
}

pub(crate) struct Session {
    pub(crate) shared: Arc<Shared>,
    term: Arc<FairMutex<Term<Proxy>>>,
    render: Mutex<(u64, RenderContent)>,
}

/// What runs in a terminal now, besides its shell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    /// The coding agent in it is in the middle of a turn.
    pub agent_working: bool,
    /// The programs below the shell, coding agents included, as the last
    /// scan saw them (every few seconds). When it saw none, the command typed
    /// at the prompt if one is running (bash reports it).
    pub programs: Vec<Program>,
}

impl Activity {
    /// The programs that keep the terminal busy: all but the coding agents,
    /// which count only while working.
    pub fn busy_programs(&self) -> impl Iterator<Item = &Program> {
        self.programs.iter().filter(|p| p.agent.is_none())
    }

    /// Nothing goes on: the shell, or an agent, waits for the user.
    pub fn is_idle(&self) -> bool {
        !self.agent_working && self.busy_programs().next().is_none()
    }
}

/// Cheap, cloneable, thread-safe handle to one terminal.
#[derive(Clone)]
pub struct TerminalHandle(pub(crate) Arc<Session>);

impl std::fmt::Debug for TerminalHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("TerminalHandle").field(&self.pane()).finish()
    }
}

impl TerminalHandle {
    pub(crate) fn new(
        pane: PaneId,
        events: async_channel::Sender<Event>,
        palette: SharedPalette,
        scrollback_lines: usize,
        size: GridSize,
        ptys: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        let shared = Arc::new(Shared {
            pane,
            events,
            link: Mutex::new(None),
            scrollback_lines,
            elsewhere: AtomicBool::new(false),
            render_pending: AtomicBool::new(false),
            save_dirty: AtomicBool::new(false),
            restoring: AtomicBool::new(false),
            later: Mutex::new(Later::default()),
            typed: AtomicBool::new(false),
            generation: AtomicU64::new(1),
            proc: Mutex::new(ProcState::NotStarted),
            run_counter: AtomicU64::new(0),
            shell_pid: std::sync::atomic::AtomicU32::new(0),
            submits: Mutex::new(VecDeque::new()),
            title: Mutex::new(None),
            size: Mutex::new(size),
            palette,
            tracker: Mutex::new(Tracker::default()),
            subagents: Mutex::new(None),
            programs: Mutex::new(Vec::new()),
            cwd: Mutex::new(None),
            pin: Mutex::new(Pin::Off),
            earlier: Mutex::new(None),
            ptys,
            remote: std::sync::OnceLock::new(),
            resume: Mutex::new(Resume::default()),
            output_hook: Mutex::new(None),
            key_question: Mutex::new(KeyQuestion::default()),
            opening: Mutex::new(Opening {
                run: 0,
                since: None,
                how: StartAs::default(),
                line: None,
                typed: Vec::new(),
            }),
            ran: Mutex::new(None),
            inputs: AtomicU64::new(0),
            start_error: Mutex::new(None),
            following: Mutex::new(None),
        });
        let config = term::Config { scrolling_history: scrollback_lines, ..Default::default() };
        let term = Term::new(config, &size, Proxy { shared: shared.clone(), run: None });
        TerminalHandle(Arc::new(Session {
            shared,
            term: Arc::new(FairMutex::new(term)),
            render: Mutex::new((0, RenderContent::default())),
        }))
    }

    pub fn pane(&self) -> PaneId {
        self.0.shared.pane
    }

    /// Replays saved scrollback before the shell starts.
    pub(crate) fn replay(&self, data: &[u8]) {
        snapshot::replay(&mut *self.0.term.lock(), data);
        self.0.shared.bump();
    }

    /// Prints a message into the terminal (e.g. a spawn error).
    pub(crate) fn print_notice(&self, text: &str) {
        let msg = format!("\r\n\x1b[0;33m{text}\x1b[0m\r\n");
        self.replay(msg.as_bytes());
        self.0.shared.wake();
    }

    /// Has the terminal show sub-agents, which another thread draws with
    /// [`Self::show_followed`] (see [`crate::follow`]). It runs nothing, and
    /// stops this when something is started in it. Returns what the other
    /// thread names it by.
    pub(crate) fn start_following(&self, agent: AgentKind) -> u64 {
        let shared = &self.0.shared;
        let run = shared.run_counter.fetch_add(1, Ordering::AcqRel) + 1;
        *shared.following.lock().unwrap() = Some(Following { run, agent, shown: Vec::new() });
        self.set_ended();
        // There is nothing to type into.
        self.replay(b"\x1b[?25l");
        shared.wake();
        run
    }

    /// Prints `drawn`, and says how the sub-agents it shows stand. `false`
    /// once it doesn't show them any more.
    pub(crate) fn show_followed(&self, run: u64, drawn: &str, shown: Vec<Followed>) -> bool {
        let shared = &self.0.shared;
        // Held until it is printed, so nothing is once this has stopped.
        let mut following = shared.following.lock().unwrap();
        let Some(now) = following.as_mut().filter(|f| f.run == run) else { return false };
        let changed = now.shown != shown;
        now.shown = shown;
        if !drawn.is_empty() {
            self.replay(drawn.as_bytes());
        }
        drop(following);
        if changed {
            shared.send(Event::ActivityChanged(shared.pane));
        }
        if changed || !drawn.is_empty() {
            shared.wake();
        }
        true
    }

    /// The sub-agents the terminal shows, while it does that instead of
    /// running a program ([`crate::Command::AddTab`]): none until one works
    /// in the folder.
    pub fn following(&self) -> Option<Vec<Followed>> {
        self.0.shared.following.lock().unwrap().as_ref().map(|f| f.shown.clone())
    }

    /// What it showed stays, above what comes.
    pub(crate) fn stop_following(&self) {
        if self.0.shared.following.lock().unwrap().take().is_some() {
            self.replay(b"\x1b[?25h");
            self.0.shared.send(Event::ActivityChanged(self.pane()));
            self.0.shared.wake();
        }
    }

    /// The terminal, for as long as something else keeps it.
    pub(crate) fn downgrade(&self) -> WeakTerminal {
        WeakTerminal(Arc::downgrade(&self.0))
    }

    /// Does `job` on a thread of the terminal's own, after those asked for
    /// before: for what waits for the disk, which the front end can't.
    pub(crate) fn later(&self, job: impl FnOnce(&TerminalHandle) + Send + 'static) {
        let shared = &self.0.shared;
        {
            let mut later = shared.later.lock().unwrap();
            later.jobs.push_back(Box::new(job));
            if std::mem::replace(&mut later.running, true) {
                return;
            }
        }
        let handle = self.clone();
        let spawned =
            std::thread::Builder::new().name(format!("terminal-{}", shared.pane)).spawn(move || handle.do_jobs());
        if let Err(e) = spawned {
            tracing::error!(pane = %shared.pane, error = %e, "no thread for a terminal; the window waits for it");
            self.do_jobs();
        }
    }

    fn do_jobs(&self) {
        loop {
            let mut later = self.0.shared.later.lock().unwrap();
            let Some(job) = later.jobs.pop_front() else {
                later.running = false;
                return;
            };
            drop(later);
            job(self);
        }
    }

    /// Shows what was saved of the terminal, once `read` has read it. Until
    /// then nothing of the terminal is saved: that would take its place.
    pub(crate) fn restore(&self, read: impl FnOnce() -> Option<Vec<u8>> + Send + 'static) {
        self.0.shared.restoring.store(true, Ordering::Release);
        self.later(move |terminal| {
            if let Some(data) = read() {
                terminal.replay(&data);
            }
            terminal.0.shared.restoring.store(false, Ordering::Release);
            terminal.0.shared.redraw();
        });
    }

    /// What was saved of the terminal is still being read.
    pub(crate) fn is_restoring(&self) -> bool {
        self.0.shared.restoring.load(Ordering::Acquire)
    }

    /// Has `job` start a program in place of what runs here, on the
    /// terminal's own thread (see [`Self::later`]): finding its folder, what
    /// to resume and the program itself waits for the disk. The terminal
    /// counts as running from now on, and what is typed waits for the
    /// program. Returns which run of the terminal it is.
    pub(crate) fn start(&self, how: StartAs, job: impl FnOnce(&Start) + Send + 'static) -> u64 {
        let start = self.begin(how);
        let run = start.run;
        self.later(move |_| job(&start));
        run
    }

    /// The terminal waits for a program from now on, and what ran in it ends.
    fn begin(&self, how: StartAs) -> Start {
        self.stop_following();
        let shared = &self.0.shared;
        let run = shared.run_counter.fetch_add(1, Ordering::AcqRel) + 1;
        let ended = Arc::new(AtomicBool::new(false));
        let since = Instant::now();
        // Before the link, so the line of the one before can't go to this one.
        let asks_key = how.asks_key;
        *shared.opening.lock().unwrap() = Opening { run, since: Some(since), how, line: None, typed: Vec::new() };
        *shared.start_error.lock().unwrap() = None;
        let waiting = Waiting { run, since, input: Vec::new(), ended: ended.clone() };
        let old = {
            let mut proc = shared.proc.lock().unwrap();
            let mut link = shared.link.lock().unwrap();
            *proc = ProcState::Running(run);
            shared.shell_pid.store(0, Ordering::Release);
            link.replace(Link::Starting(waiting))
        };
        if let Some(old) = old {
            old.end();
        }
        shared.forget_program();
        shared.key_question.lock().unwrap().start(asks_key);
        shared.bump();
        Start { terminal: self.clone(), run, ended }
    }

    /// Since when a program is being started, while one is.
    pub fn starting_since(&self) -> Option<Instant> {
        match self.0.shared.link.lock().unwrap().as_ref() {
            Some(Link::Starting(w)) => Some(w.since),
            _ => None,
        }
    }

    /// Since when what the user types waits for the program that was asked
    /// for, while it does.
    pub fn waiting_since(&self) -> Option<Instant> {
        self.0.shared.opening.lock().unwrap().since.filter(|_| self.is_running())
    }

    /// A program is being started, and starting another instead would lose
    /// nothing: it resumes nothing, shows nothing a helper kept running, and
    /// nothing was typed for it.
    pub(crate) fn starts_blank(&self) -> bool {
        let opening = self.0.shared.opening.lock().unwrap();
        let nothing = opening.line.is_none() && opening.typed.is_empty();
        let blank = nothing && opening.how.resume.is_none() && !opening.how.reattaches;
        drop(opening);
        blank && self.starting_since().is_some()
    }

    /// Whether a program that a helper kept running may be about to show,
    /// for which nothing should be typed.
    pub(crate) fn may_reattach(&self) -> bool {
        let opening = self.0.shared.opening.lock().unwrap();
        opening.since.is_some() && opening.how.reattaches
    }

    /// The program of run `run` is there: it gets the line typed for it, if
    /// any, after a moment, and then what the user typed meanwhile. `resume`
    /// finds the line when none was asked for.
    fn settle(&self, run: u64, resume: Option<Resumer>) {
        let shared = &self.0.shared;
        *shared.ran.lock().unwrap() = Some(Instant::now());
        let waits = {
            let opening = shared.opening.lock().unwrap();
            opening.run == run && (opening.line.is_some() || resume.is_some())
        };
        if !waits {
            return self.open(run, None);
        }
        let handle = self.clone();
        std::thread::spawn(move || {
            let opening = || handle.0.shared.opening.lock().unwrap();
            let had_a_moment = Instant::now() + TYPED_AFTER;
            loop {
                let (from, asked) = {
                    let opening = opening();
                    (opening.how.resume.clone(), opening.line.is_some())
                };
                let find = resume.as_ref().filter(|_| !asked);
                let line = find.zip(from.as_ref()).and_then(|(find, from)| find(from));
                std::thread::sleep(had_a_moment.saturating_duration_since(Instant::now()));
                // The user may have said meanwhile not to resume it.
                if opening().how.resume == from {
                    return handle.open(run, line);
                }
            }
        });
    }

    /// Changes what a program that is only being started resumes; nothing
    /// for one that got its first line.
    pub(crate) fn change_resume(&self, resume: Option<Resume>) {
        let mut opening = self.0.shared.opening.lock().unwrap();
        if opening.since.is_some() && opening.how.resume.is_some() {
            opening.how.resume = resume;
        }
    }

    /// Types `line`, or the one asked for meanwhile, and what the user typed.
    fn open(&self, run: u64, line: Option<String>) {
        let shared = &self.0.shared;
        let (asked, asks) = {
            let mut opening = shared.opening.lock().unwrap();
            if opening.run != run || opening.since.is_none() || self.run_id() != Some(run) {
                return;
            }
            let other = opening.line.take();
            // Only an agent with a key is started by a line that asks for it.
            let agent = opening.how.resume.as_ref().and_then(|r| r.agent.as_ref());
            let may_ask = other.is_some() || agent.is_some_and(|a| a.asks_key);
            let line = other.or(line);
            if let Some(line) = &line {
                tracing::debug!(pane = %shared.pane, "typing the first line");
                shared.write(Cow::Owned(format!("{line}\r").into_bytes()));
            }
            shared.write(Cow::Owned(std::mem::take(&mut opening.typed)));
            opening.since = None;
            (line.is_some() && may_ask, opening.how.asks_key)
        };
        // Without one the shell may still be told to ask later on (see
        // `expect_key_question`).
        if asked || asks {
            shared.key_question.lock().unwrap().line_typed(asked);
        }
        shared.redraw();
    }

    /// Changes with everything the user types here, and whenever another
    /// program is started: compared, it tells whether the terminal was used.
    pub fn uses(&self) -> (u64, u64) {
        let shared = &self.0.shared;
        (shared.inputs.load(Ordering::Relaxed), shared.run_counter.load(Ordering::Acquire))
    }

    /// When the program that runs, or ran last, was there.
    pub fn ran_at(&self) -> Option<Instant> {
        *self.0.shared.ran.lock().unwrap()
    }

    /// Why the last program asked for could not be started, if it couldn't.
    pub fn start_error(&self) -> Option<String> {
        self.0.shared.start_error.lock().unwrap().clone()
    }

    /// The host of a remote terminal.
    pub fn remote(&self) -> Option<&RemoteHost> {
        self.0.shared.remote.get()
    }

    /// The shell that just started will be told to ask for an API key: what
    /// the user types waits for that.
    pub(crate) fn expect_key_question(&self) {
        self.0.shared.key_question.lock().unwrap().start(true);
    }

    /// The shell won't ask for an API key after all. What was typed for that
    /// is dropped: a shell would show it.
    pub(crate) fn expect_no_key_question(&self) {
        self.0.shared.key_question.lock().unwrap().start(false);
    }

    /// Whether the shell asks for an API key, or is about to.
    pub(crate) fn asks_for_key(&self) -> bool {
        self.0.shared.key_question.lock().unwrap().is_open(Instant::now())
    }

    /// Whether Claude Code runs with a key given here.
    pub(crate) fn runs_with_key(&self) -> bool {
        self.0.shared.key_question.lock().unwrap().is_running()
    }

    /// Marks this as a terminal of `host` before it is shown (see [`Start::attach_remote`]).
    pub(crate) fn set_remote(&self, host: RemoteHost) {
        let _ = self.0.shared.remote.set(host);
    }

    /// What a remote terminal types if it has to start anew, see [`Shared::resume`].
    pub(crate) fn set_resume(&self, resume: Resume) {
        *self.0.shared.resume.lock().unwrap() = resume;
    }

    /// The program runs under a helper that shows it elsewhere (see
    /// [`Event::ShownElsewhere`]).
    pub fn is_shown_elsewhere(&self) -> bool {
        self.0.shared.elsewhere.load(Ordering::Acquire)
    }

    /// Asks the helper to show the terminal here again, if this terminal
    /// waits on it for that. Returns whether it does.
    pub(crate) fn take_back(&self) -> bool {
        match self.0.shared.link.lock().unwrap().as_ref() {
            Some(Link::Hosted(link)) => {
                link.take();
                true
            }
            _ => false,
        }
    }

    /// ConPTY clears the screen when it starts and from then on draws the
    /// whole screen itself, from the top. So what is on the screen now (a
    /// restored session, or the last shell's output) moves into the history,
    /// and the view is pinned to keep it in sight above the new shell's output.
    fn make_room_for_conpty(&self) {
        let mut term = self.0.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let pin = room_for_conpty(&mut term);
        *self.0.shared.pin.lock().unwrap() = pin;
        *self.0.shared.earlier.lock().unwrap() = Some(term.grid().history_size()).filter(|h| *h > 0);
        drop(term);
        self.0.shared.bump();
    }

    /// Stops the shell process (the content is kept), a helper's too.
    pub(crate) fn shutdown(&self) {
        self.stop_following();
        if let Some(link) = self.take_link() {
            link.end();
        }
    }

    fn take_link(&self) -> Option<Link> {
        let mut link = self.0.shared.link.lock().unwrap();
        self.0.shared.shell_pid.store(0, Ordering::Release);
        link.take()
    }

    /// Ends the program now, its processes with it (on Windows its job's),
    /// and counts it as ended, with no exit code; `notice` says so below its
    /// output. For a program of this process (not a helper's).
    pub(crate) fn end_process(&self, notice: &str) {
        let run = self.run_id();
        self.shutdown();
        if run.is_some() {
            self.0.shared.mark_exited(run, None);
            self.print_notice(notice);
        }
    }

    /// Counts a terminal that was never started as ended, without telling
    /// anyone: one whose program isn't started again on its own.
    pub(crate) fn set_ended(&self) {
        let mut proc = self.0.shared.proc.lock().unwrap();
        if *proc == ProcState::NotStarted {
            *proc = ProcState::Exited(None);
        }
    }

    /// The run of the program going on now: each start of one is a new run.
    pub(crate) fn run_id(&self) -> Option<u64> {
        match *self.0.shared.proc.lock().unwrap() {
            ProcState::Running(run) => Some(run),
            _ => None,
        }
    }

    /// Has `hook` see what the program prints from now on, in place of the
    /// one before (`None`: none).
    pub(crate) fn set_output_hook(&self, hook: Option<OutputHook>) {
        *self.0.shared.output_hook.lock().unwrap() = hook;
    }

    /// Its content is worth saving, though nothing was typed into it: what a
    /// command printed.
    pub(crate) fn set_worth_saving(&self) {
        self.0.shared.typed.store(true, Ordering::Relaxed);
    }

    /// Lets go of the shell process: one a helper runs keeps running, one of
    /// this process stops.
    pub(crate) fn detach(&self) {
        if let Some(link) = self.take_link() {
            link.detach();
        }
    }

    /// Whether the user typed into this terminal since it was created.
    pub(crate) fn typed(&self) -> bool {
        self.0.shared.typed.load(Ordering::Relaxed)
    }

    /// Times Enter was pressed recently, oldest first.
    pub(crate) fn submits(&self) -> Vec<std::time::SystemTime> {
        self.0.shared.submits.lock().unwrap().iter().copied().collect()
    }

    /// Process id of the running shell, on this computer: `None` for a
    /// terminal of a remote host (see [`Self::remote_shell_pid`]).
    pub fn shell_pid(&self) -> Option<u32> {
        if self.remote().is_some() {
            return None;
        }
        Some(self.0.shared.shell_pid.load(Ordering::Acquire)).filter(|p| *p != 0)
    }

    /// Process id of the running shell of a remote terminal, on its host.
    pub fn remote_shell_pid(&self) -> Option<u32> {
        self.remote()?;
        Some(self.0.shared.shell_pid.load(Ordering::Acquire)).filter(|p| *p != 0)
    }

    pub fn is_running(&self) -> bool {
        matches!(*self.0.shared.proc.lock().unwrap(), ProcState::Running(_))
    }

    /// `Some(code)` once the process has exited.
    pub fn exit_status(&self) -> Option<Option<i32>> {
        match *self.0.shared.proc.lock().unwrap() {
            ProcState::Exited(code) => Some(code),
            _ => None,
        }
    }

    /// Tells the terminal which coding agent runs in it, so its signals (the
    /// bell, progress, notifications) count as the agent finishing a turn.
    pub(crate) fn set_agent(&self, agent: Option<AgentKind>) {
        self.0.shared.tracker.lock().unwrap().agent = agent;
        let mut watch = self.0.shared.subagents.lock().unwrap();
        if watch.as_ref().is_some_and(|w| Some(w.kind()) != agent) {
            *watch = None;
        }
    }

    /// Records the agent the background scan saw running in the terminal (see
    /// [`Self::set_agent`]), whose sub-agents are looked up when its turn ends.
    /// `has_key`: it has the API key the terminal asked for.
    pub(crate) fn observe_agent(&self, agent: Option<&ObservedAgent>, has_key: bool, homes: &AgentHomes) {
        self.0.shared.key_question.lock().unwrap().agent_seen(has_key);
        self.set_agent(agent.map(|a| a.kind));
        let mut watch = self.0.shared.subagents.lock().unwrap();
        if !matches!((watch.as_deref(), agent), (Some(w), Some(a)) if w.is_for(a)) {
            *watch = agent.and_then(|a| crate::subagents::Watch::new(a, homes)).map(Arc::new);
        }
    }

    /// The agent in this terminal is working on a turn, as far as its own
    /// signals tell (Claude Code's title, a progress indicator).
    pub fn agent_working(&self) -> bool {
        self.0.shared.tracker.lock().unwrap().busy()
    }

    /// What runs in the terminal now. [`Event::ActivityChanged`] tells when
    /// this changes.
    pub fn activity(&self) -> Activity {
        let following = self.0.shared.following.lock().unwrap();
        if let Some(following) = following.as_ref() {
            let working = following.shown.iter().filter(|f| f.stage == Stage::Working);
            let agent = Some(following.agent);
            let programs = working.map(|f| Program { name: f.name.clone(), agent, started_by: agent });
            let programs: Vec<Program> = programs.collect();
            return Activity { agent_working: !programs.is_empty(), programs };
        }
        drop(following);
        if !self.is_running() {
            return Activity::default();
        }
        let tracker = self.0.shared.tracker.lock().unwrap();
        let mut programs = self.0.shared.programs.lock().unwrap().clone();
        // What the scan can't see: Git Bash's own tools (vim, less, ssh) leave
        // the Windows process tree, but the shell integration names them.
        if programs.is_empty()
            && let Some(name) = tracker.running()
        {
            programs.push(Program { name: name.to_owned(), agent: None, started_by: None });
        }
        Activity { agent_working: tracker.busy(), programs }
    }

    /// Records what the background scan found below the shell.
    pub(crate) fn set_programs(&self, programs: Vec<Program>) {
        self.0.shared.set_programs(programs);
    }

    /// Title set by the running program (OSC 0/2), if any, or the name of
    /// the sub-agent shown: one that works, else the last.
    pub fn title(&self) -> Option<String> {
        if let Some(shown) = self.following() {
            let working = shown.iter().rev().find(|f| f.stage == Stage::Working);
            return working.or(shown.last()).map(|f| f.name.clone());
        }
        self.0.shared.title.lock().unwrap().clone().filter(|t| !t.is_empty())
    }

    /// Forces the next [`Self::with_content`] to rebuild (e.g. after a palette change).
    pub(crate) fn invalidate(&self) {
        self.0.shared.bump();
    }

    /// Increases whenever the visible content may have changed.
    pub fn generation(&self) -> u64 {
        self.0.shared.generation.load(Ordering::Acquire)
    }

    fn mode(&self) -> TermMode {
        *self.0.term.lock().mode()
    }

    /// Writes raw bytes to the program.
    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        self.0.shared.write(Cow::Owned(bytes.into()));
    }

    /// Sends what the user typed: now, once the program got its first line,
    /// or once the shell asks for a key.
    fn write_typed(&self, bytes: Vec<u8>) {
        let mut question = self.0.shared.key_question.lock().unwrap();
        let bytes = question.typed(bytes, Instant::now());
        let mut opening = self.0.shared.opening.lock().unwrap();
        if opening.since.is_some() {
            opening.typed.extend(bytes);
        } else {
            self.write(bytes);
        }
    }

    /// Types `line` into a program that just started, or is being started,
    /// once it had a moment, unless another was started by then. In place of
    /// what would resume what ran before, if that wasn't typed yet.
    pub(crate) fn type_soon(&self, line: String) {
        if let Some(run) = self.run_id() {
            self.type_soon_into(run, line);
        }
    }

    /// [`Self::type_soon`] into this run of the terminal, not one that took
    /// its place.
    pub(crate) fn type_soon_into(&self, run: u64, line: String) {
        if self.type_first(run, &line) {
            return;
        }
        let handle = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(TYPED_AFTER);
            if handle.run_id() == Some(run) {
                handle.write(format!("{line}\r"));
                handle.0.shared.key_question.lock().unwrap().line_typed(true);
            }
        });
    }

    /// Types `line` now, or as the first thing a program gets that is only
    /// being started.
    pub(crate) fn type_line(&self, line: &str) {
        if !self.run_id().is_some_and(|run| self.type_first(run, line)) {
            self.write(format!("{line}\r"));
        }
    }

    /// Makes `line` the first that run `run` gets, if it got nothing yet.
    /// Returns whether that is so.
    fn type_first(&self, run: u64, line: &str) -> bool {
        let mut opening = self.0.shared.opening.lock().unwrap();
        let waits = opening.run == run && opening.since.is_some();
        if waits {
            opening.line = Some(line.to_owned());
        }
        waits
    }

    /// User input: jump back to the live output and drop the selection.
    fn on_user_input(&self) {
        self.0.shared.inputs.fetch_add(1, Ordering::Relaxed);
        self.0.shared.typed.store(true, Ordering::Relaxed);
        let mut term = self.0.term.lock();
        // Before what is typed changes the prompt; after it, no more.
        let mut changed = self.0.shared.drop_repeated_prompt(&mut term);
        *self.0.shared.earlier.lock().unwrap() = None;
        changed |= term.selection.take().is_some();
        let offset = term.grid().display_offset();
        if offset != 0 {
            term.scroll_display(Scroll::Bottom);
            // A pinned view stops at the newest output instead.
            self.user_scrolled(&mut term);
            changed |= term.grid().display_offset() != offset;
        }
        drop(term);
        if changed {
            self.0.shared.bump();
        }
    }

    /// After the user moved the view: keeps it within the pin.
    fn user_scrolled(&self, term: &mut Term<Proxy>) {
        apply_pin(term, &mut self.0.shared.pin.lock().unwrap(), true);
    }

    /// Sends a key press. Returns `false` if the key produces no input.
    pub fn key(&self, input: &KeyInput) -> bool {
        match input::encode_key(input, self.mode()) {
            Some(bytes) => {
                if input.key == input::Key::Named(input::NamedKey::Enter) {
                    let mut submits = self.0.shared.submits.lock().unwrap();
                    if submits.len() == 16 {
                        submits.pop_front();
                    }
                    submits.push_back(std::time::SystemTime::now());
                }
                self.on_user_input();
                self.write_typed(bytes);
                true
            }
            None => false,
        }
    }

    /// Sends typed text (e.g. an IME commit) as-is.
    pub fn text(&self, text: &str) {
        if !text.is_empty() {
            self.on_user_input();
            self.write_typed(text.as_bytes().to_vec());
        }
    }

    /// Pastes text, bracketed if the program enabled bracketed paste.
    pub fn paste(&self, text: &str) {
        let bytes = input::encode_paste(text, self.mode());
        self.on_user_input();
        self.write_typed(bytes);
    }

    /// Reports focus changes to programs that asked for them.
    pub fn focus_changed(&self, focused: bool) {
        if self.mode().contains(TermMode::FOCUS_IN_OUT) {
            self.write(if focused { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() });
        }
    }

    pub fn size(&self) -> GridSize {
        *self.0.shared.size.lock().unwrap()
    }

    /// Resizes the grid and the PTY. No-op if the size is unchanged.
    pub fn resize(&self, size: GridSize) {
        let size = GridSize { cols: size.cols.max(2), rows: size.rows.max(1), ..size };
        {
            let mut cur = self.0.shared.size.lock().unwrap();
            if *cur == size {
                return;
            }
            *cur = size;
        }
        let follows = self.following().is_some();
        {
            let mut term = self.0.term.lock();
            if follows {
                // No ConPTY draws over the lines that come down from the history.
                term.resize(size);
            } else {
                resize_grid(&mut term, size);
            }
            let mut pin = self.0.shared.pin.lock().unwrap();
            pin.resized();
            apply_pin(&mut term, &mut pin, false);
        }
        if let Some(link) = self.0.shared.link.lock().unwrap().as_ref() {
            link.resize(size);
        }
        self.0.shared.bump();
    }

    /// Whether mouse events should go to the program instead of selecting text.
    pub fn wants_mouse(&self) -> bool {
        self.mode().intersects(TermMode::MOUSE_MODE)
    }

    /// Forwards a mouse event to the program. Returns `false` if it was not reported.
    pub fn mouse(&self, ev: &MouseInput) -> bool {
        let (mode, offset) = {
            let term = self.0.term.lock();
            (*term.mode(), term.grid().display_offset())
        };
        // A view scrolled back (see `Pin`) shows history above the program's screen.
        let Some(row) = ev.row.checked_sub(offset) else { return false };
        match input::encode_mouse(&MouseInput { row, ..*ev }, mode) {
            Some(bytes) => {
                self.write(bytes);
                true
            }
            None => false,
        }
    }

    /// Mouse wheel: `delta > 0` scrolls up. Goes to the program in mouse mode,
    /// becomes arrow keys on the alternate screen, else scrolls the history.
    pub fn scroll_lines(&self, delta: i32, col: usize, row: usize) {
        if delta == 0 {
            return;
        }
        let mode = self.mode();
        if mode.intersects(TermMode::MOUSE_MODE) {
            let kind = if delta > 0 { input::MouseEventKind::WheelUp } else { input::MouseEventKind::WheelDown };
            let ev = MouseInput { kind, col, row, mods: input::Modifiers::NONE };
            for _ in 0..delta.unsigned_abs().min(10) {
                self.mouse(&ev);
            }
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            let app = mode.contains(TermMode::APP_CURSOR);
            let seq: &[u8] = match (delta > 0, app) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            self.write(seq.repeat(delta.unsigned_abs().min(20) as usize));
        } else {
            self.scroll(Scroll::Delta(delta));
        }
    }

    pub fn scroll_page(&self, up: bool) {
        self.scroll(if up { Scroll::PageUp } else { Scroll::PageDown });
    }

    pub fn scroll_to_bottom(&self) {
        self.scroll(Scroll::Bottom);
    }

    fn scroll(&self, scroll: Scroll) {
        let mut term = self.0.term.lock();
        term.scroll_display(scroll);
        self.user_scrolled(&mut term);
        drop(term);
        self.0.shared.bump();
    }

    fn point(term: &Term<Proxy>, col: usize, row: usize) -> Point {
        let col = col.min(term.columns().saturating_sub(1));
        let row = row.min(term.screen_lines().saturating_sub(1));
        viewport_to_point(term.grid().display_offset(), Point::new(row, Column(col)))
    }

    /// Starts a selection at a viewport cell; `right_half` is the side of the cell clicked.
    pub fn select_start(&self, col: usize, row: usize, right_half: bool, kind: SelectionKind) {
        let mut term = self.0.term.lock();
        let point = Self::point(&term, col, row);
        let ty = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
        };
        let side = if right_half { Side::Right } else { Side::Left };
        term.selection = Some(Selection::new(ty, point, side));
        drop(term);
        self.0.shared.bump();
    }

    pub fn select_update(&self, col: usize, row: usize, right_half: bool) {
        let mut term = self.0.term.lock();
        let point = Self::point(&term, col, row);
        let side = if right_half { Side::Right } else { Side::Left };
        if let Some(sel) = term.selection.as_mut() {
            sel.update(point, side);
        }
        drop(term);
        self.0.shared.bump();
    }

    pub fn clear_selection(&self) {
        if self.0.term.lock().selection.take().is_some() {
            self.0.shared.bump();
        }
    }

    pub fn selection_text(&self) -> Option<String> {
        self.0.term.lock().selection_to_string().filter(|s| !s.is_empty())
    }

    /// Runs `f` on the current visible content, rebuilding it if needed.
    pub fn with_content<R>(&self, f: impl FnOnce(&RenderContent) -> R) -> R {
        // Clear first so output arriving during the rebuild triggers a new event.
        self.0.shared.render_pending.store(false, Ordering::Release);
        let generation = self.generation();
        let mut cache = self.0.render.lock().unwrap();
        if cache.0 != generation {
            let mut term = self.0.term.lock();
            self.0.shared.drop_repeated_prompt(&mut term);
            // The output moved on: the pinned view follows it.
            apply_pin(&mut term, &mut self.0.shared.pin.lock().unwrap(), false);
            cache.1.rebuild(&term, &self.0.shared.palette.read().unwrap());
            cache.0 = generation;
        }
        f(&cache.1)
    }

    /// Serialized scrollback, or `None` while the alternate screen is active.
    pub(crate) fn snapshot(&self, max_lines: usize) -> Option<Vec<u8>> {
        let mut term = self.0.term.lock();
        // A terminal that was not shown since its shell started.
        if self.0.shared.drop_repeated_prompt(&mut term) {
            self.0.shared.bump();
        }
        snapshot::serialize(&*term, max_lines)
    }
}

/// A terminal that may be gone (see [`TerminalHandle::downgrade`]).
pub(crate) struct WeakTerminal(Weak<Session>);

impl WeakTerminal {
    pub fn upgrade(&self) -> Option<TerminalHandle> {
        self.0.upgrade().map(TerminalHandle)
    }
}

/// A program about to start in a terminal (see [`TerminalHandle::start`]).
pub(crate) struct Start {
    terminal: TerminalHandle,
    run: u64,
    ended: Arc<AtomicBool>,
}

impl Start {
    pub fn terminal(&self) -> &TerminalHandle {
        &self.terminal
    }

    fn shared(&self) -> &Arc<Shared> {
        &self.terminal.0.shared
    }

    /// Whether it should still start: the terminal wasn't closed, and
    /// nothing else was started in it, meanwhile.
    pub fn is_wanted(&self) -> bool {
        matches!(self.shared().link.lock().unwrap().as_ref(), Some(Link::Starting(w)) if w.run == self.run)
    }

    /// Whether it isn't wanted because the terminal was closed or started
    /// anew, which ends what a helper kept running too; not when Terminal
    /// Rooster lets go of the terminal as it quits.
    pub fn is_ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// It can't start, for the reason in `notice`.
    pub fn fail(&self, notice: &str) {
        if self.is_wanted() {
            *self.shared().start_error.lock().unwrap() = Some(notice.to_owned());
            self.terminal.print_notice(notice);
            self.shared().mark_exited(Some(self.run), None);
        }
    }

    /// Starts `spec` in a PTY of this process. `resume` finds the line that
    /// resumes what ran before, which is typed first.
    pub fn spawn(&self, spec: &SpawnSpec, resume: Option<Resumer>) -> std::io::Result<()> {
        let shared = self.shared();
        // Counted before it is asked for, so quitting waits for what comes of it.
        let _counted = PtyCount::new(&shared.ptys);
        let _starting = UnderWay::new(&spec.cwd);
        if !self.is_wanted() {
            return Ok(());
        }
        // On Windows the command line is built by joining the program and the
        // arguments: quote a program path with spaces (`C:\Program Files\…`),
        // and arguments too (their quotes were removed when splitting).
        #[cfg(windows)]
        let program = quote_program(&spec.shell.program);
        #[cfg(not(windows))]
        let program = spec.shell.program.clone();
        #[allow(clippy::needless_update)]
        let options = tty::Options {
            shell: Some(tty::Shell::new(program, spec.shell.args.clone())),
            working_directory: Some(spec.cwd.clone()),
            drain_on_exit: true,
            env: spec.env.clone(),
            #[cfg(windows)]
            escape_args: !spec.raw_args,
            ..Default::default()
        };
        if cfg!(windows) {
            self.terminal.make_room_for_conpty();
        }
        let size = *shared.size.lock().unwrap();
        // At once: on Windows the shell gets a job of its own (see `TapPty`).
        let pty = TapPty::new(tty::new(&options, size.window_size(), shared.pane.0 as u64)?, shared.clone());
        let pid = pty.shell_pid();
        let proxy = Proxy { shared: shared.clone(), run: Some(self.run) };
        let event_loop = EventLoop::new(self.terminal.0.term.clone(), proxy, pty, true, false)?;
        let link = Link::Local(event_loop.channel());
        match self.hand_over(link, Some(pid), Some(size)) {
            Ok(()) => {
                let _ = event_loop.spawn();
                self.terminal.settle(self.run, resume);
                shared.wake();
            }
            Err(link) => {
                // Its thread closes the PTY, and sees that the shell ends.
                // Waited for, as its folder may be about to be deleted (see
                // `UnderWay`).
                link.end();
                let _ = event_loop.spawn().join();
                crate::detect::wait_for_exit(&[pid], DROPPED_ENDS_WITHIN);
            }
        }
        Ok(())
    }

    /// Shows the program a helper process runs, starting the helper if
    /// needed. Connects on a thread of its own; what is typed meanwhile
    /// waits for the connection. Returns whether it was still wanted.
    pub fn attach_host(&self, plan: HostPlan) -> bool {
        self.attach(move |session, run, link, queue| run_host_link(session, run, plan, link, queue))
    }

    /// Shows a terminal of a remote host, which runs there under a helper
    /// of its own (see [`crate::remote`]). Its thread connects, and connects
    /// again whenever the connection breaks.
    pub fn attach_remote(&self, plan: RemotePlan) {
        self.attach(move |session, run, link, queue| run_remote_link(session, run, plan, link, queue));
    }

    /// Runs `connect` on a thread of its own as the terminal's link to a helper.
    fn attach(&self, connect: impl FnOnce(&Arc<Session>, u64, &HostLink, LinkQueue) + Send + 'static) -> bool {
        let shared = self.shared();
        let (link, queue) = HostLink::new();
        if self.hand_over(Link::Hosted(link.clone()), None, None).is_err() {
            return false;
        }
        let (session, run) = (self.terminal.0.clone(), self.run);
        let spawned = std::thread::Builder::new()
            .name(format!("host-link-{}", shared.pane))
            .spawn(move || connect(&session, run, &link, queue));
        if let Err(e) = spawned {
            tracing::error!(pane = %shared.pane, error = %e, "could not connect to the terminal's helper");
            shared.mark_exited(Some(run), None);
        }
        shared.wake();
        true
    }

    /// The program runs, with its input going to `link`, which first gets
    /// what waited for it. `pid`: its shell's. `size`: what it started with,
    /// if it doesn't hear of a change since. Returns the link if the program
    /// isn't wanted any more.
    fn hand_over(&self, mut link: Link, pid: Option<u32>, size: Option<GridSize>) -> Result<(), Link> {
        let shared = self.shared();
        let mut current = shared.link.lock().unwrap();
        let waiting = match current.take() {
            Some(Link::Starting(w)) if w.run == self.run => w,
            other => {
                *current = other;
                return Err(link);
            }
        };
        let now = *shared.size.lock().unwrap();
        if size.is_some_and(|size| size != now) {
            link.resize(now);
        }
        if !waiting.input.is_empty() {
            link.input(Cow::Owned(waiting.input));
        }
        if let Some(pid) = pid {
            shared.shell_pid.store(pid, Ordering::Release);
        }
        *current = Some(link);
        Ok(())
    }
}

/// Counts a PTY about to be opened among those open (see [`Shared::ptys`]).
struct PtyCount(Arc<std::sync::atomic::AtomicUsize>);

impl PtyCount {
    fn new(ptys: &Arc<std::sync::atomic::AtomicUsize>) -> PtyCount {
        ptys.fetch_add(1, Ordering::AcqRel);
        PtyCount(ptys.clone())
    }
}

impl Drop for PtyCount {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Moves what is on the screen into the history (see
/// [`TerminalHandle::make_room_for_conpty`]). Returns the pin that keeps it
/// in sight, if there is any earlier output.
fn room_for_conpty<T: alacritty_terminal::event::EventListener>(term: &mut Term<T>) -> Pin {
    snapshot::screen_to_history(term);
    if term.grid().history_size() > 0 { Pin::starting() } else { Pin::Off }
}

/// Resizes a term the way its PTY resizes the program's screen.
fn resize_grid<T: alacritty_terminal::event::EventListener>(term: &mut Term<T>, size: GridSize) {
    if cfg!(windows) {
        resize_like_conpty(term, size);
    } else {
        term.resize(size);
    }
}

/// Connects a terminal to its helper (see [`Start::attach_host`])
/// and shows the program's output until the program ends or the terminal
/// lets go. Runs on a thread of its own.
fn run_host_link(session: &Arc<Session>, run: u64, plan: HostPlan, link: &HostLink, queue: LinkQueue) {
    let shared = &session.shared;
    let notice = |text: &str| TerminalHandle(session.clone()).print_notice(text);
    let size = *shared.size.lock().unwrap();
    let mut connected = None;
    if let Some((file, info)) = &plan.existing {
        match client::connect(info, plan.steal, true, size) {
            Ok(c) => connected = Some(c),
            Err(e) => {
                tracing::info!(pane = %shared.pane, error = %e, "the terminal's helper is gone");
                let _ = std::fs::remove_file(file);
            }
        }
    }
    // Typed into a new helper's program; `Some` once one was started.
    let mut fresh = None;
    if connected.is_none()
        && let Some(new) = plan.start
    {
        tracing::info!(pane = %shared.pane, program = %new.spec.program, "starting a helper for the terminal");
        match client::start(&new.command, &new.spec, &new.cwd).and_then(|info| client::connect(&info, true, true, size))
        {
            Ok(c) => {
                connected = Some(c);
                fresh = Some(new.resume);
            }
            Err(e) => {
                tracing::error!(pane = %shared.pane, error = %e, "could not start the terminal's helper");
                notice(&format!("failed to start {}: {e}", new.spec.program));
            }
        }
    }
    let conn = match connected {
        Some(Connected::Attached(conn)) => conn,
        Some(Connected::Refused(refusal)) => {
            tracing::warn!(pane = %shared.pane, ?refusal, "the terminal's helper refused");
            notice(&match refusal {
                Refusal::Version => {
                    "this terminal runs under a helper from another version of TerminalRooster, which can't show it"
                        .to_owned()
                }
                _ => format!("the terminal's helper refused to show it ({refusal:?})"),
            });
            shared.mark_exited(Some(run), None);
            return;
        }
        None => {
            shared.mark_exited(Some(run), None);
            return;
        }
    };
    let Connection { welcome, key, reader, writer } = conn;
    // What was queued goes out (an `END` too, should the terminal have been
    // closed meanwhile).
    std::thread::Builder::new()
        .name(format!("host-writer-{}", shared.pane))
        .spawn(move || {
            queue.run(writer);
        })
        .ok();
    if link.is_detached() || !shared.is_run(run) {
        return;
    }
    tracing::info!(pane = %shared.pane, waits = welcome.is_none(), fresh = fresh.is_some(), "connected to the terminal's helper");
    let is_fresh = fresh.is_some();
    if !is_fresh {
        shared.ran_on(run, key, plan.asks_key);
    }
    TerminalHandle(session.clone()).settle(run, fresh.flatten());
    if read_host(session, run, reader, link, welcome, is_fresh) == HostEnd::Lost {
        shared.mark_exited(Some(run), None);
    }
}

/// Shows a remote terminal (see [`Start::attach_remote`]): opens
/// its channel, and opens it again each time the connection breaks, until
/// the program ends or the terminal lets go. Runs on a thread of its own.
fn run_remote_link(session: &Arc<Session>, run: u64, plan: RemotePlan, link: &HostLink, queue: LinkQueue) {
    let shared = &session.shared;
    let notice = |text: &str| TerminalHandle(session.clone()).print_notice(text);
    let RemotePlan { host, mut open, preload_lines } = plan;
    let mut queue = queue;
    let mut wait = Duration::from_secs(2);
    // A notice says the connection is being made again.
    let mut retrying = false;
    // The connection broke since the terminal was first shown.
    let mut broke = false;
    // The wait before trying again after the connection broke as the channel opened.
    let mut lost_wait = Duration::from_millis(200);
    loop {
        if link.is_detached() || !shared.is_run(run) {
            return;
        }
        open.size = *shared.size.lock().unwrap();
        if !broke {
            // As it is now: the user may have said not to resume it.
            open.start.resume = shared.opening.lock().unwrap().how.resume.clone().unwrap_or_default();
        }
        let (opened, reader, writer) = match host.open_terminal(open.clone()) {
            Ok(channel) => channel,
            Err(OpenError::Failed(e)) => {
                tracing::warn!(pane = %shared.pane, host = host.name(), error = %e, "remote terminal refused");
                notice(&e);
                shared.mark_exited(Some(run), None);
                return;
            }
            // It broke as the channel was opened: a new one can be made at once.
            Err(OpenError::Lost) => {
                if !wait_unless_detached(link, lost_wait) {
                    return;
                }
                lost_wait = (lost_wait * 2).min(RECONNECT_MAX);
                continue;
            }
            Err(OpenError::Connect(why)) => {
                if !retrying {
                    tracing::info!(pane = %shared.pane, host = host.name(), error = %why, "waiting for the host");
                    notice(&format!("─── {} ───", why.waiting(host.name())));
                    retrying = true;
                }
                let until = Instant::now() + HELPER_WAIT;
                loop {
                    if !wait_for_host(link, &host, wait) {
                        return;
                    }
                    wait = (wait * 2).min(RECONNECT_MAX);
                    if host.up().is_some() || !why.stands() || Instant::now() >= until {
                        break;
                    }
                }
                continue;
            }
        };
        if let Some(text) = &opened.notice {
            notice(text);
        }
        let _ = reader.set_read_timeout(Some(REMOTE_ANSWER_TIMEOUT));
        let conn = match client::answer(Box::new(reader), Box::new(writer)) {
            Ok(Connected::Attached(conn)) => conn,
            Ok(Connected::Refused(refusal)) => {
                tracing::warn!(pane = %shared.pane, ?refusal, "the terminal's helper refused");
                notice(&format!("the terminal's helper refused to show it ({refusal:?})"));
                shared.mark_exited(Some(run), None);
                return;
            }
            // The connection broke, or is too slow for now: worth trying again.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                ) =>
            {
                tracing::info!(pane = %shared.pane, error = %e, "no answer from the terminal's helper yet");
                if !wait_unless_detached(link, wait) {
                    return;
                }
                wait = (wait * 2).min(RECONNECT_MAX);
                continue;
            }
            Err(e) => {
                tracing::warn!(pane = %shared.pane, error = %e, "the terminal's helper did not answer");
                notice(&format!("the terminal's helper on {} did not answer: {e}", host.name()));
                shared.mark_exited(Some(run), None);
                return;
            }
        };
        wait = Duration::from_secs(2);
        lost_wait = Duration::from_millis(200);
        let Connection { welcome, reader, writer, .. } = conn;
        // What was typed while the connection was down goes out now, unless
        // the program it was typed for is gone (the host restarted).
        if !queue.recover(broke && opened.fresh) {
            return;
        }
        let writing =
            std::thread::Builder::new().name(format!("host-writer-{}", shared.pane)).spawn(move || queue.run(writer));
        let Ok(writing) = writing else {
            shared.mark_exited(Some(run), None);
            return;
        };
        tracing::info!(pane = %shared.pane, host = host.name(), fresh = opened.fresh, "remote terminal connected");
        let line = opened.then_type.filter(|_| opened.fresh);
        if broke {
            // What was typed since goes through the link (see above).
            if let Some(line) = line {
                TerminalHandle(session.clone()).type_soon_into(run, line);
            }
        } else {
            TerminalHandle(session.clone())
                .settle(run, line.map(|line| Box::new(move |_: &Resume| Some(line.clone())) as Resumer));
        }
        if read_host(session, run, reader, link, welcome, opened.fresh) != HostEnd::Lost {
            return;
        }
        // The program runs on there: shown again once connected. Should its
        // helper be gone by then, it starts afresh as after a restart.
        link.interrupt();
        queue = match writing.join() {
            Ok(Some(queue)) => queue,
            _ => return,
        };
        tracing::warn!(pane = %shared.pane, host = host.name(), "lost the connection to the host");
        notice(&format!("─── lost the connection to {}; reconnecting ───", host.name()));
        retrying = true;
        broke = true;
        open.mode = OpenMode::ExistingOrNew;
        open.start.resume = shared.resume.lock().unwrap().clone();
        open.start.preload = TerminalHandle(session.clone())
            .snapshot(preload_lines)
            .filter(|d| !d.is_empty())
            .map(|d| String::from_utf8_lossy(&d).into_owned());
    }
}

/// Waits `wait`, unless the link lets go meanwhile. Returns whether it is still wanted.
fn wait_unless_detached(link: &HostLink, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    while Instant::now() < until {
        if link.is_detached() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !link.is_detached()
}

/// Like [`wait_unless_detached`], and no longer than until `host` is
/// connected, if it isn't: something else may connect to it first.
fn wait_for_host(link: &HostLink, host: &RemoteHost, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    let was_up = host.up().is_some();
    while Instant::now() < until && (was_up || host.up().is_none()) {
        if !wait_unless_detached(link, Duration::from_millis(100)) {
            return false;
        }
    }
    !link.is_detached()
}

/// How a terminal's connection to its helper ended.
#[derive(Debug, PartialEq, Eq)]
enum HostEnd {
    /// The program ended, another client took the terminal, or this one let go.
    Done,
    /// The connection broke: a remote one may be made again.
    Lost,
}

/// The helper shows the terminal here (again): a new screen, which the
/// helper fills next. Returns the size it was made at.
fn take_welcome(session: &Arc<Session>, welcome: &Welcome) -> GridSize {
    let shared = &session.shared;
    let size = *shared.size.lock().unwrap();
    {
        let config = term::Config { scrolling_history: shared.scrollback_lines, ..Default::default() };
        *session.term.lock() = Term::new(config, &size, Proxy { shared: shared.clone(), run: None });
        *shared.pin.lock().unwrap() = Pin::Off;
        *shared.earlier.lock().unwrap() = None;
    }
    shared.shell_pid.store(welcome.shell_pid, Ordering::Release);
    shared.elsewhere.store(false, Ordering::Release);
    if let Some(title) = welcome.title.clone().filter(|t| !t.is_empty()) {
        *shared.title.lock().unwrap() = Some(title.clone());
        // Where the agent is (working or not), without alerting.
        let _ = shared.track(|tracker| tracker.title(&title));
        shared.send(Event::TitleChanged { pane: shared.pane, title });
    }
    shared.track(|tracker| tracker.set_status_busy(welcome.status_busy));
    // Said while the terminal showed elsewhere, or nowhere.
    if let Some(cwd) = welcome.cwd.clone() {
        shared.shell_is_in(cwd);
    }
    size
}

/// Feeds what the helper sends into the term. `welcome`: the terminal shows
/// here; without, another client shows it and this one waits. After each
/// welcome the first output is the whole screen. `restored`: a new helper
/// started with earlier output, which the view keeps in sight above the
/// program's (see [`Pin`]).
fn read_host(
    session: &Arc<Session>,
    run: u64,
    mut reader: FrameReader<Box<dyn Duplex>>,
    link: &HostLink,
    welcome: Option<Welcome>,
    mut restored: bool,
) -> HostEnd {
    let shared = &session.shared;
    let mut parser: Processor = Processor::new();
    let mut scanner = OscScanner::new(shared.remote.get().is_some());
    let mut signals = Vec::new();
    let mut cleared = welcome.as_ref().is_none_or(|w| w.cleared);
    // The size the term was made at, until the screen that fills it comes.
    let mut screen = match welcome {
        Some(w) => Some(take_welcome(session, &w)),
        None => {
            shared.shown_elsewhere(run, true);
            None
        }
    };
    loop {
        // A synchronized update (DEC mode 2026) shows at the latest by then.
        let deadline = parser.sync_timeout().sync_timeout();
        let timeout = deadline.map(|d| d.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
        let _ = reader.get_ref().set_read_timeout(timeout);
        let frame = match reader.next() {
            // The terminal let go of the helper (see below).
            Ok(Some(_)) if link.is_detached() => return HostEnd::Done,
            Ok(Some(frame)) => frame,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                parser.stop_sync(&mut *session.term.lock());
                shared.wake();
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionAborted && !link.is_detached() => {
                return HostEnd::Lost;
            }
            end => {
                if !link.is_detached() {
                    tracing::warn!(pane = %shared.pane, result = ?end.map(|_| ()), "lost the terminal's helper");
                    shared.mark_exited(Some(run), None);
                }
                return HostEnd::Done;
            }
        };
        match frame.kind {
            proto::WELCOME => {
                let Ok(welcome) = proto::parse::<Welcome>(&frame.payload) else { continue };
                tracing::info!(pane = %shared.pane, "terminal shown here again");
                // Nothing half-read of the old screen carries over.
                parser = Processor::new();
                cleared = welcome.cleared;
                screen = Some(take_welcome(session, &welcome));
            }
            proto::OUTPUT => {
                if screen.is_none() {
                    scanner.feed(&frame.payload, &mut signals);
                    for signal in signals.drain(..) {
                        shared.on_signal(signal);
                    }
                }
                let mut term = session.term.lock();
                // What a helper sent before the terminal let go of it (to
                // run another program, after a notice) would land on that.
                // Looked at with the term locked, as the notice is printed.
                if link.is_detached() {
                    return HostEnd::Done;
                }
                parser.advance(&mut *term, &frame.payload);
                if let Some(size) = screen.take() {
                    // The view changed size while the screen came.
                    let now = *shared.size.lock().unwrap();
                    if now != size {
                        resize_grid(&mut term, now);
                    }
                    if std::mem::take(&mut restored) && cfg!(windows) && term.grid().history_size() > 0 {
                        let mut pin = shared.pin.lock().unwrap();
                        *pin = Pin::On { follow: true, cleared, end: 0 };
                        apply_pin(&mut term, &mut pin, false);
                        *shared.earlier.lock().unwrap() = Some(term.grid().history_size());
                    }
                }
                drop(term);
                shared.wake();
            }
            proto::PAUSED => shared.shown_elsewhere(run, true),
            proto::KEY => {
                if let Ok(said) = proto::parse(&frame.payload) {
                    shared.on_key_question(said);
                }
            }
            proto::EXITED => {
                let code = proto::parse::<Exited>(&frame.payload).ok().and_then(|e| e.code);
                shared.mark_exited(Some(run), code);
                return HostEnd::Done;
            }
            proto::KICKED => {
                shared.shown_elsewhere(run, false);
                return HostEnd::Done;
            }
            _ => {}
        }
    }
}

/// Keeps output from before a shell started in sight on Windows.
///
/// ConPTY clears the screen when a shell starts and from then on draws the
/// whole screen itself, from the top, so the earlier output (a restored
/// session, a previous shell's) can only be kept in the history (see
/// [`TerminalHandle::make_room_for_conpty`]). The new shell's first prompt
/// would then sit at the top of an empty screen. Instead, while the new
/// output has not reached the bottom row, the view stays scrolled back just
/// far enough that it ends at the output's last row (see [`output_end`]),
/// with the earlier output right above, as if the screen had never been
/// cleared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pin {
    Off,
    /// `follow`: the view stays with the newest output (the user has not
    /// scrolled further back). `cleared`: ConPTY's clear of its first frame
    /// has come by; the next clear is a program's. `end`: the lowest row the
    /// output reached. The view keeps showing it after what was there goes
    /// (a menu that closed), as a screen that had scrolled for it would.
    On {
        follow: bool,
        cleared: bool,
        end: usize,
    },
    /// A program cleared the screen: the view goes back to the live screen.
    Ending {
        follow: bool,
    },
}

impl Pin {
    fn starting() -> Pin {
        Pin::On { follow: true, cleared: false, end: 0 }
    }

    /// The output cleared the screen or reset the terminal.
    fn screen_cleared(&mut self) {
        *self = match *self {
            Pin::On { follow, cleared: false, end } => Pin::On { follow, cleared: true, end },
            Pin::On { follow, cleared: true, .. } => Pin::Ending { follow },
            other => other,
        };
    }

    /// The screen changed size, and its program draws it anew.
    fn resized(&mut self) {
        if let Pin::On { end, .. } = self {
            *end = 0;
        }
    }
}

/// Moves the view to where the pin keeps it. `user`: the user just moved the
/// view, which decides whether it follows the output from now on.
fn apply_pin<T: alacritty_terminal::event::EventListener>(term: &mut Term<T>, pin: &mut Pin, user: bool) {
    let (follow, end) = match *pin {
        Pin::Off => return,
        Pin::Ending { follow } => {
            if follow {
                term.scroll_display(Scroll::Bottom);
            }
            *pin = Pin::Off;
            return;
        }
        // Full-screen programs draw on a screen of their own.
        Pin::On { .. } if term.mode().contains(TermMode::ALT_SCREEN) => return,
        Pin::On { follow, end, .. } => (follow, end),
    };
    let grid = term.grid();
    let end = end.max(output_end(grid));
    // How far back the view must be for its last row to be the output's.
    let below = term.screen_lines().saturating_sub(1).saturating_sub(end);
    let floor = below.min(grid.history_size());
    let offset = grid.display_offset();
    let follow = if user { offset <= floor } else { follow };
    if floor == 0 {
        // The output reached the bottom row: the plain view shows it all.
        if follow {
            term.scroll_display(Scroll::Bottom);
        }
        *pin = Pin::Off;
        return;
    }
    if follow || offset < floor {
        term.scroll_display(Scroll::Delta(floor as i32 - offset as i32));
    }
    if let Pin::On { follow: f, end: e, .. } = pin {
        *f = follow;
        *e = end;
    }
}

/// The lowest screen row the output reached: the cursor's, or a row below
/// it with something on it. (Claude Code keeps the cursor in its input box,
/// above its status line.)
fn output_end(grid: &Grid<Cell>) -> usize {
    let cursor = grid.cursor.point.line.0.max(0) as usize;
    (cursor + 1..grid.screen_lines()).rev().find(|&row| !grid[Line(row as i32)].is_clear()).unwrap_or(cursor)
}

/// Resizes the way ConPTY resizes its screen, which it then redraws from the
/// top: when the screen gets taller, the content stays where it is and the
/// new rows are added below. (alacritty instead brings lines down from the
/// history to fill them, which ConPTY then draws over, so they were lost.)
pub(crate) fn resize_like_conpty<T: alacritty_terminal::event::EventListener>(term: &mut Term<T>, size: GridSize) {
    let rows = size.rows as usize;
    if rows > term.screen_lines() && !term.mode().contains(TermMode::ALT_SCREEN) {
        // The rows first, at the current width, to see how many lines came down.
        let line = term.grid().cursor.point.line;
        term.resize(GridSize { cols: term.columns() as u16, ..size });
        let pulled = (term.grid().cursor.point.line.0 - line.0).max(0) as usize;
        if pulled > 0 {
            let grid = term.grid_mut();
            grid.scroll_up(&(Line(0)..Line(rows as i32)), pulled);
            grid.cursor.point.line -= pulled;
            grid.saved_cursor.point.line = Line((grid.saved_cursor.point.line.0 - pulled as i32).max(0));
            term.selection = None;
        }
    }
    term.resize(size);
}

/// The program as the start of a Windows command line. Unquoted, a path like
/// `C:\Program Files\Git\bin\bash.exe` is split at the space and Windows
/// would first look for `C:\Program.exe`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn quote_program(program: &str) -> String {
    if program.contains(char::is_whitespace) && !program.starts_with('"') {
        format!("\"{program}\"")
    } else {
        program.to_owned()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn quote_program() {
        use super::quote_program;
        assert_eq!(quote_program(r"C:\Program Files\Git\bin\bash.exe"), r#""C:\Program Files\Git\bin\bash.exe""#);
        assert_eq!(quote_program("pwsh.exe"), "pwsh.exe");
        assert_eq!(quote_program(r#""C:\a b\c.exe""#), r#""C:\a b\c.exe""#);
    }

    /// Programs started while the disk is slow: a channel stands in for what
    /// is waited for.
    #[cfg(unix)]
    mod starting {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        use super::super::{GridSize, Resume, SpawnSpec, StartAs, TerminalHandle};
        use crate::command::Event;
        use crate::model::PaneId;
        use crate::session::shell::ShellCommand;

        fn terminal() -> (TerminalHandle, async_channel::Receiver<Event>) {
            let (tx, rx) = async_channel::unbounded();
            (TerminalHandle::new(PaneId(1), tx, Default::default(), 100, GridSize::default(), Default::default()), rx)
        }

        fn sh(script: &str) -> SpawnSpec {
            let args = vec!["-c".to_owned(), script.to_owned()];
            let shell = ShellCommand { program: "sh".into(), args };
            SpawnSpec { shell, cwd: std::env::temp_dir(), env: Default::default(), raw_args: false }
        }

        fn text(t: &TerminalHandle) -> String {
            t.with_content(|c| c.text())
        }

        fn wait(what: &str, t: &TerminalHandle, done: impl Fn() -> bool) {
            let until = Instant::now() + Duration::from_secs(15);
            while !done() {
                assert!(Instant::now() < until, "timed out waiting for {what}:\n{}", text(t));
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        #[test]
        fn what_is_typed_and_resized_meanwhile_reaches_the_program() {
            let (t, _events) = terminal();
            let (go, ready) = mpsc::channel::<()>();
            t.start(StartAs::default(), move |start| {
                ready.recv().unwrap();
                start.spawn(&sh("stty size; exec cat"), None).unwrap();
            });
            assert!(t.is_running() && t.shell_pid().is_none() && t.starting_since().is_some());
            t.text("typed early\r");
            t.type_soon("a line".into());
            t.resize(GridSize { cols: 61, rows: 17, ..GridSize::default() });
            assert!(!text(&t).contains("typed"));
            go.send(()).unwrap();
            wait("what was typed", &t, || text(&t).contains("typed early") && text(&t).contains("a line"));
            let shown = text(&t);
            assert!(shown.contains("17 61") && shown.find("a line") < shown.find("typed early"), "{shown}");
            assert!(t.shell_pid().is_some() && t.starting_since().is_none());
            t.shutdown();
        }

        fn command(line: &str) -> Option<Resume> {
            Some(Resume { agent: None, command: Some(line.into()) })
        }

        /// A start that resumes what it is told to once `ready` says so.
        fn resuming(t: &TerminalHandle, line: &str) -> mpsc::Sender<()> {
            let (go, ready) = mpsc::channel::<()>();
            t.start(StartAs { resume: command(line), ..StartAs::default() }, move |start| {
                ready.recv().unwrap();
                start.spawn(&sh("exec cat"), Some(Box::new(|from| from.command.clone()))).unwrap();
            });
            go
        }

        #[test]
        fn what_is_typed_goes_to_what_is_resumed_not_to_the_shell_before_it() {
            let (t, _events) = terminal();
            let go = resuming(&t, "the resume line");
            t.text("for the agent\r");
            assert!(t.waiting_since().is_some() && !t.starts_blank());
            go.send(()).unwrap();
            wait("the shell", &t, || t.shell_pid().is_some());
            // The shell runs, but not yet what it is for.
            t.text("and this too\r");
            wait("all of it", &t, || text(&t).matches("and this too").count() == 2);
            let shown = text(&t);
            let at = |what: &str| shown.find(what).unwrap_or_else(|| panic!("no {what:?}:\n{shown}"));
            assert!(at("the resume line") < at("for the agent") && at("for the agent") < at("and this too"), "{shown}");
            assert!(!shown.contains("linefor"), "not in one line:\n{shown}");
            assert!(t.waiting_since().is_none());
            t.shutdown();
        }

        #[test]
        fn what_is_resumed_can_be_changed_until_it_is_typed() {
            let (t, _events) = terminal();
            let go = resuming(&t, "not any more");
            t.change_resume(None);
            t.text("typed\r");
            go.send(()).unwrap();
            wait("what was typed", &t, || text(&t).contains("typed"));
            assert!(!text(&t).contains("not any more"), "{}", text(&t));

            let go = resuming(&t, "codex resume");
            t.type_line("claude instead");
            go.send(()).unwrap();
            wait("the other line", &t, || text(&t).contains("claude instead"));
            std::thread::sleep(Duration::from_millis(600));
            assert!(!text(&t).contains("codex resume"), "{}", text(&t));
            t.shutdown();
        }

        #[test]
        fn started_anew_or_closed_meanwhile_the_first_one_never_runs() {
            let (t, _events) = terminal();
            let (go, ready) = mpsc::channel::<()>();
            t.start(StartAs::default(), move |start| {
                ready.recv().unwrap();
                assert!(!start.is_wanted());
                start.spawn(&sh("echo first; exec cat"), None).unwrap();
                start.fail("the first failed");
            });
            t.start(StartAs::default(), |start| start.spawn(&sh("echo second; exec cat"), None).unwrap());
            go.send(()).unwrap();
            wait("the second one", &t, || text(&t).contains("second"));
            assert!(t.is_running() && !text(&t).contains("first"), "{}", text(&t));

            let (go, ready) = mpsc::channel::<()>();
            let (done, finished) = mpsc::channel::<()>();
            t.start(StartAs::default(), move |start| {
                ready.recv().unwrap();
                start.spawn(&sh("echo third; exec cat"), None).unwrap();
                done.send(()).unwrap();
            });
            t.shutdown();
            go.send(()).unwrap();
            finished.recv_timeout(Duration::from_secs(15)).unwrap();
            assert_eq!(t.shell_pid(), None, "closed before it ran");
        }

        #[test]
        fn one_that_cant_start_says_so_and_has_ended() {
            let (t, events) = terminal();
            t.start(StartAs::default(), |start| {
                let shell = ShellCommand { program: "/no/such/program".into(), args: Vec::new() };
                let missing = SpawnSpec { shell, ..sh("true") };
                let failed = start.spawn(&missing, None).is_err();
                start.fail(if failed { "it failed" } else { "it ran" });
            });
            wait("the notice", &t, || text(&t).contains("it failed"));
            assert_eq!(t.start_error().as_deref(), Some("it failed"));
            wait("its end", &t, || t.exit_status() == Some(None));
            let mut said = std::iter::from_fn(|| events.try_recv().ok());
            assert!(said.any(|e| matches!(e, Event::ProcessExited { code: None, .. })));
        }

        #[test]
        fn what_was_saved_shows_above_the_new_program() {
            let (t, _events) = terminal();
            let (go, ready) = mpsc::channel::<()>();
            t.restore(move || {
                ready.recv().unwrap();
                Some(b"from before\r\n".to_vec())
            });
            t.start(StartAs::default(), |start| start.spawn(&sh("echo from now; exec cat"), None).unwrap());
            t.text("typed early\r");
            assert!(t.is_restoring(), "nothing is saved over it");
            go.send(()).unwrap();
            wait("both", &t, || text(&t).contains("from now"));
            let shown = text(&t);
            assert!(shown.find("from before") < shown.find("from now"), "{shown}");
            assert!(!t.is_restoring());
            t.shutdown();
        }
    }

    /// A busy computer can start a program so slowly that ConPTY's clear of
    /// the screen comes once the helper's terminal shows here.
    #[cfg(windows)]
    #[test]
    fn earlier_output_stays_when_conpty_clears_late() {
        use super::*;

        /// What a helper sends, all of it there already.
        struct Sent(std::io::Cursor<Vec<u8>>);
        impl std::io::Read for Sent {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(buf)
            }
        }
        impl Duplex for Sent {
            fn set_read_timeout(&self, _: Option<Duration>) -> std::io::Result<()> {
                Ok(())
            }
        }

        // Of a clear that comes after ConPTY's own, the program meant it.
        for (cleared, stays) in [(false, true), (true, false)] {
            let (events, _rx) = async_channel::unbounded();
            let size = GridSize { cols: 40, rows: 6, cell_width: 1, cell_height: 1 };
            let t = TerminalHandle::new(PaneId(1), events, Default::default(), 1000, size, Default::default());
            let mut sent = Vec::new();
            proto::write_frame(&mut sent, proto::OUTPUT, b"from before\r\n\x1b[2J\x1b[H").unwrap();
            proto::write_frame(&mut sent, proto::OUTPUT, b"\x1b[2J\x1b[H$ ").unwrap();
            let reader = FrameReader::new(Box::new(Sent(std::io::Cursor::new(sent))) as Box<dyn Duplex>);
            let (version, key) = (proto::VERSION, None);
            let welcome = Welcome { version, shell_pid: 1, title: None, status_busy: false, cwd: None, key, cleared };
            read_host(&t.0, 1, reader, &HostLink::new().0, Some(welcome), true);
            let shown = t.with_content(|c| c.text());
            assert!(shown.contains('$'), "{shown}");
            assert_eq!(shown.contains("from before"), stays, "cleared: {cleared}, {shown}");
        }
    }

    mod conpty {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::grid::{Dimensions, Scroll};
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::term::{self, Term};
        use alacritty_terminal::vte::ansi::Processor;

        use super::super::{GridSize, Pin, apply_pin, resize_like_conpty, room_for_conpty};

        fn term(cols: u16, rows: u16) -> Term<VoidListener> {
            let size = GridSize { cols, rows, cell_width: 1, cell_height: 1 };
            Term::new(term::Config::default(), &size, VoidListener)
        }

        fn feed(t: &mut Term<VoidListener>, s: &str) {
            let mut p: Processor = Processor::new();
            p.advance(t, s.as_bytes());
        }

        fn row(t: &Term<VoidListener>, line: i32) -> String {
            let g = t.grid();
            (0..g.columns()).map(|c| g[Line(line)][Column(c)].c).collect::<String>().trim_end().to_owned()
        }

        /// The rows on screen, scrolled back as the view is.
        fn view(t: &Term<VoidListener>) -> Vec<String> {
            let offset = t.grid().display_offset() as i32;
            (0..t.screen_lines() as i32).map(|r| row(t, r - offset)).collect()
        }

        /// A restored session as a shell on Windows starts: the old output
        /// is moved into the history, then ConPTY clears and draws its prompt.
        fn restored() -> (Term<VoidListener>, Pin) {
            let mut t = term(20, 6);
            for i in 1..=8 {
                feed(&mut t, &format!("old-{i}\r\n"));
            }
            feed(&mut t, "-- restored --\r\n");
            let mut pin = room_for_conpty(&mut t);
            pin.screen_cleared();
            feed(&mut t, "\x1b[2J\x1b[H\r\n$ ");
            apply_pin(&mut t, &mut pin, false);
            (t, pin)
        }

        #[test]
        fn earlier_output_stays_above_the_new_prompt() {
            let (mut t, mut pin) = restored();
            assert_eq!(view(&t), ["old-6", "old-7", "old-8", "-- restored --", "", "$"]);

            // Typing jumps to the newest output, which is the pinned view.
            t.scroll_display(Scroll::Bottom);
            apply_pin(&mut t, &mut pin, true);
            assert_eq!(view(&t)[5], "$");

            // Output follows on, pulling the earlier lines up.
            feed(&mut t, "ls\r\na b\r\n$ ");
            apply_pin(&mut t, &mut pin, false);
            assert_eq!(view(&t), ["old-8", "-- restored --", "", "$ ls", "a b", "$"]);
            assert!(matches!(pin, Pin::On { .. }));

            // Once it reaches the bottom row, the view is a plain one again.
            feed(&mut t, "x\r\ny\r\nz\r\n$ ");
            apply_pin(&mut t, &mut pin, false);
            assert_eq!(pin, Pin::Off);
            assert_eq!(t.grid().display_offset(), 0);
            assert_eq!(view(&t)[5], "$");
            assert_eq!(view(&t)[0], "$ ls");
        }

        #[test]
        fn a_new_terminal_is_not_pinned() {
            let mut t = term(20, 6);
            assert_eq!(room_for_conpty(&mut t), Pin::Off);
            assert_eq!(t.grid().history_size(), 0);
        }

        #[test]
        fn a_program_clearing_the_screen_ends_the_pin() {
            let (mut t, mut pin) = restored();
            pin.screen_cleared();
            feed(&mut t, "\x1b[H\x1b[2J$ ");
            apply_pin(&mut t, &mut pin, false);
            assert_eq!(pin, Pin::Off);
            assert_eq!(t.grid().display_offset(), 0);
            assert_eq!(view(&t)[0], "$");
        }

        #[test]
        fn scrolling_back_further_stops_following() {
            let (mut t, mut pin) = restored();
            t.scroll_display(Scroll::Delta(2));
            apply_pin(&mut t, &mut pin, true);
            assert_eq!(view(&t)[0], "old-4");
            feed(&mut t, "echo\r\n$ ");
            apply_pin(&mut t, &mut pin, false);
            assert_eq!(view(&t)[0], "old-4", "the view stays where the user put it");

            // Scrolling down can't go past the pinned view.
            t.scroll_display(Scroll::Bottom);
            apply_pin(&mut t, &mut pin, true);
            assert_eq!(view(&t)[5], "$");
            assert_eq!(view(&t)[0], "old-7");
        }

        #[test]
        fn output_below_the_cursor_stays_in_sight() {
            let (mut t, mut pin) = restored();
            // Claude Code keeps the cursor in its input box, above its status line.
            feed(&mut t, "claude\r\n> \r\nstatus\x1b[A\x1b[3G");
            apply_pin(&mut t, &mut pin, false);
            assert_eq!(view(&t), ["old-8", "-- restored --", "", "$ claude", ">", "status"]);

            // Scrolling down still ends there.
            t.scroll_display(Scroll::Bottom);
            apply_pin(&mut t, &mut pin, true);
            assert_eq!(view(&t)[5], "status");

            // A menu opening below moves the view up. Closing, it leaves its
            // row in the view, as on a screen that had scrolled for it.
            feed(&mut t, "\x1b[2B\r\x1b[Kmenu\x1b[2A\x1b[3G");
            apply_pin(&mut t, &mut pin, false);
            assert_eq!(view(&t), ["-- restored --", "", "$ claude", ">", "status", "menu"]);
            feed(&mut t, "\x1b[2B\r\x1b[K\x1b[2A\x1b[3G");
            apply_pin(&mut t, &mut pin, false);
            assert_eq!(view(&t), ["-- restored --", "", "$ claude", ">", "status", ""]);

            // Output below the cursor reaching the bottom row ends the pin.
            feed(&mut t, "\x1b[3B\r\x1b[Kmore\x1b[3A\x1b[3G");
            apply_pin(&mut t, &mut pin, false);
            assert_eq!(pin, Pin::Off);
            assert_eq!(view(&t)[5], "more");
        }

        #[test]
        fn a_resize_measures_the_output_anew() {
            let (mut t, mut pin) = restored();
            feed(&mut t, "claude\r\n> \r\nstatus\r\nmenu\x1b[2A\x1b[3G");
            apply_pin(&mut t, &mut pin, false);
            feed(&mut t, "\x1b[2B\r\x1b[K\x1b[2A\x1b[3G");
            apply_pin(&mut t, &mut pin, false);

            // One row less: the row the menu left would be the bottom one.
            resize_like_conpty(&mut t, GridSize { cols: 20, rows: 5, cell_width: 1, cell_height: 1 });
            pin.resized();
            apply_pin(&mut t, &mut pin, false);
            assert!(matches!(pin, Pin::On { .. }));
            assert_eq!(view(&t), ["-- restored --", "", "$ claude", ">", "status"]);
        }

        #[test]
        fn growing_keeps_the_history() {
            let mut t = term(10, 5);
            feed(&mut t, &(1..=12).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\r\n"));
            assert_eq!(t.grid().history_size(), 7);

            resize_like_conpty(&mut t, GridSize { cols: 12, rows: 8, cell_width: 1, cell_height: 1 });
            assert_eq!(t.grid().history_size(), 7);
            assert_eq!(t.grid().cursor.point.line, Line(4));
            assert_eq!(view(&t), ["l8", "l9", "l10", "l11", "l12", "", "", ""]);
            assert_eq!(row(&t, -1), "l7");

            // Shrinking works as before: the top lines go into the history.
            resize_like_conpty(&mut t, GridSize { cols: 12, rows: 3, cell_width: 1, cell_height: 1 });
            assert_eq!(view(&t), ["l10", "l11", "l12"]);
            assert_eq!(t.grid().history_size(), 9);
        }
    }
}
