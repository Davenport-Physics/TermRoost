//! What runs of commands are doing: stopping, and reloading when their
//! files change.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use super::output::Matcher;
use super::{Reload, RunSpec};
use crate::command::Event;
use crate::model::PaneId;
use crate::session::TerminalHandle;

/// How long a command has to end once asked to gently, before Ctrl+C is
/// sent, and again before its processes are ended.
const STOP_GRACE: Duration = Duration::from_secs(4);
/// Changes to files within this of each other reload once.
const SETTLE: Duration = Duration::from_millis(300);
/// A reload that says nothing for this long is taken to be over.
const RELOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// What a run of a command is doing, besides running (see
/// [`TerminalHandle::is_running`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunStatus {
    /// It was asked to stop: it is ending, or ended so.
    pub stopped: bool,
    /// Where reloading stands, for a command that reloads.
    pub reload: Option<ReloadState>,
}

/// Where reloading stands (see [`super::Reload`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReloadState {
    /// The program doesn't read what is typed yet (it is building).
    Starting,
    Ready,
    /// It reloads.
    Reloading,
    /// The last reload failed (it says why in the terminal).
    Failed,
}

/// The runs of the terminals that run commands.
#[derive(Default)]
pub(crate) struct Runs(HashMap<PaneId, Arc<Live>>);

impl Runs {
    pub fn get(&self, pane: PaneId) -> Option<&Arc<Live>> {
        self.0.get(&pane)
    }

    /// Records that `handle` runs `spec` now, in place of what ran before.
    /// Call before it starts: its output is watched from the first byte.
    pub fn start(
        &mut self,
        spec: &RunSpec,
        handle: &TerminalHandle,
        events: async_channel::Sender<Event>,
    ) -> Arc<Live> {
        if let Some(old) = self.0.remove(&handle.pane()) {
            old.end();
        }
        let live = Live::new(spec, handle.clone(), events);
        self.0.insert(handle.pane(), live.clone());
        live
    }

    /// The terminal's program ended: its run no longer reloads.
    pub fn ended(&mut self, pane: PaneId) {
        if let Some(live) = self.0.get(&pane) {
            live.end();
        }
    }

    /// The terminal is gone.
    pub fn remove(&mut self, pane: PaneId) {
        if let Some(live) = self.0.remove(&pane) {
            live.end();
        }
    }
}

/// One run of a command in a terminal.
pub(crate) struct Live {
    pane: PaneId,
    handle: TerminalHandle,
    /// The terminal's run of its program (see [`TerminalHandle::run_id`]),
    /// once started.
    run: AtomicU64,
    reload: Option<Reload>,
    stop_input: Option<String>,
    status: Mutex<RunStatus>,
    /// A reload was asked for while one went on: another follows it.
    again: AtomicBool,
    /// Counts reloads, so a timeout ends only its own.
    reloads: AtomicU64,
    events: async_channel::Sender<Event>,
    watcher: Mutex<Option<RecommendedWatcher>>,
}

/// What a phrase in the output means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said {
    Ready,
    Started,
    Done,
    Failed,
}

impl Live {
    fn new(spec: &RunSpec, handle: TerminalHandle, events: async_channel::Sender<Event>) -> Arc<Live> {
        let reload = spec.reload.clone().filter(|r| !r.input.is_empty());
        let state = reload.as_ref().map(|r| if r.ready.is_some() { ReloadState::Starting } else { ReloadState::Ready });
        let live = Arc::new(Live {
            pane: handle.pane(),
            handle,
            run: AtomicU64::new(0),
            reload,
            stop_input: spec.stop_input.clone().filter(|s| !s.is_empty()),
            status: Mutex::new(RunStatus { stopped: false, reload: state }),
            again: AtomicBool::new(false),
            reloads: AtomicU64::new(0),
            events,
            watcher: Mutex::new(None),
        });
        if let Some(reload) = &live.reload {
            live.watch_output(reload);
        }
        live
    }

    /// Watches the files in `dir`, where it runs, if it reloads when they
    /// change. Waits for the disk.
    pub fn watch(self: &Arc<Self>, dir: &Path) {
        if let Some(reload) = &self.reload {
            self.watch_files(dir, reload);
        }
    }

    pub fn status(&self) -> RunStatus {
        *self.status.lock().unwrap()
    }

    /// The terminal started it: `run` is the terminal's run of it.
    pub fn started(&self, run: Option<u64>) {
        self.run.store(run.unwrap_or(0), Ordering::Release);
    }

    fn changed(&self) {
        let _ = self.events.try_send(Event::RunChanged(self.pane));
    }

    /// No more reloading: the run ended or was replaced.
    fn end(&self) {
        let reloaded = self.status.lock().unwrap().reload.take().is_some();
        // After that, so a watcher only now made isn't kept (see `watch_files`).
        self.watcher.lock().unwrap().take();
        self.handle.set_output_hook(None);
        if reloaded {
            self.changed();
        }
    }

    /// Whether the terminal still runs this run.
    fn is_current(&self) -> bool {
        let run = self.run.load(Ordering::Acquire);
        run != 0 && self.handle.run_id() == Some(run)
    }

    /// Asks the command to end: gently first (its stop input, else Ctrl+C),
    /// then with Ctrl+C, then by ending its processes. Asked again while it
    /// ends, its processes end at once.
    pub fn stop(self: &Arc<Self>) {
        if !self.is_current() {
            return;
        }
        let again = std::mem::replace(&mut self.status.lock().unwrap().stopped, true);
        self.changed();
        if again {
            tracing::info!(pane = %self.pane, "ending a command at once");
            self.handle.end_process("─── stopped ───");
            return;
        }
        if self.handle.starting_since().is_some() {
            tracing::info!(pane = %self.pane, "stopping a command before it started");
            self.handle.end_process("─── stopped ───");
            return;
        }
        let gentle = self.stop_input.clone();
        tracing::info!(pane = %self.pane, gentle = gentle.is_some(), "stopping a command");
        self.handle.write(gentle.clone().map(String::into_bytes).unwrap_or_else(|| vec![0x03]));
        let live = Arc::downgrade(self);
        let run = self.run.load(Ordering::Acquire);
        std::thread::spawn(move || {
            let current =
                |live: &Weak<Live>| live.upgrade().filter(|l| l.run.load(Ordering::Acquire) == run && l.is_current());
            std::thread::sleep(STOP_GRACE);
            if gentle.is_some() {
                let Some(l) = current(&live) else { return };
                l.handle.write(vec![0x03]);
                drop(l);
                std::thread::sleep(STOP_GRACE);
            }
            if let Some(l) = current(&live) {
                tracing::info!(pane = %l.pane, "a command didn't end when asked; ending its processes");
                l.handle.end_process("─── stopped ───");
            }
        });
    }

    /// Reloads now if the program is ready for it, or once the reload going
    /// on is done.
    fn reload(self: &Arc<Self>) {
        let Some(reload) = &self.reload else { return };
        let mut status = self.status.lock().unwrap();
        match status.reload {
            Some(ReloadState::Ready | ReloadState::Failed) if !status.stopped && self.is_current() => {
                status.reload = Some(ReloadState::Reloading);
                drop(status);
                tracing::debug!(pane = %self.pane, "files changed; reloading");
                self.handle.write(reload.input.clone().into_bytes());
                self.reloading();
            }
            Some(ReloadState::Reloading) => self.again.store(true, Ordering::Release),
            _ => {}
        }
    }

    /// A reload began: it is shown until it says it is done, or for
    /// [`RELOAD_TIMEOUT`].
    fn reloading(self: &Arc<Self>) {
        let n = self.reloads.fetch_add(1, Ordering::AcqRel) + 1;
        self.changed();
        let live = Arc::downgrade(self);
        std::thread::spawn(move || {
            std::thread::sleep(RELOAD_TIMEOUT);
            if let Some(l) = live.upgrade().filter(|l| l.reloads.load(Ordering::Acquire) == n) {
                l.heard(Said::Done);
            }
        });
    }

    /// What the program said about reloading.
    fn heard(self: &Arc<Self>, said: Said) {
        let mut status = self.status.lock().unwrap();
        let Some(state) = status.reload else { return };
        let new = match (said, state) {
            (Said::Ready, ReloadState::Starting) => ReloadState::Ready,
            (Said::Ready, _) => return,
            (Said::Started, ReloadState::Reloading) => return,
            (Said::Started, _) => ReloadState::Reloading,
            (Said::Done, _) => ReloadState::Ready,
            (Said::Failed, _) => ReloadState::Failed,
        };
        status.reload = Some(new);
        drop(status);
        match new {
            // One asked for in the terminal.
            ReloadState::Reloading => self.reloading(),
            ReloadState::Ready | ReloadState::Failed if self.again.swap(false, Ordering::AcqRel) => {
                self.changed();
                self.reload();
            }
            _ => self.changed(),
        }
    }

    /// Reads the program's output for what `reload` listens for.
    fn watch_output(self: &Arc<Self>, reload: &Reload) {
        let phrases = reload
            .ready
            .iter()
            .map(|p| (p.clone(), Said::Ready))
            .chain(reload.started.iter().map(|p| (p.clone(), Said::Started)))
            .chain(reload.done.iter().map(|p| (p.clone(), Said::Done)))
            .chain(reload.failed.iter().map(|p| (p.clone(), Said::Failed)));
        let mut matcher = Matcher::new(phrases);
        let live = Arc::downgrade(self);
        self.handle.set_output_hook(Some(Box::new(move |bytes: &[u8]| {
            let said = matcher.feed(bytes);
            if said.is_empty() {
                return;
            }
            if let Some(live) = live.upgrade() {
                for s in said {
                    live.heard(s);
                }
            }
        })));
    }

    /// Reloads when files `reload` counts change below `dir`.
    fn watch_files(self: &Arc<Self>, dir: &Path, reload: &Reload) {
        let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
        let mut watcher = match notify::recommended_watcher(tx) {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!(pane = %self.pane, error = ?e.kind, "can't watch a command's files; it won't reload");
                return;
            }
        };
        for (path, mode) in watched(dir, &reload.skip) {
            if let Err(e) = watcher.watch(&path, mode) {
                tracing::debug!(pane = %self.pane, path = %path.display(), error = ?e.kind, "can't watch a folder");
            }
        }
        let live = Arc::downgrade(self);
        let (dir, reload) = (dir.to_path_buf(), reload.clone());
        let spawned = std::thread::Builder::new().name(format!("run-watch-{}", self.pane)).spawn(move || {
            // Ends when the watcher is dropped, which closes the channel.
            while let Ok(event) = rx.recv() {
                if !counts(&event, &dir, &reload) {
                    continue;
                }
                // What else changes with it (an editor saving several files).
                loop {
                    match rx.recv_timeout(SETTLE) {
                        Ok(_) => continue,
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                match live.upgrade() {
                    Some(l) => l.reload(),
                    None => return,
                }
            }
        });
        match spawned {
            Ok(_) => {
                let mut kept = self.watcher.lock().unwrap();
                // Unless the run ended while its folders were gone through.
                if self.status().reload.is_some() {
                    *kept = Some(watcher);
                }
            }
            Err(e) => tracing::warn!(error = %e, "can't watch a command's files"),
        }
    }
}

/// The folders to watch for changes below `dir`. Windows watches a whole
/// tree with one handle; elsewhere each folder takes one, so the folders
/// that don't count (`skip`, hidden ones, which hold builds and caches)
/// are left out.
fn watched(dir: &Path, skip: &[String]) -> Vec<(PathBuf, RecursiveMode)> {
    if cfg!(windows) {
        return vec![(dir.to_path_buf(), RecursiveMode::Recursive)];
    }
    let mut out = vec![(dir.to_path_buf(), RecursiveMode::NonRecursive)];
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|t| t.is_dir()) && !skipped(&name, skip) {
                out.push((entry.path(), RecursiveMode::Recursive));
            }
        }
    }
    out
}

fn skipped(name: &str, skip: &[String]) -> bool {
    name.starts_with('.') || skip.iter().any(|s| s == name)
}

/// Whether `event` changed a file that reloads: one with an extension
/// `reload` counts, below `dir` and not in a folder it skips.
fn counts(event: &notify::Result<notify::Event>, dir: &Path, reload: &Reload) -> bool {
    let Ok(event) = event else { return false };
    if !matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)) {
        return false;
    }
    event.paths.iter().any(|path| {
        let Ok(rel) = path.strip_prefix(dir) else { return false };
        let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
        let wanted = ext.is_some_and(|e| reload.extensions.iter().any(|x| x.eq_ignore_ascii_case(&e)));
        let folders = rel.parent().into_iter().flat_map(|p| p.components());
        wanted && !folders.map(|c| c.as_os_str().to_string_lossy().into_owned()).any(|c| skipped(&c, &reload.skip))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, CreateKind, ModifyKind};

    fn reload() -> Reload {
        Reload {
            extensions: vec!["dart".into()],
            skip: vec!["build".into()],
            input: "r".into(),
            ready: None,
            started: Vec::new(),
            done: Vec::new(),
            failed: Vec::new(),
        }
    }

    fn event(kind: EventKind, path: &Path) -> notify::Result<notify::Event> {
        Ok(notify::Event::new(kind).add_path(path.to_path_buf()))
    }

    #[test]
    fn only_changes_to_counted_files_outside_skipped_folders_reload() {
        let dir = Path::new("/p");
        let modify = EventKind::Modify(ModifyKind::Any);
        assert!(counts(&event(modify, &dir.join("lib/main.dart")), dir, &reload()));
        assert!(counts(&event(EventKind::Create(CreateKind::File), &dir.join("lib/a/NEW.DART")), dir, &reload()));
        assert!(!counts(&event(modify, &dir.join("lib/main.dart.swp")), dir, &reload()));
        assert!(!counts(&event(modify, &dir.join("build/gen/x.dart")), dir, &reload()));
        assert!(!counts(&event(modify, &dir.join(".dart_tool/x.dart")), dir, &reload()));
        assert!(!counts(&event(EventKind::Access(AccessKind::Any), &dir.join("lib/main.dart")), dir, &reload()));
        assert!(!counts(&event(modify, Path::new("/elsewhere/main.dart")), dir, &reload()));
        assert!(!counts(&Err(notify::Error::generic("x")), dir, &reload()));
    }
    #[test]
    fn stopped_before_it_started_it_never_runs() {
        let (events, _said) = async_channel::unbounded();
        let size = crate::session::GridSize::default();
        let handle = TerminalHandle::new(PaneId(1), events.clone(), Default::default(), 100, size, Default::default());
        let spec = RunSpec {
            key: "own:1".into(),
            name: "slow".into(),
            invocation: crate::run::Invocation::Line("slow".into()),
            cwd: std::env::temp_dir(),
            env: Vec::new(),
            stop_input: Some("q".into()),
            reload: None,
        };
        let live = Live::new(&spec, handle.clone(), events);
        let (go, ready) = mpsc::channel::<()>();
        let (told, hears) = mpsc::channel();
        let run = handle.start(Default::default(), move |start| {
            ready.recv().unwrap();
            told.send(start.is_wanted()).unwrap();
        });
        live.started(Some(run));
        live.stop();
        assert!(live.status().stopped && !handle.is_running());
        go.send(()).unwrap();
        assert!(!hears.recv_timeout(Duration::from_secs(10)).unwrap(), "still wanted");
    }
}
