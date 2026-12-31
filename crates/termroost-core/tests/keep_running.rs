//! Terminals that keep running when TerminalRooster quits, under helper
//! processes. This test binary is its own helper: started with `HOST_ENV`
//! set, its `helper_entry` test serves a terminal instead of testing.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use termroost_core::*;

const HOST_ENV: &str = "TERMROOST_TEST_HOST";

#[test]
fn helper_entry() {
    if std::env::var_os(HOST_ENV).is_some() {
        std::process::exit(host::serve());
    }
}

fn host_command() -> HostCommand {
    HostCommand {
        program: std::env::current_exe().unwrap(),
        args: ["helper_entry", "--exact", "--nocapture", "--test-threads=1"].map(String::from).to_vec(),
        env: vec![(HOST_ENV.to_owned(), "1".to_owned())],
    }
}

fn open(dir: &Path) -> Core {
    let agents = dir.join("agent-homes");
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
        host: Some(host_command()),
        ..Default::default()
    })
    .expect("open core")
}

/// Ends the helpers a test leaves behind, failed or not, so none outlive it
/// (and the temp dir, which is their working directory, can go).
struct Helpers(PathBuf);

impl Drop for Helpers {
    fn drop(&mut self) {
        kill_helpers(&self.0);
    }
}

/// Ends the helpers of the core in `dir` the hard way, their programs too.
fn kill_helpers(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir.join("hosts")) else { return };
    for entry in entries.flatten() {
        let Ok(info) = std::fs::read(entry.path()) else { continue };
        let Some(pid) = serde_json::from_slice::<serde_json::Value>(&info).ok().and_then(|v| v["pid"].as_u64()) else {
            continue;
        };
        let pid = pid.to_string();
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill").args(["/F", "/T", "/PID", &pid]).output();
        #[cfg(unix)]
        let _ = std::process::Command::new("kill").args(["-9", &pid]).output();
    }
    std::thread::sleep(Duration::from_millis(300));
}

/// Prints `start`, then after a while `late-output`, then echoes what is typed.
fn slow_printer() -> String {
    if cfg!(windows) {
        "cmd /c \"echo start & ping -n 4 127.0.0.1 >nul & echo late-output & more\"".to_owned()
    } else {
        "sh -c \"printf 'start\\n'; sleep 3; printf 'late-output\\n'; exec cat\"".to_owned()
    }
}

fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn pump(core: &mut Core) {
    let events = core.events();
    while let Ok(e) = events.try_recv() {
        core.apply_event(&e);
    }
}

fn screen_text(core: &Core, pane: PaneId) -> String {
    core.terminal(pane).map(|h| h.with_content(|c| c.text())).unwrap_or_default()
}

fn wait_for_text(core: &mut Core, pane: PaneId, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        pump(core);
        let text = screen_text(core, pane);
        if text.contains(needle) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {needle:?} on the screen:\n{text}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn shell_pid(core: &mut Core, pane: PaneId) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        pump(core);
        if let Some(pid) = core.terminal(pane).and_then(|h| h.shell_pid()) {
            return pid;
        }
        let text = screen_text(core, pane);
        assert!(Instant::now() < deadline, "timed out waiting for the shell's pid; the screen:\n{text}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn conn_file(dir: &Path, pane: PaneId) -> PathBuf {
    dir.join("hosts").join(format!("{}.json", pane.0))
}

#[test]
fn a_terminal_keeps_running_while_terminalrooster_is_closed() {
    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let (project, pane, pid) = {
        let mut core = open(dir.path());
        core.dispatch(Command::SetDefaultShell(Some(slow_printer()))).unwrap();
        let Outcome::Project(project) = core
            .dispatch(Command::CreateProject {
                name: "p".into(),
                working_dir: dir.path().into(),
                shell: None,
                host: None,
            })
            .unwrap()
        else {
            panic!()
        };
        let pane = core.state().active_tab().unwrap().layout.first_pane();
        core.dispatch(Command::SetKeepRunning { pane, on: true }).unwrap();
        wait_for_text(&mut core, pane, "start");
        let pid = shell_pid(&mut core, pane);
        assert!(conn_file(dir.path(), pane).exists(), "a helper runs the terminal");
        assert!(!screen_text(&core, pane).contains("late-output"));
        core.shutdown();
        (project, pane, pid)
    };

    // TerminalRooster is closed; the program goes on printing.
    std::thread::sleep(Duration::from_secs(4));
    assert!(conn_file(dir.path(), pane).exists(), "the helper outlived the core");

    let mut core = open(dir.path());
    wait_for_text(&mut core, pane, "late-output");
    assert_eq!(shell_pid(&mut core, pane), pid, "the same program, not a new one");
    assert!(core.state().pane(pane).unwrap().keep_running);
    let handle = core.terminal(pane).unwrap();
    assert!(handle.is_running());
    handle.write("typed-after\r");
    wait_for_text(&mut core, pane, "typed-after");

    // Closing the terminal ends its helper.
    core.dispatch(Command::DeleteProject(project)).unwrap();
    wait_until("the helper to end", Duration::from_secs(15), || !conn_file(dir.path(), pane).exists());
}

#[test]
fn switching_keep_running_off_ends_the_helper() {
    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let mut core = open(dir.path());
    let printer = if cfg!(windows) { "cmd /c \"echo hi & more\"" } else { "sh -c \"printf 'hi\\n'; exec cat\"" };
    core.dispatch(Command::SetDefaultShell(Some(printer.to_owned()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = core.state().active_tab().unwrap().layout.first_pane();
    let local_pid = shell_pid(&mut core, pane);
    assert!(!conn_file(dir.path(), pane).exists(), "terminals run in TerminalRooster by default");

    core.dispatch(Command::SetKeepRunning { pane, on: true }).unwrap();
    wait_until("a helper", Duration::from_secs(20), || conn_file(dir.path(), pane).exists());
    let mut hosted_pid = local_pid;
    wait_until("the helper's shell", Duration::from_secs(20), || {
        pump(&mut core);
        hosted_pid = core.terminal(pane).and_then(|h| h.shell_pid()).unwrap_or(local_pid);
        hosted_pid != local_pid
    });
    // What was on the screen before stays above the new shell's output.
    wait_for_text(&mut core, pane, "keeps running when Terminal Rooster quits");

    core.dispatch(Command::SetKeepRunning { pane, on: false }).unwrap();
    wait_until("the helper to end", Duration::from_secs(15), || !conn_file(dir.path(), pane).exists());
    let pid = shell_pid(&mut core, pane);
    assert_ne!(pid, hosted_pid);
    assert!(screen_text(&core, pane).contains("stops when Terminal Rooster quits"));
    core.terminal(pane).unwrap().write("still-typing\r");
    wait_for_text(&mut core, pane, "still-typing");
}

/// A disk that holds back the file which says where a helper is: a named
/// pipe in its place, until what it says is let through.
#[cfg(unix)]
struct HeldBack {
    file: PathBuf,
    aside: PathBuf,
}

#[cfg(unix)]
impl HeldBack {
    fn new(file: PathBuf) -> HeldBack {
        let aside = file.with_extension("aside");
        std::fs::rename(&file, &aside).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&file).status().unwrap().success());
        HeldBack { file, aside }
    }

    fn let_through(self) {
        use std::io::Write;
        // Once the core reads it.
        let mut pipe = std::fs::OpenOptions::new().write(true).open(&self.file).unwrap();
        let says = std::fs::read(&self.aside).unwrap();
        std::fs::rename(&self.aside, &self.file).unwrap();
        pipe.write_all(&says).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_helper_not_reached_yet_ends_with_its_terminal_but_not_on_quitting() {
    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some("sh -c \"echo hi; exec cat\"".into()))).unwrap();
    let created = Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None };
    let Outcome::Project(project) = core.dispatch(created).unwrap() else { panic!() };
    let pane = core.state().active_tab().unwrap().layout.first_pane();
    let file = conn_file(dir.path(), pane);
    core.dispatch(Command::SetKeepRunning { pane, on: true }).unwrap();
    wait_until("a helper", Duration::from_secs(20), || file.exists());
    wait_for_text(&mut core, pane, "hi");
    let pid = shell_pid(&mut core, pane);
    drop(core);

    // Quitting before it was reached leaves it running.
    let held = HeldBack::new(file.clone());
    drop(open(dir.path()));
    held.let_through();
    std::thread::sleep(Duration::from_secs(1));
    let mut core = open(dir.path());
    assert_eq!(shell_pid(&mut core, pane), pid, "the same program");
    drop(core);

    // Nor does moving its session, which waits for nothing to be lost.
    let held = HeldBack::new(file.clone());
    let mut core = open(dir.path());
    let tab = core.state().active_tab().unwrap().id;
    let elsewhere = tempfile::tempdir().unwrap();
    let moved = Command::RelocateTab { tab, working_dir: elsewhere.path().into() };
    assert!(matches!(core.dispatch(moved), Ok(Outcome::Relocated { left_running: 1 })));
    held.let_through();
    assert_eq!(shell_pid(&mut core, pane), pid, "the same program");
    drop(core);

    // Starting the terminal anew ends it, and the new one has its own.
    let held = HeldBack::new(file.clone());
    let mut core = open(dir.path());
    core.dispatch(Command::RestartPane(pane)).unwrap();
    held.let_through();
    let anew = shell_pid(&mut core, pane);
    assert_ne!(anew, pid);
    let gone = |pid: u32| LeftDir { pids: vec![pid], ..Default::default() }.wait(Duration::from_secs(15));
    assert!(gone(pid), "the old program outlived its terminal");
    wait_until("the new helper", Duration::from_secs(20), || file.exists());
    drop(core);

    // So does closing it.
    let held = HeldBack::new(file);
    let mut core = open(dir.path());
    core.dispatch(Command::DeleteProject(project)).unwrap();
    held.let_through();
    assert!(gone(anew), "the program outlived its terminal");
}

/// The lines on the screen that are a prompt with nothing typed at it.
#[cfg(windows)]
fn empty_prompts(core: &Core, pane: PaneId) -> usize {
    screen_text(core, pane).lines().filter(|l| l.trim_end().ends_with(['$', '>'])).count()
}

/// The title the tests' bash gives its window as it draws a prompt.
#[cfg(windows)]
const AT_PROMPT: &str = "at the prompt";

/// A `bashrc` for the tests: bash's usual history in `dir` instead of the
/// user's, and [`AT_PROMPT`].
#[cfg(windows)]
fn write_bashrc(dir: &Path) -> PathBuf {
    let rc = dir.join("bashrc");
    let history = dir.join("bash_history").display().to_string().replace('\\', "/");
    std::fs::write(&rc, format!("HISTFILE='{history}'\nPS1=\"$PS1\"'\\[\\e]0;{AT_PROMPT}\\a\\]'\n")).unwrap();
    rc
}

/// Whether `event` says that `pane`'s shell draws its first prompt. PowerShell
/// says where it is then; bash only from the next one on, so it has a title.
#[cfg(windows)]
fn is_at_prompt(event: &Event, pane: PaneId) -> bool {
    match event {
        Event::CwdChanged { pane: p, .. } => *p == pane,
        Event::TitleChanged { pane: p, title } => *p == pane && title == AT_PROMPT,
        _ => false,
    }
}

/// Opens the core and waits until the terminal's shell runs, has drawn its
/// prompt and its output then stopped.
#[cfg(windows)]
fn open_settled(dir: &Path, pane: PaneId) -> Core {
    let mut core = open(dir);
    let events = core.events();
    let mut drawn = false;
    let mut last = (None, Instant::now());
    let mut taken = false;
    wait_until("the terminal's output", Duration::from_secs(30), || {
        while let Ok(e) = events.try_recv() {
            drawn |= is_at_prompt(&e, pane);
            core.apply_event(&e);
        }
        let output = core.terminal(pane).map(|h| h.generation());
        if output != last.0 {
            last = (output, Instant::now());
        }
        // The core closed before may still hold on to the helper (it is in
        // this process, which goes on).
        if !taken && core.terminal(pane).is_some_and(|h| h.is_shown_elsewhere()) {
            core.bring_back(pane);
            taken = true;
        }
        // Connected to its helper, too.
        let runs = core.terminal(pane).and_then(|h| h.shell_pid()).is_some();
        runs && drawn && last.1.elapsed() > Duration::from_secs(2)
    });
    core
}

/// A helper that starts anew under a terminal's saved output (the old one
/// ended with the computer) shows the shell's prompt once when nothing was
/// typed at the old one: in the terminal, and in the helper's own copy of
/// the screen, which a terminal gets when it shows the program again.
/// `shell` starts the shell; `history` is the pane's history file; `command`
/// prints `first-42`.
#[cfg(windows)]
fn a_new_helper_shows_one_prompt(dir: &Path, shell: &str, history: impl Fn(PaneId) -> PathBuf, command: &str) {
    let _helpers = Helpers(dir.to_path_buf());
    let pane = {
        let mut core = open(dir);
        core.dispatch(Command::SetDefaultShell(Some(shell.to_owned()))).unwrap();
        core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.into(), shell: None, host: None })
            .unwrap();
        let pane = core.state().active_tab().unwrap().layout.first_pane();
        core.dispatch(Command::SetKeepRunning { pane, on: true }).unwrap();
        wait_until("a helper", Duration::from_secs(20), || conn_file(dir, pane).exists());
        // Typed as by the user (only then is the output saved), once the
        // shell has its own history file: nothing ends up in the user's.
        wait_until("the shell's history file", Duration::from_secs(20), || history(pane).is_file());
        core.terminal(pane).unwrap().text(&format!("{command}\r"));
        wait_for_text(&mut core, pane, "first-42");
        wait_until("the prompt", Duration::from_secs(20), || empty_prompts(&core, pane) >= 1);
        core.shutdown();
        pane
    };
    kill_helpers(dir);

    let mut core = open_settled(dir, pane);
    let text = screen_text(&core, pane);
    assert!(text.contains("first-42"), "{text}");
    assert_eq!(empty_prompts(&core, pane), 1, "{text}");
    core.shutdown();
    drop(core);

    // The same helper, shown again: its screen, with the earlier output
    // above it.
    let core = open_settled(dir, pane);
    core.terminal(pane).unwrap().scroll_lines(10, 0, 0);
    let text = screen_text(&core, pane);
    assert!(text.contains("first-42"), "{text}");
    assert_eq!(empty_prompts(&core, pane), 1, "{text}");
}

#[cfg(windows)]
#[test]
fn a_new_helper_shows_bash_prompt_once() {
    use termroost_core::session::shell;
    let Some(bash) = shell::detect_shells().into_iter().find(|o| o.name.to_lowercase().contains("bash")) else {
        eprintln!("no bash installed; skipping");
        return;
    };
    let bash = shell::split_command_line(&bash.command).unwrap().program;
    let dir = tempfile::tempdir().unwrap();
    let slashes = |p: &Path| p.display().to_string().replace('\\', "/");
    let rc = write_bashrc(dir.path());
    let shell = shell::join_command_line(&[bash.as_str(), "--rcfile", &slashes(&rc), "-i"]);
    let history = |pane: PaneId| dir.path().join(format!("shell-integration/history/{pane}.bash_history"));
    a_new_helper_shows_one_prompt(dir.path(), &shell, history, "echo first-$((6*7))");
}

#[cfg(windows)]
#[test]
fn a_new_helper_shows_powershell_prompt_once() {
    use termroost_core::session::shell;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let Some(program) = shell::find_program("powershell", &path) else {
        eprintln!("powershell not installed; skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shell = shell::join_command_line(&[program.display().to_string().as_str(), "-NoLogo", "-NoProfile"]);
    let history = |pane: PaneId| dir.path().join(format!("shell-integration/history/{pane}.ps_history"));
    a_new_helper_shows_one_prompt(dir.path(), &shell, history, "echo \"first-$(6*7)\"");
}
