//! The helper program itself, started the way Terminal Rooster starts it on
//! a host: through `ssh`, by the host's login shell. There is no host: this
//! program stands in for `ssh`, and runs what it is given with a shell of
//! this computer, as a host's SSH server does, in a home folder of the
//! test's. So what a host's shell is asked (see `termroost_core::remote`)
//! meets the real shells: `sh`, and on Windows cmd and PowerShell.
//!
//! It has no test harness: the stand-in is started with `ssh`'s arguments,
//! and Terminal Rooster's side runs in a process of its own per login shell
//! (which `ssh` to run and which helper to copy are read from the
//! environment).

use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitCode};
use std::time::{Duration, Instant};

use termroost_core::remote::{BINARY_ENV, SSH_ENV};
use termroost_core::*;

/// The login shell of the host the stand-in plays: `sh`, `cmd` or `powershell`.
const SHELL_ENV: &str = "TERMROOST_TEST_LOGIN_SHELL";
/// The `sh` it runs, where that isn't just `sh` (Windows).
const SH_ENV: &str = "TERMROOST_TEST_SH";
/// The test's folder: the host's home folder is in it, and the list of what
/// `ssh` was asked to run.
const BASE_ENV: &str = "TERMROOST_TEST_SSH_BASE";
/// Set for a host that has the helper on its `PATH` (in this folder), and a
/// Terminal Rooster that has none to copy.
const ON_PATH_ENV: &str = "TERMROOST_TEST_HELPER_ON_PATH";
/// The argument that makes this program Terminal Rooster's side.
const CLIENT_ARG: &str = "--as-terminal-rooster";
const HOST: &str = "testhost";
/// A host `ssh` can't reach.
const NO_HOST: &str = "nohost";
/// The shell of the test's project: one that runs no profile and keeps no
/// history, so nothing typed here ends up in the user's own.
const SHELL: &str = if cfg!(windows) { "cmd.exe" } else { "sh" };

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == CLIENT_ARG) {
        as_terminal_rooster();
        return ExitCode::SUCCESS;
    }
    if std::env::var_os(SHELL_ENV).is_some() && args.iter().any(|arg| arg == "--") {
        return stand_in_for_ssh(&args);
    }
    // As `cargo test` starts it: a name to run only some may be given.
    let filter = args.iter().find(|arg| !arg.starts_with('-'));
    let me = std::env::current_exe().expect("this program");
    let helper = Path::new(env!("CARGO_BIN_EXE_terminalrooster-remote"));
    let shells = login_shells();
    // Each login shell with a helper to copy there; the first of them also
    // as that of a host with a helper of its own.
    let mut tests: Vec<(String, &str, &Option<PathBuf>, bool)> = shells
        .iter()
        .map(|(shell, sh)| (format!("the_helper_is_copied_and_started_through_{shell}"), *shell, sh, false))
        .collect();
    if let Some((shell, sh)) = shells.first() {
        tests.push((format!("the_hosts_own_helper_is_started_through_{shell}"), *shell, sh, true));
    }
    let mut failed = Vec::new();
    let mut passed = 0;
    for (name, shell, sh, on_path) in tests {
        if filter.is_some_and(|filter| !name.contains(filter.as_str())) {
            continue;
        }
        println!("test {name} ...");
        let base = tempfile::tempdir().expect("a temporary folder");
        let mut client = Process::new(&me);
        client.arg(CLIENT_ARG).env(SHELL_ENV, shell).env(BASE_ENV, base.path()).env(SSH_ENV, &me);
        if on_path {
            // Nothing here to copy: a file that isn't there.
            client.env(BINARY_ENV, base.path().join("no-helper")).env(ON_PATH_ENV, helper.parent().unwrap());
        } else {
            client.env(BINARY_ENV, helper);
        }
        if let Some(sh) = sh {
            client.env(SH_ENV, sh);
        }
        let ok = client.status().is_ok_and(|status| status.success());
        end_helpers(base.path());
        if ok {
            println!("test {name} ... ok");
            passed += 1;
        } else {
            println!("test {name} ... FAILED");
            failed.push(name);
        }
    }
    println!(
        "\ntest result: {}. {passed} passed; {} failed",
        if failed.is_empty() { "ok" } else { "FAILED" },
        failed.len()
    );
    if failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// The login shells a host of this system can have, that are here to play
/// them: each with the `sh` to run, when it is one.
fn login_shells() -> Vec<(&'static str, Option<PathBuf>)> {
    if !cfg!(windows) {
        return vec![("sh", None)];
    }
    let mut shells = vec![("cmd", None), ("powershell", None)];
    // Git Bash, set as the login shell of some Windows hosts.
    let path = std::env::var_os("PATH").unwrap_or_default();
    match session::shell::find_program("sh", &path) {
        Some(sh) => shells.push(("sh", Some(sh))),
        None => println!("no sh on PATH; a Windows host with a POSIX login shell is not played"),
    }
    shells
}

/// The home folder of the host, in the test's folder.
fn home_in(base: &Path) -> PathBuf {
    base.join("home")
}

/// Where the stand-in lists what it was asked to run, a line each.
fn asked_file(base: &Path) -> PathBuf {
    base.join("asked.log")
}

/// `ssh`, for a host that is this computer: runs what it is given with the
/// login shell [`SHELL_ENV`] names, in the test's home folder. Fails as
/// `ssh` does for [`NO_HOST`].
fn stand_in_for_ssh(args: &[String]) -> ExitCode {
    // `ssh`'s own failures end with 255.
    let failed = ExitCode::from(255);
    // Options, then `--`, the host, and what to run there.
    let Some(at) = args.iter().position(|arg| arg == "--") else { return failed };
    let (Some(host), Some(command)) = (args.get(at + 1), args.get(at + 2)) else { return failed };
    let (Some(base), Ok(shell)) = (std::env::var_os(BASE_ENV).map(PathBuf::from), std::env::var(SHELL_ENV)) else {
        return failed;
    };
    let word = command.split_whitespace().next().unwrap_or_default();
    let listed = std::fs::OpenOptions::new().create(true).append(true).open(asked_file(&base));
    if let Ok(mut listed) = listed {
        let _ = std::io::Write::write_all(&mut listed, format!("{word}\n").as_bytes());
    }
    if host == NO_HOST {
        eprintln!("ssh: Could not resolve hostname {host}: Name or service not known");
        return failed;
    }
    let home = home_in(&base);
    let mut run = match shell.as_str() {
        "cmd" => {
            let mut cmd = Process::new("cmd.exe");
            // As it is, in quotes cmd takes off: what cmd is given is not
            // divided into arguments.
            raw_arg(&mut cmd, &format!("/d /s /c \"{command}\""));
            cmd
        }
        "powershell" => {
            let mut powershell = Process::new("powershell.exe");
            powershell.args(["-NoProfile", "-Command", command]);
            powershell
        }
        _ => {
            let mut sh = Process::new(std::env::var_os(SH_ENV).unwrap_or_else(|| "sh".into()));
            sh.args(["-c", command]);
            sh
        }
    };
    let agents = base.join("host-agent-homes");
    run.current_dir(&home)
        .env("PATH", host_path())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        // (On Windows the helper asks the system for the home folder.)
        .env("TERMINALROOSTER_REMOTE_DIR", home.join(".terminalrooster"))
        .env("CLAUDE_CONFIG_DIR", agents.join("claude"))
        .env("CODEX_HOME", agents.join("codex"))
        .env("GROK_HOME", agents.join("grok"));
    match run.status() {
        Ok(status) => ExitCode::from(status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(1)),
        Err(e) => {
            eprintln!("ssh stand-in: can't run the {shell} of the host: {e}");
            failed
        }
    }
}

/// The host's `PATH`: this process's without the folders cargo adds for a
/// test run, which on Windows can make it longer than cmd looks through.
/// With the helper's folder, for a host that has one of its own.
fn host_path() -> std::ffi::OsString {
    let me = std::env::current_exe().unwrap_or_default();
    let target = me.ancestors().find(|dir| dir.file_name().is_some_and(|name| name == "target"));
    let here = std::env::var_os("PATH").unwrap_or_default();
    let kept = std::env::split_paths(&here).filter(|dir| !target.is_some_and(|target| dir.starts_with(target)));
    let own = std::env::var_os(ON_PATH_ENV).map(PathBuf::from);
    std::env::join_paths(own.into_iter().chain(kept)).unwrap_or(here.clone())
}

#[cfg(windows)]
fn raw_arg(command: &mut Process, text: &str) {
    std::os::windows::process::CommandExt::raw_arg(command, text);
}

#[cfg(not(windows))]
fn raw_arg(command: &mut Process, text: &str) {
    command.arg(text);
}

/// Ends the terminals' helpers the test leaves behind, failed or not.
fn end_helpers(base: &Path) {
    let Ok(clients) = std::fs::read_dir(home_in(base).join(".terminalrooster").join("clients")) else { return };
    // clients/<client>/<host>/hosts/<pane>.json
    let hosts = clients.flatten().filter_map(|client| std::fs::read_dir(client.path()).ok()).flatten().flatten();
    for host in hosts {
        let Ok(entries) = std::fs::read_dir(host.path().join("hosts")) else { continue };
        for entry in entries.flatten() {
            let Ok(info) = std::fs::read(entry.path()) else { continue };
            let pid = serde_json::from_slice::<serde_json::Value>(&info).ok().and_then(|v| v["pid"].as_u64());
            let Some(pid) = pid.map(|pid| pid.to_string()) else { continue };
            // With their programs: on Windows those don't end with them.
            #[cfg(windows)]
            let _ = Process::new("taskkill").args(["/F", "/T", "/PID", &pid]).output();
            #[cfg(unix)]
            let _ = Process::new("kill").args(["-9", &pid]).output();
        }
    }
    // Windows can't delete the helper's program while it still runs.
    std::thread::sleep(Duration::from_millis(500));
}

/// What `ssh` was asked to run since the list was last forgotten: the first
/// word of each (`exec` for `sh`, or `powershell`).
fn asked(base: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(asked_file(base)).unwrap_or_default();
    text.lines().map(str::to_owned).collect()
}

fn forget_asked(base: &Path) {
    let _ = std::fs::remove_file(asked_file(base));
}

/// Takes the events that came, and returns where the connections stood.
fn statuses(core: &mut Core) -> Vec<RemoteStatus> {
    let events = core.events();
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        core.apply_event(&event);
        if let Event::Remote { status, .. } = event {
            seen.push(status);
        }
    }
    seen
}

fn screen_text(core: &Core, pane: PaneId) -> String {
    core.terminal(pane).map(|h| h.with_content(|c| c.text())).unwrap_or_default()
}

fn wait_for_text(core: &mut Core, pane: PaneId, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        statuses(core);
        let text = screen_text(core, pane);
        if text.contains(needle) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {needle:?} on the screen:\n{text}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn type_line(core: &Core, pane: PaneId, line: &str) {
    core.terminal(pane).unwrap().write(format!("{line}\r"));
}

/// A line that prints `text`, written so that the line doesn't hold it:
/// what is typed shows on the screen too.
fn say(text: &str) -> String {
    let (start, end) = text.split_at(text.len() / 2);
    if cfg!(windows) { format!("echo {start}^{end}") } else { format!("echo {start}\"\"{end}") }
}

/// The helpers copied to the host: the names in `~/.terminalrooster/bin`.
fn helpers_there(base: &Path) -> Vec<String> {
    let bin = home_in(base).join(".terminalrooster").join("bin");
    let Ok(entries) = std::fs::read_dir(bin) else { return Vec::new() };
    entries.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect()
}

/// Terminal Rooster's side: connects to the host the stand-in plays, as the
/// app does, and uses it.
fn as_terminal_rooster() {
    let base = PathBuf::from(std::env::var_os(BASE_ENV).expect("the test's folder"));
    let posix_shell = std::env::var(SHELL_ENV).expect("the host's login shell") == "sh";
    let work = home_in(&base).join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("notes.txt"), "from the host").unwrap();
    let agents = base.join("agent-homes");
    let open = || {
        Core::open(Config {
            data_dir: Some(base.join("data")),
            agent_homes: AgentHomes {
                claude: agents.join("claude"),
                codex: agents.join("codex"),
                grok: agents.join("grok"),
                antigravity: agents.join("antigravity"),
                vibe: agents.join("vibe"),
            },
            ..Default::default()
        })
        .expect("open core")
    };
    // What each way of asking starts with.
    let (sh, powershell) = ("exec".to_owned(), "powershell".to_owned());

    // Nothing here to copy, and the host has a helper of its own: that one
    // is started, by the first way of asking a host's shell takes.
    if std::env::var_os(ON_PATH_ENV).is_some() {
        let mut core = open();
        assert_eq!(core.machine(Some(HOST)).resolve_dir(&work), Ok(work.clone()), "ssh was asked: {:?}", asked(&base));
        let seen = statuses(&mut core);
        assert!(!seen.contains(&RemoteStatus::Copying), "{seen:?}");
        assert!(helpers_there(&base).is_empty(), "nothing was copied");
        assert_eq!(asked(&base), if posix_shell { vec![sh] } else { vec![sh, powershell] });
        core.shutdown();
        return;
    }

    // The first connection: the helper isn't there, and is copied. A host
    // whose shell doesn't take `sh` is asked again as Windows' shells are.
    let mut core = open();
    let machine = core.machine(Some(HOST));
    assert_eq!(machine.resolve_dir(&work), Ok(work.clone()), "ssh was asked: {:?}", asked(&base));
    let seen = statuses(&mut core);
    assert!(seen.contains(&RemoteStatus::Copying), "{seen:?}");
    assert_eq!(seen.last(), Some(&RemoteStatus::Connected), "{seen:?}");
    let copies = helpers_there(&base);
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert!(copies[0].starts_with("terminalrooster-remote-"), "{copies:?}");
    assert_eq!(copies[0].ends_with(".exe"), cfg!(windows), "{copies:?}");
    let to_copy = if posix_shell {
        vec![sh.clone(); 3]
    } else {
        vec![sh.clone(), powershell.clone(), powershell.clone(), powershell.clone()]
    };
    assert_eq!(asked(&base), to_copy, "asked for the helper, to take a copy, and for the helper again");
    let Machine::Remote(host) = &machine else { panic!("{machine:?}") };
    assert_eq!(host.is_windows(), cfg!(windows));
    assert!(host.home().is_some());

    // A terminal there, and its files.
    let project = match core
        .dispatch(Command::CreateProject {
            name: "remote".into(),
            working_dir: work.clone(),
            shell: Some(SHELL.into()),
            host: Some(HOST.into()),
        })
        .unwrap()
    {
        Outcome::Project(project) => project,
        other => panic!("{other:?}"),
    };
    let pane = *core.state().panes.keys().next().unwrap();
    type_line(&core, pane, if cfg!(windows) { "set KEPT=still-here" } else { "KEPT=still-here" });
    type_line(&core, pane, &say("through-ssh"));
    wait_for_text(&mut core, pane, "through-ssh");
    let machine = core.project_machine(project);
    let listed = machine.list_dirs(vec![work.clone()]);
    let names: Vec<String> = listed[0].entries.as_ref().unwrap().iter().map(|e| e.name.clone()).collect();
    assert_eq!(names, ["notes.txt"]);
    // Every byte arrives as it is: the connection goes through the shells.
    let bytes: Vec<u8> = (0..=255u8).cycle().take(300_000).collect();
    machine.write_file(&work.join("bytes.bin"), &bytes).unwrap();
    assert!(std::fs::read(work.join("bytes.bin")).unwrap() == bytes, "the file there is what was sent");
    let (_, back) = machine.read_file(&work.join("bytes.bin"), 1 << 20).unwrap();
    assert!(back == bytes, "and comes back as it is");

    // The connection is dropped, which is seen though nothing is typed:
    // the terminal's own helper, which runs on, holds nothing of the
    // connection. It is made again in the way that fits the host, and
    // without copying.
    statuses(&mut core);
    forget_asked(&base);
    core.reconnect(HOST);
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !seen.ends_with(&[RemoteStatus::Lost, RemoteStatus::Connecting, RemoteStatus::Connected]) {
        seen.extend(statuses(&mut core));
        assert!(Instant::now() < deadline, "the connection did not come back: {seen:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    type_line(&core, pane, if cfg!(windows) { "echo got-%KEPT%" } else { "echo got-$KEPT" });
    wait_for_text(&mut core, pane, "got-still-here");
    assert_eq!(asked(&base), [if cfg!(windows) { powershell.clone() } else { sh.clone() }]);
    core.shutdown();
    drop(core);

    // Terminal Rooster, started again, finds the helper there.
    forget_asked(&base);
    let mut core = open();
    assert_eq!(core.machine(Some(HOST)).resolve_dir(&work), Ok(work.clone()));
    let seen = statuses(&mut core);
    assert!(!seen.contains(&RemoteStatus::Copying), "{seen:?}");
    assert_eq!(asked(&base), if posix_shell { vec![sh.clone()] } else { vec![sh.clone(), powershell] });
    assert_eq!(helpers_there(&base), copies);

    // A host SSH can't reach: said as SSH says it, and asked once.
    forget_asked(&base);
    let error = core.machine(Some(NO_HOST)).resolve_dir(&work).unwrap_err();
    assert!(error.contains("Could not resolve hostname"), "{error}");
    assert_eq!(asked(&base), [sh]);
    core.shutdown();
}
