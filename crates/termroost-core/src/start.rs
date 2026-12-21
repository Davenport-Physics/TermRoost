//! Starting a terminal's program.
//!
//! Much of it waits for the disk: the folder the program starts in, the
//! helper that may have kept it running, the conversation its agent resumes,
//! the program itself. While the disk is busy each can take a second, and the
//! front end, which everything the user does goes through, can't wait for
//! that. So [`crate::Core`] only gathers what it knows, as a [`Starter`],
//! which does the rest on the terminal's own thread (see
//! [`TerminalHandle::start`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::agent::{self, AgentSession};
use crate::detect::AgentHomes;
use crate::host::{self, HostCommand};
use crate::model::{Pane, PaneId, Project, Settings};
use crate::remote::RemoteHost;
use crate::remote::wire::{OpenMode, OpenTerminal, Resume, StartSpec};
use crate::session::shell::ShellCommand;
use crate::session::{self, HostPlan, NewHost, RemotePlan, Resumer, SpawnSpec, Start, StartAs, TerminalHandle};
use crate::{Error, Result, base_env, base_env_with, resources, run};

/// How a pane's program is started.
#[derive(Default)]
pub(crate) struct How {
    /// Types the pane's resume command (its agent's, say) once the shell runs.
    pub resume: bool,
    /// Shows the program a helper kept running, if one did.
    pub existing: bool,
    /// Printed first, below what ran before.
    pub notice: Option<String>,
}

/// What is known of a pane when its program is to start.
#[derive(Clone)]
pub(crate) struct Starter {
    pub pane: Pane,
    pub project: Project,
    /// The session's folder.
    pub dir: PathBuf,
    pub settings: Settings,
    pub data_dir: PathBuf,
    /// See [`resources::INSTANCE_ENV`].
    pub instance: String,
    pub homes: AgentHomes,
    /// How helpers are started, if they can be.
    pub host: Option<HostCommand>,
    /// Where the shell integration scripts are.
    pub integration: Option<PathBuf>,
}

impl Starter {
    /// Starts the pane's program on this computer. `live` follows it, for a
    /// pane that runs a command.
    pub fn start_here(&self, start: &Start, how: How, live: Option<Arc<run::Live>>) {
        let (pane, terminal) = (self.pane.id, start.terminal());
        if how.existing && self.pane.keep_running {
            // A helper that kept the terminal running while Terminal Rooster was closed.
            let file = host::proto::conn_file(&self.data_dir, pane);
            if let Some(info) = host::proto::read_conn(&file).filter(|_| start.is_wanted()) {
                tracing::info!(%pane, helper = info.pid, "showing a terminal that kept running");
                let anew = self.new_host(&self.spec(terminal), terminal, how.resume);
                let asks_key = self.agent_asks_key();
                let plan = HostPlan { existing: Some((file.clone(), info)), steal: false, start: anew, asks_key };
                if start.attach_host(plan) {
                    return;
                }
            }
            end_if_closed(start, pane, &file);
        }
        if !start.is_wanted() {
            return;
        }
        if let Some(run) = &self.pane.run
            && !run.cwd.is_dir()
        {
            // Not somewhere else: the command was made for its folder.
            start.fail(&format!("─── {} doesn't exist ───", run.cwd.display()));
            return;
        }
        let spec = self.spec(terminal);
        if let Some(notice) = &how.notice {
            terminal.print_notice(notice);
        }
        let mut resume = None;
        if let Some(run) = &self.pane.run {
            tracing::info!(%pane, key = %run.key, program = %spec.shell.program, cwd = %spec.cwd.display(), "running a command");
            if let Some(live) = live {
                live.watch(&run.cwd);
            }
        } else {
            if let Some(new) = self.new_host(&spec, terminal, how.resume) {
                tracing::info!(%pane, shell = %spec.shell.program, cwd = %spec.cwd.display(), resume = how.resume, "starting shell under a helper");
                let asks_key = self.agent_asks_key();
                start.attach_host(HostPlan { existing: None, steal: false, start: Some(new), asks_key });
                return;
            }
            tracing::info!(%pane, shell = %spec.shell.program, cwd = %spec.cwd.display(), resume = how.resume, "starting shell");
            resume = how.resume.then(|| self.resumer());
        }
        start_or_say(start, &spec, resume);
    }

    /// How [`TerminalHandle::start`] is to treat a start as `how`.
    pub fn start_as(&self, how: &How) -> StartAs {
        let before = remote_resume(&self.pane);
        let resumes = how.resume && self.pane.run.is_none() && before != Resume::default();
        StartAs {
            asks_key: resumes && before.agent.as_ref().is_some_and(|a| a.asks_key) && self.key_shell().is_ok(),
            resume: resumes.then_some(before),
            reattaches: how.existing && self.pane.keep_running,
        }
    }

    /// Finds the line to resume with once the program runs.
    fn resumer(&self) -> Resumer {
        let starter = self.clone();
        Box::new(move |from| starter.resume_line(from))
    }

    /// Shows the pane's terminal, whose program runs on `host` under a helper
    /// found there or started.
    pub fn start_there(&self, start: &Start, how: How, host: RemoteHost) {
        let (pane, terminal) = (self.pane.id, start.terminal());
        if let Some(notice) = &how.notice {
            terminal.print_notice(notice);
        }
        // Without this computer's `PATH`: the host adds to its own.
        let mut env = base_env_with(|k| std::env::var_os(k).is_some());
        env.insert("TERMINALROOSTER_PANE_ID".to_owned(), pane.to_string());
        env.insert("TERMINALROOSTER_PROJECT".to_owned(), self.project.name.clone());
        // One that keeps running is shown as it is, if its helper runs on
        // there. Others start anew, as here: one left running there (as
        // Terminal Rooster quit or crashed without reaching the host) ends.
        let mode = if how.existing && self.pane.keep_running { OpenMode::ExistingOrNew } else { OpenMode::New };
        let spec = StartSpec {
            shell: self.project.shell.clone(),
            // Where the shell last was, else the session's folder.
            cwd: self.pane.cwd.iter().chain([&self.dir]).cloned().collect(),
            env,
            shell_integration: self.settings.shell_integration,
            scrollback_lines: self.settings.scrollback_lines,
            preload: self.preload(terminal),
            // As it is when the host is reached (see `run_remote_link`).
            resume: Resume::default(),
        };
        tracing::info!(%pane, host = host.name(), ?mode, resume = how.resume, "showing a remote terminal");
        let open = OpenTerminal { pane, mode, size: terminal.size(), start: spec };
        start.attach_remote(RemotePlan { host, open, preload_lines: self.settings.saved_scrollback_lines });
    }

    /// The shell the pane's terminal starts.
    pub fn shell(&self) -> ShellCommand {
        session::shell::resolve(self.project.shell.as_deref(), self.settings.default_shell.as_deref())
    }

    /// Whether the pane's agent gets an API key its terminal asks for; `None`
    /// without an agent.
    fn agent_asks_key(&self) -> Option<bool> {
        Some(self.pane.agent.as_ref()?.asks_key)
    }

    /// How the pane's shell asks for a key, and the folder of the scripts it
    /// takes, or why it can't.
    fn key_shell(&self) -> Result<(agent::key::KeyShell, &Path)> {
        key_shell(&self.project, &self.shell(), self.integration.as_deref())
    }

    /// The line that has the pane's shell ask for an API key and then run
    /// `launch` (see [`agent::key::KeyShell::ask`]), or why it can't.
    pub fn ask_line(&self, launch: &str, task: Option<&Path>) -> Result<String> {
        let (shell, scripts) = self.key_shell()?;
        Ok(shell.ask(launch, scripts, task))
    }

    /// What to run in the pane, in a directory that exists.
    fn spec(&self, terminal: &TerminalHandle) -> SpawnSpec {
        let mut shell = self.shell();
        let mut env = base_env();
        env.insert(resources::PANE_ENV.to_owned(), self.pane.id.to_string());
        env.insert(resources::INSTANCE_ENV.to_owned(), self.instance.clone());
        env.insert("TERMINALROOSTER_PROJECT".to_owned(), self.project.name.clone());
        if let Some(run) = &self.pane.run {
            let launch = run::launch(&run.invocation, &shell);
            env.extend(run.env.iter().cloned());
            return SpawnSpec { shell: launch.command, cwd: run.cwd.clone(), env, raw_args: launch.raw_args };
        }
        if self.settings.shell_integration
            && let Some(dir) = &self.integration
        {
            session::integration::apply(&mut shell, &mut env, dir, self.pane.id);
        }
        // Where the shell last was, unless that directory is gone.
        let last = self.pane.cwd.clone().filter(|d| d.is_dir());
        let cwd = last.or_else(|| Some(self.dir.clone()).filter(|d| d.is_dir())).unwrap_or_else(|| {
            let home = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()).unwrap_or_default();
            terminal.print_notice(&format!(
                "working directory {} does not exist; starting in {}",
                self.dir.display(),
                home.display()
            ));
            home
        });
        SpawnSpec { shell, cwd, env, raw_args: false }
    }

    /// How to start a helper for the pane's program, if it keeps running when
    /// TerminalRooster quits. What the terminal shows now stays above the
    /// program's output; `resume`: what ran before is resumed in it.
    fn new_host(&self, spec: &SpawnSpec, terminal: &TerminalHandle, resume: bool) -> Option<NewHost> {
        let command = self.host.clone().filter(|_| self.pane.keep_running)?;
        let dir = host::proto::hosts_dir(&self.data_dir);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(error = %e, dir = %dir.display(), "no folder for terminal helpers; the terminal won't keep running");
            return None;
        }
        Some(NewHost {
            command,
            cwd: dir,
            resume: resume.then(|| self.resumer()),
            spec: host::proto::Spec {
                pane: self.pane.id,
                conn_file: host::proto::conn_file(&self.data_dir, self.pane.id),
                token: host::proto::new_token(),
                program: spec.shell.program.clone(),
                args: spec.shell.args.clone(),
                cwd: spec.cwd.clone(),
                env: spec.env.clone(),
                size: terminal.size(),
                scrollback_lines: self.settings.scrollback_lines,
                preload: self.preload(terminal),
            },
        })
    }

    /// What the terminal shows, for a helper to show above its program's output.
    fn preload(&self, terminal: &TerminalHandle) -> Option<String> {
        let shown = terminal.snapshot(self.settings.saved_scrollback_lines).filter(|d| !d.is_empty())?;
        Some(String::from_utf8_lossy(&shown).into_owned())
    }

    /// What to type into a restored terminal: the agent's exact session when it
    /// is saved on disk, a fresh start of the agent when it is not (the session
    /// never got a message), else the pane's own resume command.
    fn resume_line(&self, from: &Resume) -> Option<String> {
        let Some(a) = &from.agent else { return from.command.clone() };
        let id = a.session_id.as_deref();
        if a.asks_key {
            // Never without its key, should the shell have changed to
            // one that can't ask: that would be the user's login.
            // Under its own id, which tells it from a Claude Code the
            // user starts here themselves (see `Core::record_agent`).
            let (line, task) = if id.is_some_and(|id| self.homes.claude_has_saved(id)) {
                (a.resume_command()?, None)
            } else {
                (a.launch_command(), id.and_then(|id| agent::key::task_file(&self.data_dir, id)))
            };
            let line = self.ask_line(&line, task.as_deref());
            return line.inspect_err(|e| tracing::warn!(pane = %self.pane.id, error = %e, "not resuming Mythos")).ok();
        }
        Some(match id {
            Some(id) if self.homes.session_exists(a.kind, id) => a.resume_command()?,
            _ => AgentSession { session_id: None, ..a.clone() }.launch_command(),
        })
    }
}

/// How `shell`, that of `project`'s terminals, asks for an API key, and the
/// folder of the scripts it takes (`scripts`, if they could be written), or
/// why it can't: that of a project on another computer can't.
pub(crate) fn key_shell<'a>(
    project: &Project,
    shell: &ShellCommand,
    scripts: Option<&'a Path>,
) -> Result<(agent::key::KeyShell, &'a Path)> {
    let shell = project.host.is_none().then(|| agent::key::KeyShell::of(shell)).flatten().ok_or_else(|| {
        let needs = "Mythos needs a project on this computer whose shell is bash, zsh or PowerShell.";
        Error::Invalid(needs.into())
    })?;
    let scripts = scripts.ok_or_else(|| {
        let failed = "The script that asks for the API key could not be written to the data folder. Restart \
                      Terminal Rooster to try again.";
        Error::Invalid(failed.into())
    })?;
    Ok((shell, scripts))
}

/// What a pane types once its program starts again (see
/// [`Starter::resume_line`]), for a remote host to work out.
pub(crate) fn remote_resume(pane: &Pane) -> Resume {
    Resume { agent: pane.agent.clone(), command: pane.resume_command.clone() }
}

/// Starts `spec`; a terminal whose program doesn't start says why, and
/// counts as ended. `resume`: see [`Start::spawn`].
pub(crate) fn start_or_say(start: &Start, spec: &SpawnSpec, resume: Option<Resumer>) {
    if let Err(e) = start.spawn(spec, resume) {
        let pane = start.terminal().pane();
        tracing::error!(%pane, program = %spec.shell.program, error = %e, "failed to start a terminal's program");
        start.fail(&format!("failed to start {}: {e}", spec.shell.program));
    }
}

/// Ends the helper that `file` leads to if the terminal was closed, or
/// started anew, before it got to show it.
pub(crate) fn end_if_closed(start: &Start, pane: PaneId, file: &Path) {
    if start.is_ended() {
        crate::end_helper_of(pane, file);
    }
}

/// The folders programs are being started in now, each as often as there are such programs.
static UNDER_WAY: (Mutex<Vec<PathBuf>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

/// A program is being started in a folder. Held until it runs, or has ended
/// again because nobody wanted it any more: Windows deletes no folder a
/// program works in (see [`wait_for_starts_in`]).
pub(crate) struct UnderWay(PathBuf);

impl UnderWay {
    /// Make it before checking that the program is still wanted, so that it
    /// is either waited for or not started.
    pub fn new(dir: &Path) -> UnderWay {
        UNDER_WAY.0.lock().unwrap().push(dir.to_path_buf());
        UnderWay(dir.to_path_buf())
    }
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        let mut dirs = UNDER_WAY.0.lock().unwrap();
        if let Some(i) = dirs.iter().position(|d| *d == self.0) {
            dirs.swap_remove(i);
        }
        UNDER_WAY.1.notify_all();
    }
}

/// Waits until no program is being started in `dir` or below it, for at most
/// `timeout`. Returns whether none is.
pub(crate) fn wait_for_starts_in(dir: &Path, timeout: Duration) -> bool {
    let until = Instant::now() + timeout;
    let mut dirs = UNDER_WAY.0.lock().unwrap();
    while dirs.iter().any(|d| crate::git::is_within(d, dir)) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        dirs = UNDER_WAY.1.wait_timeout(dirs, left).unwrap().0;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_waits_for_what_is_being_started_in_it() {
        let dir = Path::new("/no/such/worktree");
        assert!(wait_for_starts_in(dir, Duration::ZERO));
        let inside = UnderWay::new(&dir.join("crates"));
        let _beside = UnderWay::new(Path::new("/no/such/worktree-2"));
        assert!(!wait_for_starts_in(dir, Duration::from_millis(20)));
        let ends = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(inside);
        });
        assert!(wait_for_starts_in(dir, Duration::from_secs(10)));
        ends.join().unwrap();
    }
}
