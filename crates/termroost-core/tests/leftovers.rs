//! What a closed terminal ends of what ran in it, and what it leaves. This
//! test binary stands in for the programs: started with one of the
//! environment variables below set, an `_entry` test plays a coding agent, a
//! daemon, a program with a window, or a terminal's helper.
#![cfg(windows)]
// The stand-ins start programs to be left running, which the tests end.
#![allow(clippy::zombie_processes)]

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Program, Stdio};
use std::time::{Duration, Instant};

use termroost_core::*;

const AGENT_ENV: &str = "TERMINALROOSTER_TEST_AGENT";
const DAEMON_ENV: &str = "TERMINALROOSTER_TEST_DAEMON";
const WINDOW_ENV: &str = "TERMINALROOSTER_TEST_WINDOW";
const HOST_ENV: &str = "TERMINALROOSTER_TEST_LEFTOVERS_HOST";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Runs for minutes, then ends by itself: nothing a failed test leaves stays for good.
fn ping() -> Program {
    let mut c = Program::new("ping");
    c.args(["-n", "300", "127.0.0.1"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c
}

/// This test binary, running only the test `entry`.
fn this(entry: &str) -> Program {
    let mut c = Program::new(std::env::current_exe().unwrap());
    c.args(["--exact", entry, "--nocapture", "--test-threads=1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

fn read_when_written(file: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match std::fs::read_to_string(file) {
            Ok(text) if text.ends_with('\n') => return text,
            _ => assert!(Instant::now() < deadline, "{} was not written", file.display()),
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Stands in for a coding agent: a program on the terminal's console that
/// starts others the ways agents do, writes their process ids to the file
/// the environment names, then waits for input.
#[test]
fn agent_entry() {
    let Some(file) = std::env::var_os(AGENT_ENV) else { return };
    let file = PathBuf::from(file);
    let mut lines = vec![format!("agent {}", std::process::id())];
    // As a program the agent runs in the terminal.
    lines.push(format!("console {}", ping().spawn().unwrap().id()));
    // As agents run their commands, language servers and builds: on a console nobody sees.
    lines.push(format!("hidden {}", ping().creation_flags(CREATE_NO_WINDOW).spawn().unwrap().id()));
    // As a build tool starts its daemon: with no console, to serve other terminals too.
    let daemon = file.with_extension("daemon");
    this("daemon_entry")
        .env(DAEMON_ENV, &daemon)
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .unwrap();
    lines.push(read_when_written(&daemon).trim().to_owned());
    // As a program with a window, started from a script that hides its console.
    let window = file.with_extension("window");
    this("window_entry").env(WINDOW_ENV, &window).creation_flags(CREATE_NO_WINDOW).spawn().unwrap();
    lines.push(read_when_written(&window).trim().to_owned());
    std::fs::write(&file, lines.join("\n") + "\n").unwrap();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    std::thread::sleep(Duration::from_secs(300));
}

/// Stands in for a daemon, with a program of its own on a hidden console.
#[test]
fn daemon_entry() {
    let Some(file) = std::env::var_os(DAEMON_ENV) else { return };
    let child = ping().creation_flags(CREATE_NO_WINDOW).spawn().unwrap();
    std::fs::write(file, format!("daemon {}\ndaemons {}\n", std::process::id(), child.id())).unwrap();
    std::thread::sleep(Duration::from_secs(300));
}

/// Stands in for a program with a window: one that is off the screen, in no
/// task bar and never focused, so nobody at the computer sees it.
#[test]
fn window_entry() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, IsWindowVisible, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    };
    let Some(file) = std::env::var_os(WINDOW_ENV) else { return };
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: a window class Windows has, null for all that is optional.
    let window = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP | WS_VISIBLE,
            -32000,
            -32000,
            8,
            8,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    // SAFETY: the window just made, if any.
    let shown = !window.is_null() && unsafe { IsWindowVisible(window) } != 0;
    let kind = if shown { "window" } else { "no-window" };
    std::fs::write(file, format!("{kind} {}\n", std::process::id())).unwrap();
    // The window lives as long as this thread.
    std::thread::sleep(Duration::from_secs(300));
}

/// A terminal's helper (see `keep_running.rs`).
#[test]
fn helper_entry() {
    if std::env::var_os(HOST_ENV).is_some() {
        std::process::exit(host::serve());
    }
}

fn open(dir: &Path, helpers: bool) -> Core {
    let agents = dir.join("agent-homes");
    let host = HostCommand {
        program: std::env::current_exe().unwrap(),
        args: ["helper_entry", "--exact", "--nocapture", "--test-threads=1"].map(String::from).to_vec(),
        env: vec![(HOST_ENV.to_owned(), "1".to_owned())],
    };
    Core::open(Config {
        data_dir: Some(dir.to_path_buf()),
        autosave_interval: Duration::from_millis(200),
        agent_homes: AgentHomes {
            claude: agents.join("claude"),
            codex: agents.join("codex"),
            grok: agents.join("grok"),
            antigravity: agents.join("antigravity"),
            vibe: agents.join("vibe"),
        },
        host: helpers.then_some(host),
        resource_record: Duration::from_millis(300),
        ..Default::default()
    })
    .expect("open core")
}

/// The newest line of the record of what takes up the computer, once it
/// says what `wanted` asks of it.
fn record_says(dir: &Path, what: &str, wanted: impl Fn(&str) -> bool) -> String {
    let file = dir.join("logs").join("resources.log");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let last = text.lines().last().unwrap_or_default();
        if wanted(last) {
            return last.to_owned();
        }
        assert!(Instant::now() < deadline, "the record never said {what}; its last line:\n{last}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Waits for `cmd`'s prompt in the terminal of `pane`.
fn wait_for_prompt(core: &mut Core, pane: PaneId) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let events = core.events();
    loop {
        while let Ok(e) = events.try_recv() {
            core.apply_event(&e);
        }
        let text = core.terminal(pane).map(|h| h.with_content(|c| c.text())).unwrap_or_default();
        if text.contains('>') {
            return;
        }
        assert!(Instant::now() < deadline, "the shell didn't start:\n{text}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// The programs the stand-in agent started, by what they stand for. Ends
/// them all when dropped, so none outlives the test, failed or not.
struct Started(Vec<(String, u32)>);

impl Started {
    /// Starts the stand-in agent in the terminal of `pane`, whose shell is
    /// `cmd`, as typed there.
    fn in_terminal(core: &mut Core, pane: PaneId, dir: &Path) -> Started {
        let file = dir.join("started.txt");
        let script = dir.join("agent.cmd");
        let run = format!(
            "@set {AGENT_ENV}={}\r\n@\"{}\" --exact agent_entry --nocapture --test-threads=1\r\n",
            file.display(),
            std::env::current_exe().unwrap().display()
        );
        std::fs::write(&script, run).unwrap();
        // Once the shell reads what is typed.
        wait_for_prompt(core, pane);
        core.terminal(pane).unwrap().text(&format!("{}\r", script.display()));
        let started = read_when_written(&file)
            .lines()
            .filter_map(|l| {
                let (kind, pid) = l.split_once(' ')?;
                Some((kind.to_owned(), pid.parse().ok()?))
            })
            .collect();
        Started(started)
    }

    fn pid(&self, kind: &str) -> u32 {
        self.0.iter().find(|(k, _)| k == kind).unwrap_or_else(|| panic!("no {kind} among {:?}", self.0)).1
    }

    /// Checks what closing the terminal ended and what it left. Call once
    /// the terminal is closed and what it ends had the time to go.
    fn check(&self) {
        let gone = |kind: &str| {
            let left = LeftDir { pids: vec![self.pid(kind)], ..Default::default() };
            left.wait(Duration::from_secs(10))
        };
        let running = |kind: &str| !LeftDir { pids: vec![self.pid(kind)], ..Default::default() }.wait(Duration::ZERO);
        assert!(gone("agent"), "the agent ends with its terminal");
        assert!(gone("console"), "and what it ran on the terminal's console");
        assert!(gone("hidden"), "and what it ran on a console nobody sees");
        assert!(running("daemon"), "a program with no console left the terminal on purpose");
        assert!(running("daemons"), "and what that started is its own, wherever it runs");
        assert!(running("window"), "a program with a window stays");
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        for (_, pid) in &self.0 {
            let _ = Program::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output();
        }
    }
}

fn project_with_cmd(core: &mut Core, dir: &Path) -> (TabId, PaneId) {
    core.dispatch(Command::SetDefaultShell(Some("cmd.exe".into()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.into(), shell: None, host: None })
        .unwrap();
    let tab = core.state().active_tab().unwrap();
    (tab.id, tab.layout.first_pane())
}

/// Closing a terminal ends the programs that ran in it, also the ones a
/// coding agent started on consoles nobody sees, which closing the terminal
/// tells nothing: they ran on for good.
#[test]
fn a_closed_terminal_ends_what_ran_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path(), false);
    let (tab, pane) = project_with_cmd(&mut core, dir.path());
    let started = Started::in_terminal(&mut core, pane, dir.path());
    assert!(started.0.iter().any(|(kind, _)| kind == "window"), "the stand-in window shows: {:?}", started.0);

    core.dispatch(Command::DeleteTab(tab)).unwrap();
    // Waits for the terminals to be done closing, as quitting does.
    drop(core);
    started.check();
}

/// The same for a terminal that keeps running under a helper, once it is closed.
#[test]
fn a_closed_terminal_under_a_helper_ends_what_ran_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path(), true);
    let (tab, pane) = project_with_cmd(&mut core, dir.path());
    // Its first shell is up before it gives way to the helper's: a terminal
    // closed as it starts is another matter (see `closed_terminals_end_their_shells`).
    wait_for_prompt(&mut core, pane);
    core.dispatch(Command::SetKeepRunning { pane, on: true }).unwrap();
    let helper = dir.path().join("hosts").join(format!("{}.json", pane.0));
    let deadline = Instant::now() + Duration::from_secs(30);
    while !helper.exists() {
        assert!(Instant::now() < deadline, "the helper didn't start");
        std::thread::sleep(Duration::from_millis(30));
    }
    let started = Started::in_terminal(&mut core, pane, dir.path());

    core.dispatch(Command::DeleteTab(tab)).unwrap();
    drop(core);
    started.check();
}

/// The record of what takes up the computer tells what the terminals'
/// programs hold, and what a closed terminal left running: known by the
/// environment they were started with, since nothing that led to them is
/// there any more.
#[test]
fn the_record_tells_what_a_closed_terminal_left() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path(), false);
    let (tab, pane) = project_with_cmd(&mut core, dir.path());
    let started = Started::in_terminal(&mut core, pane, dir.path());
    // How many programs the line counts after `what`.
    let count =
        |line: &str, what: &str| -> Option<usize> { line.split_once(what)?.1.split_once(" programs ")?.0.parse().ok() };
    // The shell, the agent and the five programs it led to; the hosts of
    // their hidden consoles count too.
    let running =
        record_says(dir.path(), "what runs in the terminal", |l| count(l, "| in terminals: ").is_some_and(|n| n >= 7));
    assert!(!running.contains("left by closed terminals"), "{running}");
    assert!(running.contains(" processes, ") && running.contains("| most memory: "), "{running}");

    core.dispatch(Command::DeleteTab(tab)).unwrap();
    // The daemon, what it started, and the program with a window (and the
    // hosts of the two hidden consoles among them).
    let left = record_says(dir.path(), "what the closed terminal left", |l| {
        count(l, "| in terminals: ") == Some(0)
            && count(l, "| left by closed terminals: ").is_some_and(|n| (3..=5).contains(&n))
    });
    assert!(left.to_lowercase().contains("ping.exe"), "by name: {left}");
    drop(core);
    started.check();
}
