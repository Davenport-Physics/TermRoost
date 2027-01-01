//! Finds which coding agent runs in each terminal, and its current session id.
//!
//! Each agent keeps its own record of live sessions, keyed by process id:
//!
//! * **Claude Code** writes `~/.claude/sessions/<pid>.json` (`sessionId`,
//!   `procStart`) and rewrites it when `/clear` starts a new session.
//! * **Grok** lists `{session_id, pid, pid_start}` in `~/.grok/active_sessions.json`.
//! * **Codex** has no per-process record: since 0.169 every terminal UI talks
//!   to one shared app-server daemon, which owns all threads. A Codex terminal
//!   is matched to its thread by, in order: the id on its command line
//!   (`codex resume <id>`); the thread files the process itself holds open
//!   (Linux, older non-daemon versions); Codex's thread table — the newest
//!   user thread in the process's directory created after it started (several
//!   Codex instances in one directory are matched latest-started first); and
//!   finally the rollout files on disk.
//! * **Antigravity** (`agy`) holds its active conversation files open
//!   (`~/.gemini/antigravity-cli/presence/<id>.lock` and `conversations/<id>.db`),
//!   so on Linux the process's open descriptors identify its exact conversation.
//!   Elsewhere, it is matched from `~/.gemini/antigravity-cli/conversation_summaries.db`
//!   (the newest non-subagent conversation in the process's folder active since
//!   the process started) or the id on its command line (`agy --resume <id>`,
//!   `agy --conversation <id>`, `agy -r <id>`).
//! * **Mistral Vibe** (`vibe`) writes a lock per active session,
//!   `~/.vibe/logs/session/active/<id>.lock.json` (`process_id`, `session_id`,
//!   `acquired_at`), held by one process of its tree — not always the `vibe`
//!   launcher, which on Windows sits above several Python and Rust children.
//!   A terminal is matched to its session by the lock of a process below its
//!   shell (a lock whose holder started after it was acquired names a reused
//!   process id and is ignored), or by the id on the launcher's command line
//!   (`vibe --resume <id>`, `vibe --session-id <id>`).
//!
//! The detector walks each terminal's process tree (the shell and everything
//! below it) and looks every process up in those records. So agents are found
//! whether they were started from TerminalRooster or typed by hand, and a new
//! session (`/clear`, `/new`, `/resume …`) is picked up on the next scan.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::agent::{self, AgentKind};
use crate::codex_hook::HookReport;
use crate::model::PaneId;

/// Where each agent keeps its state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentHomes {
    pub claude: PathBuf,
    pub codex: PathBuf,
    pub grok: PathBuf,
    pub antigravity: PathBuf,
    pub vibe: PathBuf,
}

impl Default for AgentHomes {
    fn default() -> Self {
        Self::from_env()
    }
}

impl AgentHomes {
    /// `~/.claude`, `~/.codex`, `~/.grok`, `~/.gemini/antigravity-cli` and
    /// `~/.vibe`, honouring `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GROK_HOME`,
    /// `ANTIGRAVITY_APP_DATA_DIR`, `ANTIGRAVITY_GEMINI_DIR` and `VIBE_HOME`.
    pub fn from_env() -> AgentHomes {
        let home = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()).unwrap_or_default();
        let pick = |var: &str, dir: &str| {
            std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(dir))
        };
        let antigravity = std::env::var_os("ANTIGRAVITY_APP_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| pick("ANTIGRAVITY_GEMINI_DIR", ".gemini").join("antigravity-cli"));
        AgentHomes {
            claude: pick("CLAUDE_CONFIG_DIR", ".claude"),
            codex: pick("CODEX_HOME", ".codex"),
            grok: pick("GROK_HOME", ".grok"),
            antigravity,
            vibe: pick("VIBE_HOME", ".vibe"),
        }
    }

    /// Whether a saved session exists on disk and can be resumed. Answers
    /// `true` when it cannot tell (e.g. an unknown directory layout).
    pub fn session_exists(&self, kind: AgentKind, id: &str) -> bool {
        match kind {
            AgentKind::Claude => any_subdir(&self.claude.join("projects"), |d| d.join(format!("{id}.jsonl")).is_file()),
            AgentKind::Grok => any_subdir(&self.grok.join("sessions"), |d| d.join(id).is_dir()),
            AgentKind::Codex => codex_rollout_exists(&self.codex.join("sessions"), id),
            AgentKind::Antigravity => antigravity_session_exists(&self.antigravity, id),
            AgentKind::Vibe => vibe_session_exists(&self.vibe, id),
        }
    }

    /// Whether Claude Code has saved the conversation `id`. Not when it has
    /// no folder for them, which [`Self::session_exists`] can't tell from
    /// one that is elsewhere: there the first of all conversations is to come.
    pub(crate) fn claude_has_saved(&self, id: &str) -> bool {
        self.claude.join("projects").is_dir() && self.session_exists(AgentKind::Claude, id)
    }
}

/// Looks for `conversations/<id>.db` or `conversations/<id>.pb`.
fn antigravity_session_exists(home: &Path, id: &str) -> bool {
    let dir = home.join("conversations");
    if !dir.is_dir() {
        return true;
    }
    dir.join(format!("{id}.db")).is_file() || dir.join(format!("{id}.pb")).is_file()
}

/// Looks for `logs/session/unified/<id>`, a saved session's folder. Vibe
/// saves nothing before the first message, so a session closed earlier is
/// started again rather than resumed.
fn vibe_session_exists(vibe_home: &Path, id: &str) -> bool {
    let unified = vibe_home.join("logs").join("session").join("unified");
    if !unified.is_dir() {
        // No unified-session folder: an older layout, which this cannot tell
        // from a session saved elsewhere.
        return true;
    }
    unified.join(id).is_dir()
}

fn any_subdir(dir: &Path, found: impl Fn(&Path) -> bool) -> bool {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.flatten().any(|e| found(&e.path())),
        Err(_) => true,
    }
}

/// Looks for `sessions/YYYY/MM/DD/rollout-*-<id>.jsonl`.
fn codex_rollout_exists(root: &Path, id: &str) -> bool {
    if !root.is_dir() {
        return true;
    }
    let suffix = format!("-{id}.jsonl");
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                dirs.push(path);
            } else if e.file_name().to_string_lossy().ends_with(&suffix) {
                return true;
            }
        }
    }
    false
}

/// An agent found running in a terminal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedAgent {
    pub kind: AgentKind,
    /// `None` for a Codex that has not started its first thread yet, or a Vibe
    /// whose session no lock or command line names yet.
    pub session_id: Option<String>,
    pub pid: u32,
}

/// Scans needed in a row without an agent before it counts as exited.
const MISSES_BEFORE_GONE: u8 = 2;

/// Scans terminals for running agents; see the module docs.
pub struct Detector {
    homes: AgentHomes,
    sys: Option<System>,
    last: HashMap<PaneId, ObservedAgent>,
    misses: HashMap<PaneId, u8>,
    /// Codex threads reported by the hook: pane -> (codex pid, thread id).
    pins: HashMap<PaneId, (u32, String)>,
}

impl Detector {
    pub fn new(homes: AgentHomes) -> Detector {
        let sys = System::new().map_err(|e| tracing::warn!(error = %e, "process inspection unavailable")).ok();
        Detector { homes, sys, last: HashMap::new(), misses: HashMap::new(), pins: HashMap::new() }
    }

    /// Scans the process trees below the given shells (`(pane, shell pid)`) and
    /// returns what changed since the previous scan: `Some` when an agent
    /// appeared or its session changed, `None` once a seen agent has exited.
    ///
    /// `submits` holds when Enter was last pressed in each terminal, and
    /// `reports` the Codex hook reports since the previous scan.
    pub fn scan(&mut self, shells: &[(PaneId, u32)]) -> Vec<(PaneId, Option<ObservedAgent>)> {
        self.scan_with(shells, &HashMap::new(), &[])
    }

    pub(crate) fn scan_with(
        &mut self,
        shells: &[(PaneId, u32)],
        submits: &HashMap<PaneId, Vec<SystemTime>>,
        reports: &[HookReport],
    ) -> Vec<(PaneId, Option<ObservedAgent>)> {
        let found = self.observe(shells, submits, reports);
        let mut changes = Vec::new();
        for (pane, _) in shells {
            match found.get(pane) {
                Some(obs) => {
                    self.misses.remove(pane);
                    if self.last.get(pane) != Some(obs) {
                        self.last.insert(*pane, obs.clone());
                        changes.push((*pane, Some(obs.clone())));
                    }
                }
                None if self.last.contains_key(pane) => {
                    let misses = self.misses.entry(*pane).or_default();
                    *misses += 1;
                    if *misses >= MISSES_BEFORE_GONE {
                        self.last.remove(pane);
                        self.misses.remove(pane);
                        changes.push((*pane, None));
                    }
                }
                None => {}
            }
        }
        let live: HashSet<PaneId> = shells.iter().map(|(p, _)| *p).collect();
        self.last.retain(|p, _| live.contains(p));
        self.misses.retain(|p, _| live.contains(p));
        changes
    }

    fn observe(
        &mut self,
        shells: &[(PaneId, u32)],
        submits: &HashMap<PaneId, Vec<SystemTime>>,
        reports: &[HookReport],
    ) -> HashMap<PaneId, ObservedAgent> {
        let homes = &self.homes;
        let Some(sys) = self.sys.as_mut() else { return HashMap::new() };
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            // Working directories are read below, only for Codex processes.
            ProcessRefreshKind::nothing().without_tasks().with_cmd(UpdateKind::OnlyIfNotSet),
        );
        let mut children = children_of(sys);
        for kids in children.values_mut() {
            kids.sort();
        }
        let grok = read_grok_registry(&homes.grok);
        let vibe = read_vibe_registry(&homes.vibe);
        let mut out = HashMap::new();
        let mut codex = Vec::new();
        let mut antigravity = Vec::new();
        let mut vibes = Vec::new();

        for (pane, shell) in shells {
            // Breadth first: the agent closest to the shell wins (an agent may
            // itself run other agents as tools, and Codex's daemon is a child
            // of the first Codex).
            let mut queue = VecDeque::from([Pid::from_u32(*shell)]);
            while let Some(pid) = queue.pop_front() {
                match sys.process(pid).and_then(|p| identify(homes, pid, p, &grok, &vibe)) {
                    Some(Hit::Agent(obs)) => {
                        out.insert(*pane, obs);
                        break;
                    }
                    Some(Hit::Codex(c)) => {
                        codex.push((*pane, c));
                        break;
                    }
                    Some(Hit::Antigravity(a)) => {
                        antigravity.push((*pane, a));
                        break;
                    }
                    Some(Hit::Vibe(v)) => {
                        vibes.push((*pane, v));
                        break;
                    }
                    None => {}
                }
                if let Some(kids) = children.get(&pid) {
                    queue.extend(kids.iter().copied());
                }
            }
        }

        if !codex.is_empty() || !antigravity.is_empty() {
            let pids: Vec<Pid> = codex
                .iter()
                .map(|(_, c)| Pid::from_u32(c.pid))
                .chain(antigravity.iter().map(|(_, a)| Pid::from_u32(a.pid)))
                .collect();
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&pids),
                false,
                ProcessRefreshKind::nothing().without_tasks().with_cwd(UpdateKind::Always),
            );
            for (_, c) in &mut codex {
                c.cwd = sys.process(Pid::from_u32(c.pid)).and_then(|p| p.cwd()).map(Path::to_path_buf);
            }
            for (_, a) in &mut antigravity {
                a.cwd = sys.process(Pid::from_u32(a.pid)).and_then(|p| p.cwd()).map(Path::to_path_buf);
            }
        }
        // Hook reports name the thread exactly; pin it to the right terminal.
        for r in reports {
            let candidates: Vec<(PaneId, &CodexProcess)> = codex
                .iter()
                .filter(|(_, c)| c.cwd.as_deref().is_some_and(|cwd| agent::same_dir(cwd, &r.cwd)))
                .map(|(p, c)| (*p, c))
                .collect();
            if let Some(pane) = attribute(r, &candidates, submits)
                && let Some((_, c)) = candidates.iter().find(|(p, _)| *p == pane)
            {
                tracing::debug!(%pane, thread = %r.session_id, event = %r.event, "codex hook report");
                self.pins.insert(pane, (c.pid, r.session_id.clone()));
            }
        }
        // A pin lasts as long as the Codex process it was made for.
        self.pins.retain(|pane, (pid, _)| codex.iter().any(|(p, c)| p == pane && c.pid == *pid));

        // Latest-started first: a later Codex can only own threads created
        // after it started, so it has fewer candidates.
        codex.sort_by_key(|(_, c)| std::cmp::Reverse(c.started));
        let mut claimed: HashSet<String> = self.pins.values().map(|(_, id)| id.clone()).collect();
        for (pane, c) in codex {
            let pinned = self.pins.get(&pane).map(|(_, id)| id.clone());
            let id = pinned.or_else(|| codex_thread(&homes.codex, &c, &claimed));
            if let Some(id) = &id {
                claimed.insert(id.clone());
            }
            out.insert(pane, ObservedAgent { kind: AgentKind::Codex, session_id: id, pid: c.pid });
        }

        antigravity.sort_by_key(|(_, a)| std::cmp::Reverse(a.started));
        let mut agy_claimed: HashSet<String> = HashSet::new();
        for (pane, a) in antigravity {
            let id = antigravity_conversation(&homes.antigravity, &a, &agy_claimed);
            if let Some(id) = &id {
                agy_claimed.insert(id.clone());
            }
            out.insert(pane, ObservedAgent { kind: AgentKind::Antigravity, session_id: id, pid: a.pid });
        }

        // A Vibe launcher's session is resolved from the locks held by the
        // processes below it, which the walk above did not visit.
        for (pane, v) in vibes {
            let id = vibe_session(&vibe, &children, sys, &v);
            out.insert(pane, ObservedAgent { kind: AgentKind::Vibe, session_id: id, pid: v.pid });
        }
        out
    }
}

/// A program running in a terminal, below its shell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Program {
    /// The process name without `.exe` (`node`), or the agent's name (`Claude Code`).
    pub name: String,
    /// The coding agent this is.
    pub agent: Option<AgentKind>,
    /// The coding agent that runs it: one of the agent's commands, such as a
    /// dev server it left running in the background.
    pub started_by: Option<AgentKind>,
}

impl Detector {
    /// What runs below each shell; see [`Procs::programs_below`].
    pub(crate) fn programs(&mut self, shells: &[(PaneId, u32)]) -> HashMap<PaneId, Vec<Program>> {
        let Some(sys) = self.sys.as_mut() else { return HashMap::new() };
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().without_tasks().with_cmd(UpdateKind::OnlyIfNotSet),
        );
        self.programs_seen(shells)
    }

    /// Like [`Self::programs`], from the processes as the last refresh saw them.
    pub(crate) fn programs_seen(&self, shells: &[(PaneId, u32)]) -> HashMap<PaneId, Vec<Program>> {
        let Some(sys) = self.sys.as_ref() else { return HashMap::new() };
        let procs = Procs::below(sys, shells.iter().map(|(_, shell)| *shell));
        shells.iter().map(|(pane, shell)| (*pane, procs.programs_below(*shell))).collect()
    }
}

/// Helpers nobody started on purpose: console hosts, and the processes
/// wsl.exe always keeps (what runs inside WSL can't be seen).
const HELPERS: &[&str] = &["conhost", "openconsole", "wslhost", "wslrelay"];

/// What the walks below need to know about a process.
#[derive(Debug)]
struct Proc {
    /// Lowercased name without extension (`bash`).
    stem: String,
    /// The name as shown, without `.exe` (`PING`).
    shown: String,
    /// The command line after the program.
    args: Vec<std::ffi::OsString>,
    agent: Option<AgentKind>,
}

/// The processes below some shells, with who started whom.
#[derive(Debug, Default)]
struct Procs {
    procs: HashMap<u32, Proc>,
    children: HashMap<u32, Vec<u32>>,
}

impl Procs {
    /// The given processes and everything below them.
    fn below(sys: &System, roots: impl IntoIterator<Item = u32>) -> Procs {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, kids) in children_of(sys) {
            children.insert(pid.as_u32(), kids.iter().map(|k| k.as_u32()).collect());
        }
        for kids in children.values_mut() {
            kids.sort_unstable();
        }
        let mut procs = HashMap::new();
        let mut queue: Vec<u32> = roots.into_iter().collect();
        while let Some(pid) = queue.pop() {
            if procs.contains_key(&pid) {
                continue;
            }
            let Some(p) = sys.process(Pid::from_u32(pid)) else { continue };
            let proc = Proc {
                stem: stem(p.name()),
                shown: without_exe(&p.name().to_string_lossy()).to_owned(),
                args: p.cmd().get(1..).unwrap_or_default().to_vec(),
                agent: AgentKind::ALL.into_iter().find(|k| runs(p, k.as_str())),
            };
            procs.insert(pid, proc);
            queue.extend(children.get(&pid).into_iter().flatten().copied());
        }
        Procs { procs, children }
    }

    fn kids(&self, pid: u32) -> impl Iterator<Item = u32> + '_ {
        self.children.get(&pid).into_iter().flatten().copied()
    }

    /// What runs below a terminal's shell: the programs the shell started,
    /// not their own children, except the commands of coding agents (see
    /// [`Self::agent_commands`]). Shell forks (MSYS bash starts programs from
    /// a copy of itself) are looked through.
    fn programs_below(&self, shell: u32) -> Vec<Program> {
        let Some(shell_name) = self.procs.get(&shell).map(|p| p.stem.as_str()) else { return Vec::new() };
        let mut out: Vec<Program> = Vec::new();
        let mut add = |program: Program| {
            if !out.contains(&program) {
                out.push(program);
            }
        };
        let mut seen = HashSet::from([shell]);
        let mut queue: VecDeque<u32> = self.kids(shell).collect();
        while let Some(pid) = queue.pop_front() {
            if !seen.insert(pid) {
                continue;
            }
            let Some(p) = self.procs.get(&pid) else { continue };
            if p.stem == shell_name {
                queue.extend(self.kids(pid));
                continue;
            }
            if HELPERS.contains(&p.stem.as_str()) {
                continue;
            }
            match p.agent {
                Some(kind) => {
                    add(Program { name: kind.label().to_owned(), agent: Some(kind), started_by: None });
                    for name in self.agent_commands(pid, kind) {
                        add(Program { name, agent: None, started_by: Some(kind) });
                    }
                }
                None => add(Program { name: p.shown.clone(), agent: None, started_by: None }),
            }
        }
        out
    }

    /// The commands a coding agent runs, by the programs they run. Agents
    /// run commands through a shell (`bash -c …`, `cmd /c …`), in the
    /// foreground or left in the background; what they start directly is
    /// their own machinery (language servers, MCP servers) and is left out.
    ///
    /// Most agents start their command shells directly, so only their
    /// children are looked at. Vibe runs them in worker processes several
    /// levels below its launcher, so its whole tree is searched, stopping at
    /// another agent's subtree. A command whose program can't be seen (a
    /// builtin, or an MSYS tool, which leaves the Windows process tree) is
    /// named by its shell.
    fn agent_commands(&self, agent: u32, kind: AgentKind) -> Vec<String> {
        // The shells to look under.
        let mut shells: Vec<u32> = Vec::new();
        let mut pending: VecDeque<u32> = self.kids(agent).collect();
        let mut searched = HashSet::from([agent]);
        while let Some(pid) = pending.pop_front() {
            if !searched.insert(pid) {
                continue;
            }
            let Some(p) = self.procs.get(&pid) else { continue };
            if SHELLS.contains(&p.stem.as_str()) {
                if !interactive_shell(&p.stem, &p.args) {
                    shells.push(pid);
                }
            } else if kind == AgentKind::Vibe && p.agent.is_none_or(|k| k == kind) {
                pending.extend(self.kids(pid));
            }
        }
        let mut out: Vec<String> = Vec::new();
        let mut seen = HashSet::from([agent]);
        for command in shells {
            let Some(p) = self.procs.get(&command) else { continue };
            let mut shell = &p.shown;
            let mut found = Vec::new();
            let mut queue = VecDeque::from([command]);
            while let Some(pid) = queue.pop_front() {
                if !seen.insert(pid) {
                    continue;
                }
                let Some(p) = self.procs.get(&pid) else { continue };
                let stem = p.stem.as_str();
                if SHELLS.contains(&stem) || LAUNCHERS.contains(&stem) {
                    if SHELLS.contains(&stem) {
                        shell = &p.shown;
                    }
                    queue.extend(self.kids(pid));
                } else if !HELPERS.contains(&stem) {
                    found.push(p.agent.map(|k| k.label().to_owned()).unwrap_or_else(|| p.shown.clone()));
                }
            }
            if found.is_empty() {
                found.push(shell.clone());
            }
            for name in found {
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        out
    }
}

/// A process name without a Windows `.exe` (any case): `PING.EXE` -> `PING`.
fn without_exe(name: &str) -> &str {
    match name.len().checked_sub(4).and_then(|i| Some((i, name.get(i..)?))) {
        Some((i, ext)) if ext.eq_ignore_ascii_case(".exe") => &name[..i],
        _ => name,
    }
}

/// Which terminal a hook report belongs to: the only Codex in that folder, or
/// the one that most recently submitted a prompt (or started) before the
/// event. The pane id the hook saw is used only to break a tie.
fn attribute(
    r: &HookReport,
    candidates: &[(PaneId, &CodexProcess)],
    submits: &HashMap<PaneId, Vec<SystemTime>>,
) -> Option<PaneId> {
    match candidates {
        [] => None,
        [(pane, _)] => Some(*pane),
        _ => {
            let latest = r.at + Duration::from_millis(500);
            let mut ranked: Vec<(SystemTime, PaneId)> = candidates
                .iter()
                .filter_map(|(pane, c)| {
                    let started = UNIX_EPOCH + Duration::from_secs(c.started);
                    let typed = submits.get(pane).into_iter().flatten().copied();
                    typed.chain([started]).filter(|t| *t <= latest).max().map(|t| (t, *pane))
                })
                .collect();
            ranked.sort();
            match ranked.as_slice() {
                [.., (a, _), (b, pane)] if b > a => Some(*pane),
                [(_, pane)] => Some(*pane),
                _ => r.env_pane.filter(|e| candidates.iter().any(|(p, _)| p == e)),
            }
        }
    }
}

/// Shells. The terminal's own shell may have any arguments; a shell started
/// inside it counts as idle only without a script or command to run (`bash`,
/// not `bash build.sh` or `pwsh -Command …`).
pub(crate) const SHELLS: &[&str] =
    &["bash", "sh", "dash", "zsh", "fish", "ksh", "mksh", "tcsh", "csh", "nu", "elvish", "pwsh", "powershell", "cmd"];

/// Programs that only start a shell and wait for it: MSYS2's launcher runs
/// `env … bash --login`, and console hosts.
const LAUNCHERS: &[&str] = &["env", "conhost", "openconsole"];

/// Whether a nested shell was started to sit at a prompt: only flags, and
/// none that runs a command or script. Unknown flag values count as busy.
fn interactive_shell(name: &str, args: &[std::ffi::OsString]) -> bool {
    args.iter().all(|a| {
        let a = a.to_string_lossy().to_lowercase();
        match name {
            "cmd" => a.starts_with('/') && !matches!(a.as_str(), "/c" | "/k" | "/r"),
            // PowerShell accepts any unambiguous prefix of a parameter name.
            "pwsh" | "powershell" => a.strip_prefix('-').is_some_and(|f| {
                let runs = ["command", "file", "encodedcommand", "commandwithargs"].iter().any(|p| p.starts_with(f));
                !f.is_empty() && !runs && f != "ec" && f != "cwa"
            }),
            // `-c` runs a command, also inside a cluster such as `-lc`.
            _ => a.starts_with("--") || a.strip_prefix('-').is_some_and(|f| !f.is_empty() && !f.contains('c')),
        }
    })
}

/// The terminals (`(pane, shell pid)`) with only an idle shell in them, so
/// restarting them loses no work. Anything unknown counts as busy, such as
/// WSL, whose programs Windows cannot see.
pub(crate) fn idle_shells(shells: &[(PaneId, u32)]) -> HashSet<PaneId> {
    if shells.is_empty() {
        return HashSet::new();
    }
    let Ok(mut sys) = System::new() else { return HashSet::new() };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
    let children = children_of(&sys);
    let trees: Vec<(PaneId, Vec<Pid>)> = shells.iter().map(|(pane, shell)| (*pane, tree(&children, *shell))).collect();
    // Command lines are slow to read on Windows: only for these processes.
    let pids: Vec<Pid> = trees.iter().flat_map(|(_, t)| t.iter().copied()).collect();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        false,
        ProcessRefreshKind::nothing().without_tasks().with_cmd(UpdateKind::Always),
    );
    let idle = |tree: &[Pid]| {
        tree.iter().enumerate().all(|(i, pid)| {
            let Some(p) = sys.process(*pid) else { return false };
            let name = stem(p.name());
            let shell = SHELLS.contains(&name.as_str());
            let args = p.cmd().get(1..).unwrap_or_default();
            LAUNCHERS.contains(&name.as_str()) || (shell && (i == 0 || interactive_shell(&name, args)))
        })
    };
    trees.iter().filter(|(_, tree)| idle(tree)).map(|(pane, _)| *pane).collect()
}

/// The process that started `p`, if it still runs. A process whose parent
/// is gone keeps that parent's id, which a newer process may have by now: a
/// process that started after `p` is not its parent.
fn parent_of(sys: &System, p: &Process) -> Option<Pid> {
    let parent = p.parent()?;
    sys.process(parent).is_some_and(|pp| pp.start_time() <= p.start_time()).then_some(parent)
}

/// Each process's children (see [`parent_of`]).
fn children_of(sys: &System) -> HashMap<Pid, Vec<Pid>> {
    let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
    for (pid, p) in sys.processes() {
        if let Some(parent) = parent_of(sys, p) {
            children.entry(parent).or_default().push(*pid);
        }
    }
    children
}

/// A process and everything below it, without looping on reused process ids.
fn tree(children: &HashMap<Pid, Vec<Pid>>, root: u32) -> Vec<Pid> {
    let mut seen = vec![Pid::from_u32(root)];
    let mut i = 0;
    while let Some(pid) = seen.get(i).copied() {
        for kid in children.get(&pid).into_iter().flatten() {
            if !seen.contains(kid) {
                seen.push(*kid);
            }
        }
        i += 1;
    }
    seen
}

/// Ends process `root` and every process below it. Returns their ids, to
/// wait for.
pub(crate) fn end_tree(root: u32) -> Vec<u32> {
    let Ok(mut sys) = System::new() else { return Vec::new() };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
    let tree = tree(&children_of(&sys), root);
    for process in tree.iter().filter_map(|pid| sys.process(*pid)) {
        process.kill();
    }
    tree.into_iter().map(Pid::as_u32).collect()
}

/// The given shells and every process below them that is running now.
pub(crate) fn process_trees(shells: &[u32]) -> Vec<u32> {
    let Ok(mut sys) = System::new() else { return shells.to_vec() };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
    let children = children_of(&sys);
    let mut out: Vec<u32> = shells.iter().flat_map(|s| tree(&children, *s)).map(|p| p.as_u32()).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// `pid` and the processes above it, nearest first: its parent, the
/// parent's parent, and so on, up to one whose parent is gone (see
/// [`parent_of`]).
pub(crate) fn ancestors(pid: u32) -> Vec<u32> {
    let mut out = vec![pid];
    let Ok(mut sys) = System::new() else { return out };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
    let mut at = Pid::from_u32(pid);
    while let Some(child) = sys.process(at)
        && let Some(parent) = parent_of(&sys, child)
        && !out.contains(&parent.as_u32())
    {
        out.push(parent.as_u32());
        at = parent;
    }
    out
}

/// Waits until none of `pids` runs any more, for at most `timeout`; returns
/// whether they all exited. A process id taken over by a new process counts
/// as exited.
pub(crate) fn wait_for_exit(pids: &[u32], timeout: Duration) -> bool {
    let Ok(mut sys) = System::new() else { return false };
    let pids: Vec<Pid> = pids.iter().map(|p| Pid::from_u32(*p)).collect();
    let refresh = |sys: &mut System| {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing().without_tasks(),
        );
    };
    refresh(&mut sys);
    let started: HashMap<Pid, u64> = pids.iter().filter_map(|p| Some((*p, sys.process(*p)?.start_time()))).collect();
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let alive = started.iter().any(|(pid, start)| sys.process(*pid).is_some_and(|p| p.start_time() == *start));
        if !alive {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
        refresh(&mut sys);
    }
}

/// A process working in a folder, see [`processes_in`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderProcess {
    pub pid: u32,
    /// Its program's file name (`cmd.exe`).
    pub name: String,
    start: u64,
}

/// The processes whose working directory is in `dir` or below, or whose
/// program is: Windows cannot delete a folder while they run. Leaves out
/// this process, its own children, and the processes of `shells` (the
/// terminals' shells, which are stopped another way) and below them.
pub fn processes_in(dir: &Path, shells: &[u32]) -> Vec<FolderProcess> {
    let Ok(mut sys) = System::new() else { return Vec::new() };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks().with_cwd(UpdateKind::Always).with_exe(UpdateKind::Always),
    );
    let children = children_of(&sys);
    let skip: HashSet<Pid> = shells.iter().flat_map(|s| tree(&children, *s)).collect();
    let me = Pid::from_u32(std::process::id());
    // The system gives a process's folders with links resolved (macOS's
    // `/var` and `/tmp` are links into `/private`); `dir` may go through one.
    let real = std::fs::canonicalize(dir).ok().filter(|real| real != dir);
    let within = |path: Option<&Path>| {
        path.is_some_and(|p| {
            crate::git::is_within(p, dir) || real.as_deref().is_some_and(|r| crate::git::is_within(p, r))
        })
    };
    let mut found: Vec<FolderProcess> = sys
        .processes()
        .iter()
        .filter(|(pid, p)| **pid != me && parent_of(&sys, p) != Some(me) && !skip.contains(pid))
        .filter(|(_, p)| within(p.cwd()) || within(p.exe()))
        .map(|(pid, p)| FolderProcess {
            pid: pid.as_u32(),
            name: p.name().to_string_lossy().into_owned(),
            start: p.start_time(),
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name).then(a.pid.cmp(&b.pid)));
    found
}

/// Ends the given processes, except ones that exited meanwhile (their id
/// may belong to another process by now). Returns the ids of those ended,
/// to wait for (see [`crate::LeftDir::wait`]).
pub fn end_processes(procs: &[FolderProcess]) -> Vec<u32> {
    let Ok(mut sys) = System::new() else { return Vec::new() };
    let pids: Vec<Pid> = procs.iter().map(|p| Pid::from_u32(p.pid)).collect();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    procs
        .iter()
        .filter(|f| sys.process(Pid::from_u32(f.pid)).is_some_and(|p| p.start_time() == f.start && p.kill()))
        .map(|f| f.pid)
        .collect()
}

/// A job of its own for `process`, a terminal's shell just started: what it
/// starts from then on is in the job too, so [`end_unless_exited`] can end
/// them all at once, one being started just then included, and without
/// listing every process, which takes seconds on a busy computer. What it
/// started before is moved in (see [`adopt_children`]). Programs that start
/// theirs away from any job still may. `None` if Windows refuses.
#[cfg(windows)]
pub(crate) fn own_job(process: &std::os::windows::io::OwnedHandle) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };

    // SAFETY: no attributes, no name.
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return None;
    }
    // SAFETY: a new handle, owned from here on.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    // SAFETY: all zeros is a valid value of this plain C struct.
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
    let size = u32::try_from(std::mem::size_of_val(&limits)).ok()?;
    // SAFETY: `limits` is the struct this class takes, `size` its size.
    let set = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size,
        )
    };
    // SAFETY: both handles are open.
    if set == 0 || unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
        return None;
    }
    adopt_children(&job, process);
    Some(job)
}

/// Moves into `job` the processes `shell` started before it went in, such as
/// `more` in `cmd /c "echo x & more"`, which can start within milliseconds.
#[cfg(windows)]
fn adopt_children(job: &std::os::windows::io::OwnedHandle, shell: &std::os::windows::io::OwnedHandle) {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    use windows_sys::Win32::System::Threading::{
        GetProcessId, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    // SAFETY: an open process handle.
    let shell_pid = unsafe { GetProcessId(shell.as_raw_handle()) };
    let shell_started = created(shell.as_raw_handle());
    // SAFETY: plain call; an invalid handle is checked for.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return;
    }
    // SAFETY: a new handle, owned from here on.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: u32::try_from(std::mem::size_of::<PROCESSENTRY32W>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: `entry` is sized as the calls require.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &raw mut entry) } != 0;
    while more {
        if entry.th32ParentProcessID == shell_pid
            && let Some(child) =
                open_process(entry.th32ProcessID, PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION)
            // An older process is another's whose parent had this id.
            && created(child.as_raw_handle()) >= shell_started
        {
            // SAFETY: both handles are open.
            unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) };
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &raw mut entry) } != 0;
    }
}

/// Waits up to `grace` for the process `pid` (which `process` is a handle
/// to), a closed terminal's shell, to exit; ends it if it does not, and
/// returns whether it had to. Either way, what the shell's `job` (see
/// [`own_job`]) still runs of the terminal's goes by then (see [`end_left`]).
#[cfg(windows)]
pub(crate) fn end_unless_exited(
    pid: u32,
    process: &std::os::windows::io::OwnedHandle,
    job: Option<&std::os::windows::io::OwnedHandle>,
    grace: Duration,
) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
    use windows_sys::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};

    let deadline = std::time::Instant::now() + grace;
    let handle = process.as_raw_handle();
    let millis = u32::try_from(grace.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: `process` is an open process handle.
    let outlived = unsafe { WaitForSingleObject(handle, millis) } == WAIT_TIMEOUT;
    if outlived {
        // SAFETY: as above.
        unsafe { TerminateProcess(handle, 1) };
    }
    if let Some(job) = job {
        let ended = end_left(job, deadline);
        if !ended.is_empty() {
            tracing::info!(shell = pid, programs = %counted(&ended), "ended what a closed terminal left running");
        }
    } else if outlived && let Ok(mut sys) = System::new() {
        // While the handle is open, `pid` is still this process.
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
        let below = tree(&children_of(&sys), pid);
        for p in below.iter().skip(1).filter_map(|p| sys.process(*p)) {
            p.kill();
        }
    }
    outlived
}

/// `names` as a short list, each once with how many there were of it
/// (`node.exe ×3, cargo.exe`), in the order they first came.
fn counted(names: &[String]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for name in names {
        match counts.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    let one =
        |(name, count): &(&str, usize)| if *count == 1 { (*name).to_owned() } else { format!("{name} ×{count}") };
    counts.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// How long what a closed terminal left running in the background gets to end
/// by itself once nothing is on the terminal's console any more: a program
/// that read from one that is gone by then (a language server, from the agent
/// that started it) sees that, and exits as it would have it.
#[cfg(windows)]
const LEFT_SETTLE: Duration = Duration::from_millis(500);

/// Ends what `job` (a closed terminal's shell's, see [`own_job`]) still runs
/// of the terminal's, and returns the names of the programs ended.
///
/// Programs on the terminal's console are told to end by its closing, and
/// get until `deadline`: one being started as the terminal closed misses
/// that and waits on the console for good. Programs on a console nobody sees
/// are told nothing: coding agents run their commands, language servers and
/// builds on such, and those ran on once the agent was gone, with the memory
/// they hold and the folder they work in. They go once the ones on the
/// terminal's console are gone (see [`LEFT_SETTLE`]).
///
/// What left the terminal on purpose stays, as it does where a closed
/// terminal hangs up on its programs: a program with a window, one with no
/// console at all (a build tool's daemon, which detached itself to serve
/// other terminals too), and everything those started.
#[cfg(windows)]
fn end_left(job: &std::os::windows::io::OwnedHandle, deadline: std::time::Instant) -> Vec<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};

    let mut ended = Vec::new();
    let mut quiet: Option<std::time::Instant> = None;
    // One that is ended may have been starting another just then.
    for _ in 0..5 {
        let left = loop {
            let left = left_running(job);
            if left.is_empty() {
                return ended;
            }
            let now = std::time::Instant::now();
            if left.iter().any(|l| l.closing) {
                quiet = None;
            }
            let settled =
                !left.iter().any(|l| l.closing) && now.duration_since(*quiet.get_or_insert(now)) >= LEFT_SETTLE;
            if settled || now >= deadline {
                break left;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        for l in &left {
            // SAFETY: an open process handle.
            if unsafe { TerminateProcess(l.process.as_raw_handle(), 1) } != 0 {
                tracing::debug!(pid = l.pid, program = %l.name, "ended a program a closed terminal left running");
                ended.push(l.name.clone());
            }
        }
        for l in &left {
            // Gone from the job before it is looked at again.
            // SAFETY: as above.
            unsafe { WaitForSingleObject(l.process.as_raw_handle(), 1000) };
        }
    }
    ended
}

/// A program a closed terminal left running, see [`left_running`].
#[cfg(windows)]
struct Left {
    pid: u32,
    process: std::os::windows::io::OwnedHandle,
    /// Its program's file name (`node.exe`).
    name: String,
    /// On the terminal's console, or getting one: closing the terminal tells it to end.
    closing: bool,
}

/// The processes of `job` (a closed terminal's shell's) that are the
/// terminal's to end: all but the ones that left it on purpose (see
/// [`end_left`]).
#[cfg(windows)]
fn left_running(job: &std::os::windows::io::OwnedHandle) -> Vec<Left> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::IsProcessInJob;
    use windows_sys::Win32::System::Threading::{
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };

    /// Where a process of the job is.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Place {
        /// On the terminal's console, or getting one.
        Terminal,
        /// On a console nobody sees.
        Hidden,
        /// Away from the terminal: in a window, or with no console.
        Away,
    }
    struct Member {
        pid: u32,
        parent: u32,
        created: u64,
        place: Place,
        process: std::os::windows::io::OwnedHandle,
    }

    let windows = windowed();
    // Whether a console's host is this process's (a terminal's), or else one nobody sees.
    let mut hosts: HashMap<u32, Place> = HashMap::new();
    let mut members = Vec::new();
    for pid in job_processes(job) {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
        let Some(process) = open_process(pid, access) else { continue };
        // The id may have gone to another process since it was listed.
        let mut within = 0;
        // SAFETY: both handles are open; one number to fill in.
        if unsafe { IsProcessInJob(process.as_raw_handle(), job.as_raw_handle(), &raw mut within) } == 0 || within == 0
        {
            continue;
        }
        let place = if windows.contains(&pid) {
            Place::Away
        } else {
            match console_of(&process) {
                Console::Starting => Place::Terminal,
                Console::None => Place::Away,
                Console::On(host) => *hosts.entry(host).or_insert_with(|| {
                    if started_here(host) {
                        Place::Terminal
                    } else if !windows.contains(&host)
                        && program_of(host).is_some_and(|n| n.eq_ignore_ascii_case("conhost.exe"))
                    {
                        Place::Hidden
                    } else {
                        // A console window, or another terminal's.
                        Place::Away
                    }
                }),
            }
        };
        let parent =
            basic_information(&process).map_or(0, |i| u32::try_from(i.InheritedFromUniqueProcessId).unwrap_or(0));
        members.push(Member { pid, parent, created: created(process.as_raw_handle()), place, process });
    }
    // What a program away from the terminal started is its own, wherever it is.
    let mut away: HashSet<u32> = members.iter().filter(|m| m.place == Place::Away).map(|m| m.pid).collect();
    loop {
        let started_away = |m: &&Member| {
            // A parent that is gone keeps its id: one that started later is not it.
            !away.contains(&m.pid)
                && members.iter().any(|p| p.pid == m.parent && p.created <= m.created && away.contains(&p.pid))
        };
        let more: Vec<u32> = members.iter().filter(started_away).map(|m| m.pid).collect();
        if more.is_empty() {
            break;
        }
        away.extend(more);
    }
    members
        .into_iter()
        .filter(|m| !away.contains(&m.pid))
        .map(|m| Left {
            pid: m.pid,
            name: program_of_process(&m.process).unwrap_or_else(|| format!("process {}", m.pid)),
            closing: m.place == Place::Terminal,
            process: m.process,
        })
        .collect()
}

/// The processes that show a window.
#[cfg(windows)]
fn windowed() -> HashSet<u32> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};
    use windows_sys::core::BOOL;

    unsafe extern "system" fn each(window: HWND, pids: LPARAM) -> BOOL {
        // SAFETY: `pids` is the set `windowed` passed, which outlives the call.
        let pids = unsafe { &mut *(pids as *mut HashSet<u32>) };
        let mut pid = 0;
        // SAFETY: a window handle the system passed; one number to fill in.
        if unsafe { IsWindowVisible(window) } != 0 && unsafe { GetWindowThreadProcessId(window, &raw mut pid) } != 0 {
            pids.insert(pid);
        }
        1
    }
    let mut pids: HashSet<u32> = HashSet::new();
    // SAFETY: `each` gets `pids` back, during this call only.
    unsafe { EnumWindows(Some(each), (&raw mut pids) as LPARAM) };
    pids
}

/// The file name of the program the process `pid` runs (`conhost.exe`).
#[cfg(windows)]
fn program_of(pid: u32) -> Option<String> {
    use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
    program_of_process(&open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?)
}

#[cfg(windows)]
fn program_of_process(process: &std::os::windows::io::OwnedHandle) -> Option<String> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;

    let mut path = [0u16; 1024];
    let mut len = u32::try_from(path.len()).ok()?;
    // SAFETY: `path` has the room `len` says, which comes back as the length written.
    if unsafe { QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &raw mut len) } == 0 {
        return None;
    }
    let path = PathBuf::from(std::ffi::OsString::from_wide(path.get(..len as usize)?));
    Some(path.file_name()?.to_string_lossy().into_owned())
}

/// The processes in `job`.
#[cfg(windows)]
fn job_processes(job: &std::os::windows::io::OwnedHandle) -> Vec<u32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_BASIC_PROCESS_ID_LIST, JobObjectBasicProcessIdList, QueryInformationJobObject,
    };

    let first = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / std::mem::size_of::<usize>();
    // A build runs hundreds; more may have started by the time there is room for them.
    let mut room = 256;
    loop {
        // The list's header, then room for `room` ids: all pointer-sized, as the list is aligned.
        let mut list = vec![0usize; first + room];
        let Ok(size) = u32::try_from(std::mem::size_of_val(&list[..])) else { return Vec::new() };
        // SAFETY: `list` has the room `size` says. With more processes than fit
        // it fails, having filled in what fits, and how many there are.
        unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicProcessIdList,
                list.as_mut_ptr().cast(),
                size,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: the header lies at the start of `list`, which is aligned for it.
        let head = unsafe { &*list.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        let (assigned, listed) = (head.NumberOfAssignedProcesses as usize, head.NumberOfProcessIdsInList as usize);
        if assigned > room && room < 1 << 16 {
            room = (assigned * 2).min(1 << 16);
            continue;
        }
        let ids = list.get(first..first + listed.min(room)).unwrap_or_default();
        return ids.iter().filter_map(|id| u32::try_from(*id).ok()).collect();
    }
}

#[cfg(windows)]
fn open_process(pid: u32, access: u32) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::Threading::OpenProcess;
    // SAFETY: plain call; a null handle is checked for.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    // SAFETY: a new handle, owned from here on.
    (!handle.is_null()).then(|| unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle) })
}

/// Which console a process is on.
#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
enum Console {
    /// The one the process with this id hosts.
    On(u32),
    /// The one it is being given, not yet set up.
    Starting,
    /// None: a window, say.
    None,
}

#[cfg(windows)]
fn console_of(process: &std::os::windows::io::OwnedHandle) -> Console {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
    /// `ProcessConsoleHostProcess`, which the SDK leaves unnamed.
    const CONSOLE_HOST: i32 = 49;
    let mut value: usize = 0;
    let size = u32::try_from(std::mem::size_of::<usize>()).unwrap_or(u32::MAX);
    // SAFETY: this class returns one pointer-sized number, into `value`.
    let status = unsafe {
        NtQueryInformationProcess(
            process.as_raw_handle(),
            CONSOLE_HOST,
            (&raw mut value).cast(),
            size,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Console::None;
    }
    // Its low bits say what the rest is: 1, the console's host; 0, the
    // process it is getting its console from, while that is under way; 2,
    // the one it would have, having none.
    match (value & 3, u32::try_from(value & !3)) {
        (1, Ok(host)) => Console::On(host),
        (0, _) => Console::Starting,
        _ => Console::None,
    }
}

/// Whether `pid` is a process this one started, as the hosts of its
/// terminals' consoles are, and still runs.
#[cfg(windows)]
fn started_here(pid: u32) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return false };
    let Some(info) = basic_information(&process) else { return false };
    // SAFETY: plain call.
    let me = unsafe { GetCurrentProcessId() };
    // A parent that is gone keeps its id: one older than this process is
    // not this process.
    // SAFETY: the current process's pseudo handle needs no closing.
    let since_me = created(process.as_raw_handle()) >= created(unsafe { GetCurrentProcess() });
    info.InheritedFromUniqueProcessId == me as usize && since_me
}

/// What Windows keeps about `process`, the id of the process that started it
/// among it (which may be gone, its id another's by now).
#[cfg(windows)]
fn basic_information(
    process: &std::os::windows::io::OwnedHandle,
) -> Option<windows_sys::Win32::System::Threading::PROCESS_BASIC_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
    use windows_sys::Win32::System::Threading::PROCESS_BASIC_INFORMATION;

    // SAFETY: all zeros is a valid value of this plain C struct.
    let mut info: PROCESS_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = u32::try_from(std::mem::size_of_val(&info)).unwrap_or(u32::MAX);
    // SAFETY: `info` is the struct this class returns.
    let status = unsafe {
        NtQueryInformationProcess(
            process.as_raw_handle(),
            ProcessBasicInformation,
            (&raw mut info).cast(),
            size,
            std::ptr::null_mut(),
        )
    };
    (status == 0).then_some(info)
}

/// When `process` started, in Windows' 100 ns ticks.
#[cfg(windows)]
fn created(process: windows_sys::Win32::Foundation::HANDLE) -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;
    let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: four FILETIMEs to fill in.
    if unsafe { GetProcessTimes(process, created, exited, kernel, user) } == 0 {
        return 0;
    }
    (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)
}

/// Lowercased file stem of a program path (`/usr/bin/Codex.exe` -> `codex`).
fn stem(s: &std::ffi::OsStr) -> String {
    Path::new(s).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Whether the process runs `program`, directly or through a script runtime.
fn runs(p: &Process, program: &str) -> bool {
    runs_as(p.name(), p.cmd(), program)
}

/// [`runs`] for a process of this name and command line.
fn runs_as(name: &std::ffi::OsStr, cmd: &[std::ffi::OsString], program: &str) -> bool {
    let name = stem(name);
    let first = cmd.first().map(|a| stem(a)).unwrap_or_default();
    if name == program || first == program {
        return true;
    }
    let script = cmd.get(1);
    // A script started by its `#!` line: Linux names the process after the
    // script, macOS after its shell (`bash` for `/bin/sh`), which has the
    // script as its first argument.
    let shell = [&name, &first].into_iter().any(|n| ["sh", "bash", "zsh", "dash", "ksh"].contains(&n.as_str()));
    if shell && script.is_some_and(|a| stem(a) == program) {
        return true;
    }
    let runtime = ["node", "bun", "deno"].contains(&name.as_str());
    if runtime && script.is_some_and(|a| stem(a) == program || a.to_string_lossy().to_lowercase().contains(program)) {
        return true;
    }
    // A Python-wrapped launcher: Vibe is a Python script on Linux and macOS,
    // and its Windows workers run `python …/vibe.exe`. Only a script named
    // exactly the program counts, without an extension or with `.exe`:
    // `python codex.py` or a path through a folder called `vibe` is not the
    // agent, and `python -m vibe` is found by its session lock instead.
    // Versioned names reduce to their base before the first dot: `python3.14`
    // (macOS) and the `python3.14` that `python3.14.exe` stems to (Windows).
    let base = name.split('.').next().unwrap_or(name.as_str());
    let python = ["python", "python3", "pythonw"].contains(&base);
    python
        && script.is_some_and(|a| {
            stem(a) == program
                && Path::new(a).extension().is_none_or(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
        })
}

/// A Codex terminal whose thread is resolved after all panes are scanned.
struct CodexProcess {
    pid: u32,
    /// Seconds since the epoch.
    started: u64,
    cwd: Option<PathBuf>,
    cmd: Vec<String>,
}

/// An Antigravity (`agy`) terminal whose conversation is resolved after all panes are scanned.
struct AntigravityProcess {
    pid: u32,
    /// Seconds since the epoch.
    started: u64,
    cwd: Option<PathBuf>,
    cmd: Vec<String>,
}

/// A Vibe (`vibe`) launcher whose session is resolved after all panes are
/// scanned: the lock of its session is held by one of the processes below it.
struct VibeProcess {
    pid: u32,
    cmd: Vec<String>,
}

enum Hit {
    Agent(ObservedAgent),
    Codex(CodexProcess),
    Antigravity(AntigravityProcess),
    Vibe(VibeProcess),
}

fn identify(
    homes: &AgentHomes,
    pid: Pid,
    p: &Process,
    grok: &HashMap<u32, (String, Option<u64>)>,
    vibe: &HashMap<u32, (String, SystemTime)>,
) -> Option<Hit> {
    let raw = pid.as_u32();
    if let Some((id, start)) = grok.get(&raw)
        && start_matches(raw, *start)
    {
        return Some(Hit::Agent(ObservedAgent { kind: AgentKind::Grok, session_id: Some(id.clone()), pid: raw }));
    }
    // Vibe's lock names the process holding the session, which the walk
    // reaches on its own where the launcher isn't matched by name (started
    // as `python -m vibe`, say, or before its lock is written the launcher
    // falls back to the id on its command line, below).
    if let Some((id, acquired)) = vibe.get(&raw)
        && vibe_lock_matches(p.start_time(), *acquired)
    {
        return Some(Hit::Agent(ObservedAgent { kind: AgentKind::Vibe, session_id: Some(id.clone()), pid: raw }));
    }
    if runs(p, "claude")
        && let Some((id, start)) = read_claude_registry(&homes.claude, raw)
        && start_matches(raw, start)
    {
        return Some(Hit::Agent(ObservedAgent { kind: AgentKind::Claude, session_id: Some(id), pid: raw }));
    }
    if runs(p, "codex") {
        return Some(Hit::Codex(CodexProcess {
            pid: raw,
            started: p.start_time(),
            cwd: None,
            cmd: p.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect(),
        }));
    }
    if runs(p, "agy") {
        return Some(Hit::Antigravity(AntigravityProcess {
            pid: raw,
            started: p.start_time(),
            cwd: None,
            cmd: p.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect(),
        }));
    }
    if runs(p, "vibe") {
        return Some(Hit::Vibe(VibeProcess {
            pid: raw,
            cmd: p.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect(),
        }));
    }
    None
}

#[derive(Deserialize)]
struct ClaudeRegistry {
    #[serde(rename = "sessionId")]
    session_id: String,
    #[serde(rename = "procStart", default)]
    proc_start: Option<serde_json::Value>,
}

/// `(session id, process start)` from `~/.claude/sessions/<pid>.json`.
fn read_claude_registry(claude_home: &Path, pid: u32) -> Option<(String, Option<u64>)> {
    let text = std::fs::read_to_string(claude_home.join("sessions").join(format!("{pid}.json"))).ok()?;
    let reg: ClaudeRegistry = serde_json::from_str(&text).ok()?;
    let start = reg.proc_start.and_then(|v| match v {
        serde_json::Value::String(s) => s.parse().ok(),
        serde_json::Value::Number(n) => n.as_u64(),
        _ => None,
    });
    Some((reg.session_id, start))
}

/// When the Claude Code that has the session `id` now started, in
/// milliseconds since the epoch; `None` if none does.
pub(crate) fn claude_session_started(claude_home: &Path, id: &str) -> Option<i64> {
    let entries = std::fs::read_dir(claude_home.join("sessions")).ok()?;
    entries.flatten().find_map(|e| {
        let pid = e.file_name().to_str()?.strip_suffix(".json")?.parse().ok()?;
        let (session, start) = read_claude_registry(claude_home, pid)?;
        // One left by a crash names a process that is gone.
        (session == id && start_matches(pid, start)).then(|| crate::subagents::process_started_ms(pid)).flatten()
    })
}

#[derive(Deserialize)]
struct GrokEntry {
    session_id: String,
    pid: u32,
    #[serde(default)]
    pid_start: Option<u64>,
}

/// `pid -> (session id, process start)` from `~/.grok/active_sessions.json`.
fn read_grok_registry(grok_home: &Path) -> HashMap<u32, (String, Option<u64>)> {
    let Ok(text) = std::fs::read_to_string(grok_home.join("active_sessions.json")) else { return HashMap::new() };
    let entries: Vec<GrokEntry> = serde_json::from_str(&text).unwrap_or_default();
    entries.into_iter().map(|e| (e.pid, (e.session_id, e.pid_start))).collect()
}

#[derive(Deserialize)]
struct VibeLock {
    process_id: u32,
    session_id: String,
    acquired_at: String,
}

/// `pid -> (session id, when the lock was acquired)` from the diagnostics
/// `~/.vibe/logs/session/active/<id>.lock.json` writes beside each session
/// lease a live process holds. Only main sessions count: a sub-agent's id
/// (`child-…`) and the store's maintenance lease (`process-output-cleanup`)
/// are not UUIDs. A read during an acquire can be torn, and a lock file is
/// gone once its session is released.
fn read_vibe_registry(vibe_home: &Path) -> HashMap<u32, (String, SystemTime)> {
    let mut out: HashMap<u32, (String, SystemTime)> = HashMap::new();
    let dir = vibe_home.join("logs").join("session").join("active");
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(lock) = serde_json::from_str::<VibeLock>(&text) else { continue };
        if !looks_like_uuid(&lock.session_id) {
            continue;
        }
        let Ok(acquired) = chrono::DateTime::parse_from_rfc3339(&lock.acquired_at) else { continue };
        let secs = u64::try_from(acquired.timestamp()).unwrap_or(0);
        let at = UNIX_EPOCH + Duration::new(secs, acquired.timestamp_subsec_nanos());
        // One process can hold several leases; its newest main session is its own.
        if out.get(&lock.process_id).is_none_or(|(_, old)| at > *old) {
            out.insert(lock.process_id, (lock.session_id, at));
        }
    }
    out
}

/// Whether a Vibe lock can belong to a process that started at `started`
/// (seconds since the epoch): a holder starts before it takes the lock. One
/// second of slack covers whole-second process timestamps; two seconds or more
/// after `acquired` is a reused pid, not the holder that took the lock.
fn vibe_lock_matches(started: u64, acquired: SystemTime) -> bool {
    let acquired = acquired.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(u64::MAX);
    started <= acquired.saturating_add(1)
}

/// The session a Vibe launcher runs: the newest main-session lock held by a
/// process below it (its own included), else the id on its command line.
fn vibe_session(
    registry: &HashMap<u32, (String, SystemTime)>,
    children: &HashMap<Pid, Vec<Pid>>,
    sys: &System,
    launcher: &VibeProcess,
) -> Option<String> {
    let mut seen = HashSet::from([launcher.pid]);
    let mut queue = VecDeque::from([launcher.pid]);
    let mut best: Option<(SystemTime, String)> = None;
    while let Some(pid) = queue.pop_front() {
        if let Some((id, acquired)) = registry.get(&pid)
            && sys.process(Pid::from_u32(pid)).is_some_and(|p| vibe_lock_matches(p.start_time(), *acquired))
            && best.as_ref().is_none_or(|(at, _)| *acquired > *at)
        {
            best = Some((*acquired, id.clone()));
        }
        for kid in children.get(&Pid::from_u32(pid)).into_iter().flatten() {
            if seen.insert(kid.as_u32()) {
                queue.push_back(kid.as_u32());
            }
        }
    }
    best.map(|(_, id)| id).or_else(|| resumed_vibe_session(&launcher.cmd))
}

/// The session id named on a `vibe --resume <id>` / `vibe --session-id <id>`
/// command line.
fn resumed_vibe_session(cmd: &[String]) -> Option<String> {
    for (i, arg) in cmd.iter().enumerate() {
        for flag in ["--resume", "--session-id"] {
            if let Some(val) = arg.strip_prefix(flag).and_then(|s| s.strip_prefix('='))
                && looks_like_uuid(val)
            {
                return Some(val.to_owned());
            }
            if arg == flag
                && let Some(val) = cmd.get(i + 1)
                && looks_like_uuid(val)
            {
                return Some(val.clone());
            }
        }
    }
    None
}

/// Guards against a reused pid: on Linux both registries record the process
/// start time in clock ticks since boot (`/proc/<pid>/stat` field 22).
fn start_matches(pid: u32, recorded: Option<u64>) -> bool {
    #[cfg(target_os = "linux")]
    if let (Some(recorded), Some(actual)) = (recorded, linux_start_ticks(pid)) {
        return recorded == actual;
    }
    let _ = (pid, recorded);
    true
}

#[cfg(target_os = "linux")]
fn linux_start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the parenthesised command name; starttime is field 22 overall.
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

/// The thread a Codex terminal is working on (see the module docs).
fn codex_thread(codex_home: &Path, c: &CodexProcess, claimed: &HashSet<String>) -> Option<String> {
    let resumed = resumed_thread(&c.cmd);
    #[cfg(target_os = "linux")]
    {
        let own: Vec<String> =
            linux_codex_threads(codex_home, c.pid).into_iter().filter(|id| !claimed.contains(id)).collect();
        if let Some(id) = pick_codex_thread(codex_home, own) {
            return Some(id);
        }
    }
    let cwd = c.cwd.as_deref()?;
    match codex_db_threads(codex_home, cwd, c.started, resumed.as_deref()) {
        Some(ids) => ids.into_iter().find(|id| !claimed.contains(id)).or(resumed),
        None => {
            // No readable thread table: use the rollout files.
            let since = UNIX_EPOCH + std::time::Duration::from_secs(c.started);
            agent::scan_codex_sessions_in(&codex_home.join("sessions"), since)
                .into_iter()
                .rev()
                .find(|r| !claimed.contains(&r.id) && agent::same_dir(&r.cwd, cwd))
                .map(|r| r.id)
                .or(resumed)
        }
    }
}

/// The thread named on a `codex resume [options] <id>` command line.
fn resumed_thread(cmd: &[String]) -> Option<String> {
    let at = cmd.iter().position(|a| a == "resume")?;
    cmd[at + 1..].iter().find(|a| looks_like_uuid(a)).cloned()
}

/// Candidate threads from Codex's state database, best first: user threads in
/// `cwd` created after `started` (or the resumed one), most recently updated
/// first. `None` when the database cannot be read.
fn codex_db_threads(codex_home: &Path, cwd: &Path, started: u64, resumed: Option<&str>) -> Option<Vec<String>> {
    let conn = open_codex_state(codex_home)?;
    let canonical = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let since_ms = started.saturating_sub(2) as i64 * 1000;
    let params = rusqlite::params![cwd.to_string_lossy(), canonical.to_string_lossy(), since_ms, resumed.unwrap_or("")];
    // Newer Codex marks terminal threads with an originator; older ones with source = 'cli'.
    const QUERIES: [&str; 2] = [
        "SELECT id FROM threads WHERE archived = 0 AND cwd IN (?1, ?2) \
           AND source NOT LIKE '{%' AND (originator = 'codex-tui' OR source = 'cli') \
           AND COALESCE(thread_source, 'user') = 'user' \
           AND (COALESCE(created_at_ms, created_at * 1000) >= ?3 OR id = ?4) \
         ORDER BY COALESCE(updated_at_ms, updated_at * 1000) DESC",
        "SELECT id FROM threads WHERE archived = 0 AND cwd IN (?1, ?2) AND source NOT LIKE '{%' \
           AND (created_at * 1000 >= ?3 OR id = ?4) ORDER BY updated_at DESC",
    ];
    for sql in QUERIES {
        let Ok(mut stmt) = conn.prepare(sql) else { continue };
        if let Ok(rows) = stmt.query_map(params, |r| r.get::<_, String>(0)) {
            return Some(rows.flatten().collect());
        }
    }
    None
}

fn open_codex_state(codex_home: &Path) -> Option<rusqlite::Connection> {
    // Newest `state_<n>.sqlite`.
    let db = std::fs::read_dir(codex_home)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("state_") && n.ends_with(".sqlite"))
        })
        .max()?;
    rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
}

/// Thread ids whose writer lock or rollout file the process holds open.
#[cfg(target_os = "linux")]
fn linux_codex_threads(codex_home: &Path, pid: u32) -> Vec<String> {
    let home = std::fs::canonicalize(codex_home).unwrap_or_else(|_| codex_home.to_path_buf());
    let locks = home.join("thread-writer-locks");
    let sessions = home.join("sessions");
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { return Vec::new() };
    let mut ids = Vec::new();
    for fd in fds.flatten() {
        let Ok(target) = std::fs::read_link(fd.path()) else { continue };
        if let Some(id) = codex_thread_of_path(&target, &locks, &sessions)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// The thread id named by a lock (`<id>.lock`) or rollout (`rollout-<time>-<id>.jsonl`) path.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn codex_thread_of_path(path: &Path, locks: &Path, sessions: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if path.starts_with(locks) {
        return name.strip_suffix(".lock").filter(|id| looks_like_uuid(id)).map(str::to_owned);
    }
    if path.starts_with(sessions) && name.starts_with("rollout-") {
        let stem = name.strip_suffix(".jsonl")?;
        let id = stem.get(stem.len().checked_sub(36)?..)?;
        return looks_like_uuid(id).then(|| id.to_owned());
    }
    None
}

fn looks_like_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars()
            .enumerate()
            .all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// Chooses the main thread when a process holds several (subagents, earlier
/// threads): Codex's state database knows which threads were spawned by
/// others and which was updated last.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn pick_codex_thread(codex_home: &Path, ids: Vec<String>) -> Option<String> {
    if ids.len() <= 1 {
        return ids.into_iter().next();
    }
    if let Some(id) = newest_main_thread(codex_home, &ids) {
        return Some(id);
    }
    // Fall back to the most recently touched lock file.
    let mtime = |id: &String| {
        std::fs::metadata(codex_home.join("thread-writer-locks").join(format!("{id}.lock")))
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH)
    };
    ids.into_iter().max_by_key(mtime)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn newest_main_thread(codex_home: &Path, ids: &[String]) -> Option<String> {
    let conn = open_codex_state(codex_home)?;
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT id FROM threads WHERE id IN ({placeholders}) \
         AND id NOT IN (SELECT child_thread_id FROM thread_spawn_edges) \
         ORDER BY updated_at DESC LIMIT 1"
    );
    conn.query_row(&sql, rusqlite::params_from_iter(ids.iter()), |r| r.get(0)).ok()
}

/// The conversation an Antigravity (`agy`) terminal is working on (see the module docs).
fn antigravity_conversation(agy_home: &Path, a: &AntigravityProcess, claimed: &HashSet<String>) -> Option<String> {
    let resumed = resumed_antigravity_conversation(&a.cmd);
    #[cfg(target_os = "linux")]
    {
        let own: Vec<String> =
            linux_antigravity_conversations(agy_home, a.pid).into_iter().filter(|id| !claimed.contains(id)).collect();
        if let Some(id) = pick_antigravity_conversation(agy_home, own) {
            return Some(id);
        }
    }
    let Some(cwd) = a.cwd.as_deref() else {
        return resumed;
    };
    match antigravity_db_conversations(agy_home, cwd, a.started, resumed.as_deref()) {
        Some(ids) => ids.into_iter().find(|id| !claimed.contains(id)).or(resumed),
        None => resumed,
    }
}

/// The conversation id named on an `agy --resume <id>` / `--conversation <id>` / `-r <id>` command line.
fn resumed_antigravity_conversation(cmd: &[String]) -> Option<String> {
    for (i, arg) in cmd.iter().enumerate() {
        for flag in ["--resume", "--conversation", "-r"] {
            if let Some(val) = arg.strip_prefix(flag).and_then(|s| s.strip_prefix('='))
                && looks_like_uuid(val)
            {
                return Some(val.to_owned());
            }
            if arg == flag
                && let Some(val) = cmd.get(i + 1)
                && looks_like_uuid(val)
            {
                return Some(val.clone());
            }
        }
    }
    None
}

/// Conversation ids whose presence lock or database file the process holds open.
#[cfg(target_os = "linux")]
fn linux_antigravity_conversations(agy_home: &Path, pid: u32) -> Vec<String> {
    let home = std::fs::canonicalize(agy_home).unwrap_or_else(|_| agy_home.to_path_buf());
    let presence = home.join("presence");
    let conversations = home.join("conversations");
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { return Vec::new() };
    let mut ids = Vec::new();
    for fd in fds.flatten() {
        let Ok(target) = std::fs::read_link(fd.path()) else { continue };
        if let Some(id) = antigravity_conversation_of_path(&target, &presence, &conversations)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// The conversation id named by a presence lock (`<id>.lock`) or conversation
/// file (`<id>.db`, `<id>.db-wal`, `<id>.db-shm`, `<id>.pb`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn antigravity_conversation_of_path(path: &Path, presence: &Path, conversations: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if path.starts_with(presence) {
        return name.strip_suffix(".lock").filter(|id| looks_like_uuid(id)).map(str::to_owned);
    }
    if path.starts_with(conversations) {
        for suffix in [".db", ".db-wal", ".db-shm", ".pb"] {
            if let Some(id) = name.strip_suffix(suffix) {
                return looks_like_uuid(id).then(|| id.to_owned());
            }
        }
    }
    None
}

/// Chooses the main conversation when a process holds several (e.g. subagents).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn pick_antigravity_conversation(agy_home: &Path, ids: Vec<String>) -> Option<String> {
    if ids.len() <= 1 {
        return ids.into_iter().next();
    }
    if let Some(id) = newest_main_antigravity_conversation(agy_home, &ids) {
        return Some(id);
    }
    ids.into_iter().max_by_key(|id| antigravity_file_time(agy_home, id).unwrap_or(UNIX_EPOCH))
}

pub(crate) fn open_antigravity_summaries(agy_home: &Path) -> Option<rusqlite::Connection> {
    let db = agy_home.join("conversation_summaries.db");
    if !db.is_file() {
        return None;
    }
    let conn = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(200));
    Some(conn)
}

/// When a running Antigravity (`agy`) process that could own conversation `id`
/// started, in milliseconds since the epoch; `None` if none runs.
pub(crate) fn antigravity_session_started(agy_home: &Path, id: &str) -> Option<i64> {
    let mut sys = System::new().ok()?;
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks().with_cmd(UpdateKind::Always),
    );
    let agy_pids: Vec<Pid> = sys.processes().iter().filter(|(_, p)| runs(p, "agy")).map(|(pid, _)| *pid).collect();
    if agy_pids.is_empty() {
        return None;
    }
    // Check explicit `--resume <id>` / `--conversation <id>` / Linux open fds first.
    let mut earliest: Option<i64> = None;
    let record = |earliest: &mut Option<i64>, secs: u64| {
        if secs > 0 {
            let ms = secs as i64 * 1000;
            *earliest = Some(earliest.map_or(ms, |old| old.min(ms)));
        }
    };
    for &pid in &agy_pids {
        let Some(p) = sys.process(pid) else { continue };
        let cmd: Vec<String> = p.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect();
        if resumed_antigravity_conversation(&cmd).as_deref() == Some(id) {
            record(&mut earliest, p.start_time());
            continue;
        }
        #[cfg(target_os = "linux")]
        if linux_antigravity_conversations(agy_home, pid.as_u32()).iter().any(|c| c == id) {
            record(&mut earliest, p.start_time());
        }
    }
    if earliest.is_some() {
        return earliest;
    }
    // Otherwise match by the conversation's workspace directory against running `agy` cwds.
    let workspaces = antigravity_workspaces(agy_home, id);
    if !workspaces.is_empty() {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&agy_pids),
            false,
            ProcessRefreshKind::nothing().without_tasks().with_cwd(UpdateKind::Always),
        );
        for &pid in &agy_pids {
            let Some(p) = sys.process(pid) else { continue };
            if p.cwd().is_some_and(|cwd| workspaces.iter().any(|w| agent::same_dir(cwd, w))) {
                record(&mut earliest, p.start_time());
            }
        }
    }
    earliest
}

fn antigravity_workspaces(agy_home: &Path, id: &str) -> Vec<PathBuf> {
    let Some(conn) = open_antigravity_summaries(agy_home) else { return Vec::new() };
    let Ok(uris_json) =
        conn.query_row("SELECT workspace_uris FROM conversation_summaries WHERE conversation_id = ?1", [id], |r| {
            r.get::<_, String>(0)
        })
    else {
        return Vec::new();
    };
    let uris: Vec<String> = serde_json::from_str(&uris_json).unwrap_or_default();
    uris.iter().filter_map(|u| crate::session::osc::file_url_to_path(u)).collect()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn newest_main_antigravity_conversation(agy_home: &Path, ids: &[String]) -> Option<String> {
    let conn = open_antigravity_summaries(agy_home)?;
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT conversation_id FROM conversation_summaries \
         WHERE conversation_id IN ({placeholders}) AND parent_conversation_id = '' AND killed = 0 \
         ORDER BY last_modified_time DESC LIMIT 1"
    );
    conn.query_row(&sql, rusqlite::params_from_iter(ids.iter()), |r| r.get(0)).ok()
}

/// Candidate conversations from Antigravity's `conversation_summaries.db`, best
/// first: non-subagent, non-killed conversations in `cwd` active since `started`
/// (or the resumed one). `None` when the database cannot be read.
fn antigravity_db_conversations(
    agy_home: &Path,
    cwd: &Path,
    started: u64,
    resumed: Option<&str>,
) -> Option<Vec<String>> {
    let conn = open_antigravity_summaries(agy_home)?;
    let mut stmt = conn
        .prepare(
            "SELECT conversation_id, workspace_uris, last_modified_time \
             FROM conversation_summaries \
             WHERE parent_conversation_id = '' AND killed = 0",
        )
        .ok()?;
    let since = UNIX_EPOCH + Duration::from_secs(started.saturating_sub(2));
    let mut matches: Vec<(SystemTime, String)> = Vec::new();
    let rows =
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).ok()?;
    for (id, uris_json, modified) in rows.flatten() {
        if !looks_like_uuid(&id) {
            continue;
        }
        let uris: Vec<String> = serde_json::from_str(&uris_json).unwrap_or_default();
        if !uris.iter().any(|u| crate::session::osc::file_url_to_path(u).is_some_and(|p| agent::same_dir(&p, cwd))) {
            continue;
        }
        let time = parse_antigravity_time(&modified).or_else(|| antigravity_file_time(agy_home, &id));
        let is_resumed = resumed == Some(id.as_str());
        if is_resumed || time.is_some_and(|t| t >= since) {
            matches.push((time.unwrap_or(UNIX_EPOCH), id));
        }
    }
    matches.sort_by_key(|a| std::cmp::Reverse(a.0));
    Some(matches.into_iter().map(|(_, id)| id).collect())
}

/// Parses Go's SQLite datetime string (e.g. `2026-11-27 13:55:40.773+00:00`).
/// Returns `None` for Go's zero time (`0001-01-01 ...`).
fn parse_antigravity_time(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    let normalized = if s.as_bytes().get(10) == Some(&b' ') { format!("{}T{}", &s[..10], &s[11..]) } else { s.into() };
    let dt = chrono::DateTime::parse_from_rfc3339(&normalized).ok()?;
    let secs = u64::try_from(dt.timestamp()).ok()?;
    if secs == 0 {
        return None;
    }
    Some(UNIX_EPOCH + Duration::new(secs, dt.timestamp_subsec_nanos()))
}

fn antigravity_file_time(agy_home: &Path, id: &str) -> Option<SystemTime> {
    [
        agy_home.join("presence").join(format!("{id}.lock")),
        agy_home.join("conversations").join(format!("{id}.db")),
        agy_home.join("conversations").join(format!("{id}.db-wal")),
        agy_home.join("conversations").join(format!("{id}.pb")),
        agy_home.join("brain").join(id).join(".system_generated").join("logs").join("transcript_full.jsonl"),
    ]
    .into_iter()
    .filter_map(|p| std::fs::metadata(p).ok().and_then(|m| m.modified().or_else(|_| m.created()).ok()))
    .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_finds_its_parents() {
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd").args(["/c", "pause"]).stdin(std::process::Stdio::piped()).spawn()
        } else {
            std::process::Command::new("cat").stdin(std::process::Stdio::piped()).spawn()
        }
        .unwrap();
        let found = ancestors(child.id());
        drop(child.stdin.take());
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(found[..2], [child.id(), std::process::id()], "{found:?}");
        assert!(found.len() > 2, "and on up: {found:?}");
    }

    /// The hosts of this process's consoles are told apart by having been
    /// started by it; a child on its console is on the same one.
    #[cfg(windows)]
    #[test]
    fn processes_started_here_and_their_console() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mine = started_here(child.id());
        let console = |pid: u32| {
            open_process(pid, windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION)
                .map(|p| console_of(&p))
        };
        // Set up a moment after it started.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut its = console(child.id());
        while its == Some(Console::Starting) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            its = console(child.id());
        }
        let ours = console(std::process::id());
        let parent = ancestors(std::process::id()).get(1).copied();
        drop(child.stdin.take());
        let _ = child.kill();
        let _ = child.wait();
        assert!(mine);
        assert!(!started_here(std::process::id()), "not itself");
        assert!(parent.is_none_or(|p| !started_here(p)), "nor its parent");
        assert_eq!(its, ours);
    }

    /// Ending a shell that outlived its terminal ends everything it started,
    /// even what it started through a program that is gone, which no walk
    /// down from the shell finds.
    #[cfg(windows)]
    #[test]
    fn ending_a_shell_ends_all_it_started() {
        use std::os::windows::io::{AsHandle, AsRawHandle};
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        // One `ping` left by a `cmd` that ends at once, one below the shell.
        let line = "cmd /c start /b ping -n 60 127.0.0.1 >nul & ping -n 60 127.0.0.1 >nul";
        let mut shell = Command::new("cmd")
            .args(["/c", line])
            // cmd finds nothing on cargo's PATH (see `terminal_path`).
            .env("PATH", crate::terminal_path())
            // On a console of its own that nobody sees, whatever console the
            // tests run on: what is in a window someone looks at stays.
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let process = shell.as_handle().try_clone_to_owned().unwrap();
        let job = own_job(&process).expect("a job of its own");
        // Nothing outlives the test, should it fail.
        struct EndAll<'a>(&'a std::os::windows::io::OwnedHandle);
        impl Drop for EndAll<'_> {
            fn drop(&mut self) {
                // SAFETY: an open job handle.
                unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
            }
        }
        let _end_all = EndAll(&job);

        let mut sys = System::new().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let (below, left) = loop {
            sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing().without_tasks(),
            );
            let walked = tree(&children_of(&sys), shell.id());
            let pings: Vec<Pid> = job_processes(&job)
                .into_iter()
                .map(Pid::from_u32)
                .filter(|pid| sys.process(*pid).is_some_and(|p| stem(p.name()) == "ping"))
                .collect();
            // Once the `cmd` that started the first is gone.
            let (below, left): (Vec<Pid>, Vec<Pid>) = pings.iter().partition(|pid| walked.contains(pid));
            if let ([below], [left]) = (&below[..], &left[..]) {
                break (*below, *left);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the pings didn't start: {pings:?}, below the shell: {walked:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        };

        assert!(end_unless_exited(shell.id(), &process, Some(&job), Duration::ZERO));
        assert!(
            wait_for_exit(&[left.as_u32(), below.as_u32()], Duration::from_secs(10)),
            "both pings end with the shell"
        );
        let _ = shell.wait();
    }

    #[test]
    fn nested_shells_with_a_command_are_busy() {
        let idle = |name: &str, args: &[&str]| {
            let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
            interactive_shell(name, &args)
        };
        assert!(idle("bash", &[]));
        assert!(idle("bash", &["-i", "-l"]));
        assert!(idle("bash", &["--login"]));
        assert!(!idle("bash", &["build.sh"]));
        assert!(!idle("bash", &["-lc", "make"]));
        assert!(!idle("sh", &["-"]));
        assert!(idle("pwsh", &["-NoLogo", "-NoProfile"]));
        assert!(!idle("pwsh", &["-Comm", "Get-Date"]));
        assert!(!idle("pwsh", &["-f", "x.ps1"]));
        assert!(!idle("powershell", &["-EC", "AAAA"]));
        assert!(!idle("powershell", &["Get-Date"]));
        assert!(idle("cmd", &["/d", "/q"]));
        assert!(!idle("cmd", &["/C", "dir"]));
        assert!(!idle("cmd", &["/k", "vcvars.bat"]));
    }

    /// A process table from `(pid, parent, command line, agent)`.
    fn procs(entries: &[(u32, u32, &str, Option<AgentKind>)]) -> Procs {
        let mut t = Procs::default();
        for (pid, parent, line, agent) in entries {
            let mut words = line.split_whitespace();
            let program = words.next().unwrap();
            let proc = Proc {
                stem: stem(program.as_ref()),
                shown: without_exe(program).to_owned(),
                args: words.map(Into::into).collect(),
                agent: *agent,
            };
            t.procs.insert(*pid, proc);
            t.children.entry(*parent).or_default().push(*pid);
        }
        t
    }

    /// Laid out as seen on Windows 11 with Git Bash and Claude Code (2026-11-16).
    #[test]
    fn programs_below_a_shell() {
        use AgentKind::Claude;
        let t = procs(&[
            // The terminal's Git Bash, and the copy of itself it starts programs from.
            (10, 1, "bash.exe -i -l", None),
            (11, 10, "bash.exe -i -l", None),
            (12, 11, "conhost.exe 0x4", None),
            (13, 11, "node.exe vite", None),
            (14, 13, "node.exe esbuild", None),
            (20, 11, "claude.exe", Some(Claude)),
            // Claude's own machinery, which it starts directly.
            (21, 20, "rustup.exe", None),
            (22, 21, "rust-analyzer.exe", None),
            (23, 20, "node.exe mcp-server.js", None),
            (24, 20, "bash.exe -i", None),
            // Its commands: a dev server left running, a PowerShell command,
            // and an MSYS tool whose process has left the tree.
            (30, 20, "bash.exe -c npm run dev", None),
            (31, 30, "bash.exe -c npm run dev", None),
            (32, 31, "node.exe vite", None),
            (40, 20, "cmd.exe /d /s /c powershell", None),
            (41, 40, "conhost.exe 0x4", None),
            (42, 40, "powershell.exe -NoProfile -Command Start-Sleep 9", None),
            (50, 20, "bash.exe -c sleep 90", None),
            (51, 50, "bash.exe -c sleep 90", None),
        ]);
        let p = |name: &str, agent, started_by| Program { name: name.into(), agent, started_by };
        assert_eq!(
            t.programs_below(10),
            [
                p("node", None, None),
                p("Claude Code", Some(Claude), None),
                p("node", None, Some(Claude)),
                p("powershell", None, Some(Claude)),
                p("bash", None, Some(Claude)),
            ]
        );
        let idle = procs(&[(10, 1, "bash.exe -i", None), (11, 10, "bash.exe -i", None), (12, 11, "conhost.exe", None)]);
        assert_eq!(idle.programs_below(10), []);
        assert_eq!(t.programs_below(99), [], "a shell that is gone");
        // Process ids reused into a loop.
        let looped = procs(&[(10, 11, "bash.exe -i", None), (11, 10, "bash.exe -i", None)]);
        assert_eq!(looped.programs_below(10), []);
    }

    fn homes(dir: &Path) -> AgentHomes {
        AgentHomes {
            claude: dir.join("claude"),
            codex: dir.join("codex"),
            grok: dir.join("grok"),
            antigravity: dir.join("antigravity"),
            vibe: dir.join("vibe"),
        }
    }

    #[test]
    fn reads_registries() {
        let tmp = tempfile::tempdir().unwrap();
        let h = homes(tmp.path());
        std::fs::create_dir_all(h.claude.join("sessions")).unwrap();
        std::fs::write(
            h.claude.join("sessions/4242.json"),
            r#"{"pid":4242,"sessionId":"e60a95a6-bfb3-4082-aa6e-20bebb3377ff","procStart":"1830166","kind":"interactive"}"#,
        )
        .unwrap();
        assert_eq!(
            read_claude_registry(&h.claude, 4242),
            Some(("e60a95a6-bfb3-4082-aa6e-20bebb3377ff".into(), Some(1830166)))
        );
        assert_eq!(read_claude_registry(&h.claude, 1), None);

        std::fs::create_dir_all(&h.grok).unwrap();
        std::fs::write(
            h.grok.join("active_sessions.json"),
            r#"[{"session_id":"01a1e22a-903b-72b0-96f5-568fd03ad5a4","pid":77,"pid_start":1832929,"cwd":"/x","opened_at":"t"}]"#,
        )
        .unwrap();
        let grok = read_grok_registry(&h.grok);
        assert_eq!(grok.get(&77), Some(&("01a1e22a-903b-72b0-96f5-568fd03ad5a4".to_owned(), Some(1832929))));
        std::fs::write(h.grok.join("active_sessions.json"), "not json").unwrap();
        assert!(read_grok_registry(&h.grok).is_empty());

        // Vibe: one diagnostic per lease; sub-agent and maintenance leases
        // are not main sessions, and a torn read is skipped.
        let active = h.vibe.join("logs/session/active");
        std::fs::create_dir_all(&active).unwrap();
        let id = "01a2cd7f-ad59-7220-b78d-dd974d26e71a";
        std::fs::write(
            active.join(format!("{id}.lock.json")),
            r#"{"acquired_at":"2026-12-31T19:08:42.899Z","lease_version":1,"process_id":77,"session_id":"01a2cd7f-ad59-7220-b78d-dd974d26e71a"}"#,
        )
        .unwrap();
        std::fs::write(active.join(format!("{id}.lock")), "").unwrap();
        std::fs::write(
            active.join("child-820fb4871f44888244240aa6.lock.json"),
            r#"{"acquired_at":"2026-12-31T19:13:11.999Z","lease_version":1,"process_id":77,"session_id":"child-820fb4871f44888244240aa6"}"#,
        )
        .unwrap();
        std::fs::write(
            active.join("process-output-cleanup.lock.json"),
            r#"{"acquired_at":"2026-12-31T19:14:00.000Z","lease_version":1,"process_id":78,"session_id":"process-output-cleanup"}"#,
        )
        .unwrap();
        std::fs::write(active.join("torn.lock.json"), "{").unwrap();
        let vibe = read_vibe_registry(&h.vibe);
        assert_eq!(vibe.len(), 1, "only the main session's lock counts: {vibe:?}");
        let (sid, acquired) = &vibe[&77];
        assert_eq!(sid, id);
        assert!(vibe_lock_matches(1_798_744_000, *acquired), "a holder starts before its lock");
        assert!(!vibe_lock_matches(u64::MAX, *acquired), "a reused id is not the holder");
    }

    #[test]
    fn a_vibe_lock_rejects_a_holder_from_two_seconds_after_its_acquisition() {
        let acquired = UNIX_EPOCH + Duration::new(100, 900_000_000);
        assert!(vibe_lock_matches(100, acquired), "the same whole second can hold the lock");
        assert!(vibe_lock_matches(101, acquired), "whole-second process times need one second of slack");
        assert!(!vibe_lock_matches(102, acquired), "a later process has a reused pid");
    }

    #[test]
    fn session_existence() {
        let tmp = tempfile::tempdir().unwrap();
        let h = homes(tmp.path());
        // Unknown layout: assume it exists and let the agent report errors.
        assert!(h.session_exists(AgentKind::Claude, "abc"));
        std::fs::create_dir_all(h.claude.join("projects/-home-me-proj")).unwrap();
        assert!(!h.session_exists(AgentKind::Claude, "abc"));
        std::fs::write(h.claude.join("projects/-home-me-proj/abc.jsonl"), "{}").unwrap();
        assert!(h.session_exists(AgentKind::Claude, "abc"));

        std::fs::create_dir_all(h.grok.join("sessions/%2Fhome%2Fme/s1")).unwrap();
        assert!(h.session_exists(AgentKind::Grok, "s1"));
        assert!(!h.session_exists(AgentKind::Grok, "s2"));

        let id = "01a1e121-e618-7503-83d2-6767497fb5d7";
        std::fs::create_dir_all(h.codex.join("sessions/2026/11/15")).unwrap();
        assert!(!h.session_exists(AgentKind::Codex, id));
        std::fs::write(h.codex.join(format!("sessions/2026/11/15/rollout-2026-11-15T16-34-17-{id}.jsonl")), "")
            .unwrap();
        assert!(h.session_exists(AgentKind::Codex, id));

        assert!(h.session_exists(AgentKind::Antigravity, id), "unknown layout");
        std::fs::create_dir_all(h.antigravity.join("conversations")).unwrap();
        assert!(!h.session_exists(AgentKind::Antigravity, id));
        std::fs::write(h.antigravity.join(format!("conversations/{id}.db")), "").unwrap();
        assert!(h.session_exists(AgentKind::Antigravity, id));
        let pb_id = "01a1e121-e618-7503-83d2-6767497fb5d8";
        std::fs::write(h.antigravity.join(format!("conversations/{pb_id}.pb")), "").unwrap();
        assert!(h.session_exists(AgentKind::Antigravity, pb_id));

        assert!(h.session_exists(AgentKind::Vibe, id), "unknown layout");
        std::fs::create_dir_all(h.vibe.join("logs/session/unified")).unwrap();
        assert!(!h.session_exists(AgentKind::Vibe, id), "nothing saved before the first message");
        std::fs::create_dir_all(h.vibe.join(format!("logs/session/unified/{id}"))).unwrap();
        assert!(h.session_exists(AgentKind::Vibe, id));
    }

    #[test]
    fn antigravity_paths_and_resume_argument() {
        let presence = Path::new("/h/.gemini/antigravity-cli/presence");
        let convs = Path::new("/h/.gemini/antigravity-cli/conversations");
        let id = "5b161d7d-f369-4bf2-a5f5-37aced5dee37";
        assert_eq!(
            antigravity_conversation_of_path(&presence.join(format!("{id}.lock")), presence, convs),
            Some(id.into())
        );
        assert_eq!(antigravity_conversation_of_path(&convs.join(format!("{id}.db")), presence, convs), Some(id.into()));
        assert_eq!(
            antigravity_conversation_of_path(&convs.join(format!("{id}.db-wal")), presence, convs),
            Some(id.into())
        );
        assert_eq!(antigravity_conversation_of_path(&convs.join(format!("{id}.pb")), presence, convs), Some(id.into()));
        assert_eq!(antigravity_conversation_of_path(&presence.join("junk.lock"), presence, convs), None);
        assert_eq!(
            antigravity_conversation_of_path(Path::new("/h/.gemini/antigravity-cli/cli.log"), presence, convs),
            None
        );

        let cmd = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(resumed_antigravity_conversation(&cmd(&["agy", "--resume", id])), Some(id.into()));
        assert_eq!(resumed_antigravity_conversation(&cmd(&["agy", "--conversation", id])), Some(id.into()));
        assert_eq!(resumed_antigravity_conversation(&cmd(&["agy", "-r", id])), Some(id.into()));
        assert_eq!(resumed_antigravity_conversation(&cmd(&["agy", &format!("--resume={id}")])), Some(id.into()));
        assert_eq!(resumed_antigravity_conversation(&cmd(&["agy", "--continue"])), None);
    }

    #[test]
    fn antigravity_conversations_from_summary_db() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("agy");
        let proj = tmp.path().join("proj");
        let other = tmp.path().join("other");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let uri = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            let s = if s.starts_with('/') { s } else { format!("/{s}") };
            serde_json::json!([format!("file://{s}")]).to_string()
        };
        let (p, o) = (uri(&proj), uri(&other));
        let id = |n: u8| format!("5b161d7d-f369-4bf2-a5f5-37aced5dee{n:02x}");
        let (old, new_a, new_b, sub, killed, elsewhere) = (id(1), id(2), id(3), id(4), id(5), id(6));
        let conn = rusqlite::Connection::open(home.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id text PRIMARY KEY,
                last_modified_time datetime NOT NULL,
                workspace_uris text NOT NULL,
                parent_conversation_id text NOT NULL DEFAULT '',
                killed numeric NOT NULL DEFAULT false
            );",
        )
        .unwrap();
        let rows = [
            (&old, "2026-11-27 10:00:00+00:00", &p, "", 0),
            (&new_a, "2026-11-27 12:01:00+00:00", &p, "", 0),
            (&new_b, "2026-11-27 12:05:00.500000+00:00", &p, "", 0),
            (&sub, "2026-11-27 12:06:00+00:00", &p, new_b.as_str(), 0),
            (&killed, "2026-11-27 12:07:00+00:00", &p, "", 1),
            (&elsewhere, "2026-11-27 12:08:00+00:00", &o, "", 0),
        ];
        for (cid, ts, uris, parent, k) in rows {
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![cid, ts, uris, parent, k],
            )
            .unwrap();
        }
        let started = chrono::DateTime::parse_from_rfc3339("2026-11-27T12:00:00Z").unwrap().timestamp() as u64;
        assert_eq!(antigravity_db_conversations(&home, &proj, started, None), Some(vec![new_b.clone(), new_a.clone()]));
        assert_eq!(
            antigravity_db_conversations(&home, &proj, started, Some(&old)),
            Some(vec![new_b.clone(), new_a.clone(), old.clone()])
        );
        let proc = AntigravityProcess { pid: 0, started, cwd: Some(proj.clone()), cmd: vec!["agy".into()] };
        let claimed: HashSet<String> = [new_b.clone()].into();
        assert_eq!(antigravity_conversation(&home, &proc, &claimed), Some(new_a.clone()));
        assert_eq!(newest_main_antigravity_conversation(&home, &[sub.clone(), new_a.clone()]), Some(new_a.clone()));
        // No `agy` runs in this temporary folder.
        assert_eq!(antigravity_session_started(&home, &new_a), None);
        assert_eq!(antigravity_session_started(&home, "00000000-0000-4000-8000-000000000000"), None);
    }

    #[test]
    fn codex_paths() {
        let locks = Path::new("/h/.codex/thread-writer-locks");
        let sessions = Path::new("/h/.codex/sessions");
        let id = "01a1e20f-eb7a-7971-a81c-602f1b0f42f0";
        assert_eq!(codex_thread_of_path(&locks.join(format!("{id}.lock")), locks, sessions), Some(id.into()));
        let rollout = sessions.join(format!("2026/11/15/rollout-2026-11-15T20-54-00-{id}.jsonl"));
        assert_eq!(codex_thread_of_path(&rollout, locks, sessions), Some(id.into()));
        assert_eq!(codex_thread_of_path(Path::new("/h/.codex/logs_2.sqlite"), locks, sessions), None);
        assert_eq!(codex_thread_of_path(&locks.join("junk.lock"), locks, sessions), None);
    }

    fn codex_state(home: &Path, rows: &[(&str, &str, i64, i64, &str, &str, i64)]) {
        std::fs::create_dir_all(home).unwrap();
        let conn = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, created_at INTEGER, created_at_ms INTEGER,
               updated_at INTEGER, updated_at_ms INTEGER, source TEXT, thread_source TEXT,
               originator TEXT, cwd TEXT, archived INTEGER);
             CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT, status TEXT);",
        )
        .unwrap();
        for (id, cwd, created, updated, source, thread_source, archived) in rows {
            conn.execute(
                "INSERT INTO threads VALUES (?1, ?2, ?2 * 1000, ?3, ?3 * 1000, ?4, ?5, 'codex-tui', ?6, ?7)",
                rusqlite::params![id, created, updated, source, thread_source, cwd, archived],
            )
            .unwrap();
        }
    }

    #[test]
    fn codex_threads_from_state_db() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("codex");
        let proj = tmp.path().join("proj");
        let other = tmp.path().join("other");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let (p, o) = (proj.to_str().unwrap(), other.to_str().unwrap());
        let id = |n: u8| format!("01a1e20f-eb7a-7971-a81c-602f1b0f42{n:02x}");
        let (old, new_a, new_b, sub, arch, elsewhere) = (id(1), id(2), id(3), id(4), id(5), id(6));
        codex_state(
            &home,
            &[
                (&old, p, 100, 500, "vscode", "user", 0),
                (&new_a, p, 1_000, 1_200, "vscode", "user", 0),
                (&new_b, p, 1_100, 1_300, "vscode", "user", 0),
                (&sub, p, 1_150, 1_400, r#"{"subagent":{"other":"guardian"}}"#, "guardian_review", 0),
                (&arch, p, 1_050, 1_500, "vscode", "user", 1),
                (&elsewhere, o, 1_050, 1_600, "vscode", "user", 0),
            ],
        );
        // Started at t=1000: only threads created since then, in its folder,
        // excluding subagents and archived ones, newest update first.
        assert_eq!(codex_db_threads(&home, &proj, 1_000, None), Some(vec![new_b.clone(), new_a.clone()]));
        // A resumed thread is a candidate even though it is older.
        assert_eq!(
            codex_db_threads(&home, &proj, 1_000, Some(&old)),
            Some(vec![new_b.clone(), new_a.clone(), old.clone()])
        );
        // Claimed threads go to the next candidate.
        let c = CodexProcess { pid: 0, started: 1_000, cwd: Some(proj.clone()), cmd: vec!["codex".into()] };
        let claimed: HashSet<String> = [new_b.clone()].into();
        assert_eq!(codex_thread(&home, &c, &claimed), Some(new_a.clone()));
        // No database at all: nothing found, but a resumed id still counts.
        let empty = tmp.path().join("no-codex");
        let r = CodexProcess { cmd: vec!["codex".into(), "resume".into(), "--yolo".into(), old.clone()], ..c };
        assert_eq!(codex_thread(&empty, &r, &HashSet::new()), Some(old.clone()));
    }

    #[test]
    fn agents_are_known_by_their_program_or_script() {
        let runs = |name: &str, cmd: &[&str], program| {
            let cmd: Vec<std::ffi::OsString> = cmd.iter().map(Into::into).collect();
            runs_as(name.as_ref(), &cmd, program)
        };
        // The native build, named after its version file (macOS).
        assert!(runs("2.1.322", &["claude", "--resume", "x"], "claude"));
        assert!(runs("codex.exe", &[r"C:\bin\codex.exe"], "codex"));
        assert!(runs("node", &["node", "/opt/homebrew/bin/claude"], "claude"));
        // A `#!/bin/sh` script, as Linux and macOS each show it.
        assert!(runs("claude", &["/bin/sh", "/home/me/bin/claude", "x"], "claude"));
        assert!(runs("bash", &["/bin/sh", "/Users/me/bin/claude", "x"], "claude"));
        assert!(runs("zsh", &["zsh", "/Users/me/bin/agy"], "agy"));
        // A shell running something else, or a command line naming it.
        assert!(!runs("bash", &["/bin/sh", "/Users/me/bin/claude-helper"], "claude"));
        assert!(!runs("bash", &["bash", "-c", "claude --resume x"], "claude"));
        assert!(!runs("bash", &["-bash"], "claude"));
        // Python-wrapped launchers: Vibe's script on Linux and macOS, and its
        // Windows workers running `python …/vibe.exe`.
        assert!(runs("python3.14", &["python3.14", "/home/me/.local/bin/vibe", "--yolo"], "vibe"));
        assert!(runs("python", &["python", "C:/Users/me/.local/bin/vibe.exe", "--resume", "x"], "vibe"));
        assert!(runs("python3", &["python3", "/Users/me/.local/bin/vibe"], "vibe"));
        // A versioned Windows executable: python3.14.exe stems to python3.14.
        assert!(runs("python3.14.exe", &["python3.14.exe", "C:/Python314/vibe.exe"], "vibe"));
        // But not a script that merely has the name, or a path through a
        // folder that has it, or `python -m vibe` (found by its lock instead).
        assert!(!runs("python3", &["python3", "/home/me/codex.py"], "codex"));
        assert!(!runs("python3", &["python3", "/home/me/projects/vibe-clone/main.py"], "vibe"));
        assert!(!runs("python3", &["python3", "-m", "vibe"], "vibe"));
        assert!(!runs("python3", &["python3", "/home/me/.local/bin/vibe-app-server.exe"], "vibe"));
    }

    #[test]
    fn resume_argument() {
        let id = "01a1e20f-eb7a-7971-a81c-602f1b0f42f0";
        let cmd = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(resumed_thread(&cmd(&["codex", "resume", "-c", "x=1", id])), Some(id.into()));
        assert_eq!(resumed_thread(&cmd(&["codex", "--yolo"])), None);
        assert_eq!(resumed_thread(&cmd(&["codex", "resume", "--last"])), None);
    }

    #[test]
    fn vibe_resume_argument() {
        let id = "01a2cd7f-ad59-7220-b78d-dd974d26e71a";
        let cmd = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(resumed_vibe_session(&cmd(&["vibe", "--resume", id])), Some(id.into()));
        assert_eq!(resumed_vibe_session(&cmd(&["vibe", "--session-id", id, "--yolo"])), Some(id.into()));
        assert_eq!(resumed_vibe_session(&cmd(&["vibe", &format!("--resume={id}")])), Some(id.into()));
        // No id: the session picker, the last session, or a fresh start.
        assert_eq!(resumed_vibe_session(&cmd(&["vibe", "--resume"])), None);
        assert_eq!(resumed_vibe_session(&cmd(&["vibe", "-c"])), None);
        assert_eq!(resumed_vibe_session(&cmd(&["vibe", "--yolo"])), None);
        // A sub-agent's id is not a main session's.
        assert_eq!(resumed_vibe_session(&cmd(&["vibe", "--resume", "child-820fb4871f44888244240aa6"])), None);
    }

    /// Locks below the launcher name its session, newest first; a stale lock
    /// (holder started after it was acquired) is ignored, and the command
    /// line is the fallback.
    #[test]
    fn vibe_session_from_locks_below_the_launcher() {
        let me = std::process::id();
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd").args(["/c", "pause"]).stdin(std::process::Stdio::piped()).spawn()
        } else {
            std::process::Command::new("cat").stdin(std::process::Stdio::piped()).spawn()
        }
        .unwrap();
        let kid = child.id();
        // Refreshed once the child exists, so both processes are visible.
        let mut sys = System::new().unwrap();
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        let id = |n: u8| format!("01a2cd7f-ad59-7220-b78d-dd974d26e7{n:02x}");
        let (a, b) = (id(1), id(2));
        let now = SystemTime::now();
        let old = UNIX_EPOCH + Duration::from_secs(1);
        let launcher = |cmd: Vec<String>| VibeProcess { pid: me, cmd };
        let children: HashMap<Pid, Vec<Pid>> = [(Pid::from_u32(me), vec![Pid::from_u32(kid)])].into();
        let registry = |entries: &[(u32, &str, SystemTime)]| {
            entries.iter().map(|(pid, id, at)| (*pid, (id.to_string(), *at))).collect::<HashMap<_, _>>()
        };
        let cmd = vec!["vibe".to_string(), "--resume".to_string(), b.clone()];

        // The launcher's own lock wins over the id on its command line: that
        // is how a `/clear` to another session is picked up.
        assert_eq!(vibe_session(&registry(&[(me, &a, now)]), &children, &sys, &launcher(cmd.clone())), Some(a.clone()));
        // The newest lock below the launcher wins.
        assert_eq!(
            vibe_session(
                &registry(&[(me, &a, now - Duration::from_secs(1)), (kid, &b, now)]),
                &children,
                &sys,
                &launcher(cmd.clone())
            ),
            Some(b.clone())
        );
        // A lock the current process could not have taken (it started after)
        // names a reused pid: ignored, and the command line answers instead.
        assert_eq!(vibe_session(&registry(&[(me, &a, old)]), &children, &sys, &launcher(cmd.clone())), Some(b.clone()));
        // No lock: the command line, or nothing.
        assert_eq!(vibe_session(&registry(&[]), &children, &sys, &launcher(cmd.clone())), Some(b.clone()));
        assert_eq!(vibe_session(&registry(&[]), &children, &sys, &launcher(vec!["vibe".into()])), None);

        drop(child.stdin.take());
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Vibe runs its command shells in workers below its launcher, so its
    /// whole tree is searched; other agents still only look at their direct
    /// children, and another agent's subtree is left alone.
    #[test]
    fn vibe_commands_are_found_below_its_workers() {
        use AgentKind::{Claude, Vibe};
        let t = procs(&[
            (10, 1, "bash.exe -i -l", None),
            (20, 10, "vibe.exe --session-id x", Some(Vibe)),
            (21, 20, "python.exe C:/tools/vibe.exe --session-id x", Some(Vibe)),
            (22, 21, "python.exe C:/tools/vibe-app-server.exe", None),
            (30, 22, "bash.exe -c npm run dev", None),
            (31, 30, "node.exe vite", None),
            // An interactive shell is not a command, and is not searched through.
            (32, 22, "bash.exe -i", None),
            (33, 32, "vim.exe notes.md", None),
            // Another agent's subtree is not searched.
            (40, 22, "claude.exe", Some(Claude)),
            (41, 40, "bash.exe -c make", None),
            (42, 41, "make.exe", None),
        ]);
        assert_eq!(t.agent_commands(20, Vibe), ["node"]);
        assert_eq!(t.agent_commands(20, Claude), Vec::<String>::new(), "direct children only");
        assert_eq!(t.agent_commands(40, Claude), ["make"]);
    }

    #[test]
    fn hook_reports_go_to_the_terminal_that_just_submitted() {
        let t = |secs: u64| UNIX_EPOCH + Duration::from_secs(secs);
        let proc_at = |started: u64| CodexProcess { pid: 1, started, cwd: None, cmd: vec![] };
        let (a, b) = (proc_at(1_000), proc_at(1_010));
        let candidates = [(PaneId(1), &a), (PaneId(2), &b)];
        let report = |at: SystemTime, env_pane: Option<PaneId>| HookReport {
            session_id: "s".into(),
            cwd: "/w".into(),
            event: "UserPromptSubmit".into(),
            at,
            env_pane,
        };
        let mut submits = HashMap::new();
        submits.insert(PaneId(1), vec![t(1_100), t(1_200)]);
        submits.insert(PaneId(2), vec![t(1_150), t(1_300)]);

        // Pane 1 pressed Enter at 1200, just before the event at 1200.2; pane 2's
        // Enter at 1300 came after it and does not count.
        let at = t(1_200) + Duration::from_millis(200);
        assert_eq!(attribute(&report(at, None), &candidates, &submits), Some(PaneId(1)));
        assert_eq!(attribute(&report(t(1_301), None), &candidates, &submits), Some(PaneId(2)));
        // A SessionStart right after a Codex started belongs to that one.
        assert_eq!(attribute(&report(t(1_011), None), &candidates, &HashMap::new()), Some(PaneId(2)));
        // A single Codex in the folder needs no timing.
        assert_eq!(attribute(&report(t(5), None), &candidates[..1], &submits), Some(PaneId(1)));
        // Nothing to go on: the pane id the hook saw breaks the tie.
        let same = [(PaneId(1), &a), (PaneId(2), &a)];
        assert_eq!(attribute(&report(t(999), Some(PaneId(2))), &same, &HashMap::new()), Some(PaneId(2)));
        assert_eq!(attribute(&report(t(999), None), &same, &HashMap::new()), None);
    }

    #[test]
    fn exit_needs_consecutive_misses() {
        let tmp = tempfile::tempdir().unwrap();
        let mut d = Detector::new(homes(tmp.path()));
        let pane = PaneId(1);
        let obs = ObservedAgent { kind: AgentKind::Claude, session_id: Some("x".into()), pid: 9 };
        d.last.insert(pane, obs);
        // Our own pid has no agent below it.
        let me = std::process::id();
        assert!(d.scan(&[(pane, me)]).is_empty(), "first miss is tolerated");
        assert_eq!(d.scan(&[(pane, me)]), vec![(pane, None)]);
        assert!(d.scan(&[(pane, me)]).is_empty(), "reported once");
    }
}
