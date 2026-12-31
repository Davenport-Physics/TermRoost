//! Alerts from real shells: the shell integration reports failed commands,
//! and the sequences agents send get through the PTY (ConPTY on Windows).

use std::path::Path;
use std::time::{Duration, Instant};

use termroost_core::*;

fn open(dir: &Path) -> Core {
    let agents = dir.join("agent-homes");
    Core::open(Config {
        data_dir: Some(dir.to_path_buf()),
        autosave_interval: Duration::from_millis(500),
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
}

/// The shell under test, and how to make it print raw bytes given as `\e`-style text.
struct Shell {
    command: String,
    prompt: &'static str,
    fail: &'static str,
    print: fn(&str) -> String,
    /// A command that waits a moment.
    pause: &'static str,
}

#[cfg_attr(windows, allow(dead_code))]
fn bash(command: String) -> Shell {
    Shell {
        command,
        // Lines come back without trailing spaces.
        prompt: "$",
        fail: "(exit 3)",
        print: |s| format!("printf '{}'", s.replace(r"\e", r"\033").replace(r"\a", r"\007")),
        pause: "sleep 1",
    }
}

#[cfg(windows)]
fn windows_powershell() -> Shell {
    Shell {
        command: "powershell.exe -NoLogo -NoProfile".into(),
        prompt: "PS ",
        fail: "cmd /c exit 3",
        pause: "Start-Sleep -Milliseconds 1000",
        print: |s| {
            let s = s.replace('\'', "''").replace(r"\e", "' + [char]27 + '").replace(r"\a", "' + [char]7 + '");
            // UTF-8, as agents write it (Windows PowerShell defaults to the OEM code page).
            format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; [Console]::Write('{s}')")
        },
    }
}

#[cfg(windows)]
#[test]
fn powershell() {
    check(windows_powershell());
}

#[cfg(windows)]
#[test]
fn powershell_says_where_it_is_at_every_prompt() {
    check_folder(windows_powershell());
}

/// Git Bash as TerminalRooster starts it: an interactive login shell, which
/// runs Git's own startup files first.
#[cfg(windows)]
#[test]
fn git_bash() {
    let exe = r"C:\Program Files\Git\bin\bash.exe";
    if !Path::new(exe).is_file() {
        eprintln!("Git Bash is not installed; skipped");
        return;
    }
    check(bash(format!("\"{exe}\" -i -l")));
}

#[cfg(windows)]
#[test]
fn git_bash_says_where_it_is_at_every_prompt() {
    let exe = r"C:\Program Files\Git\bin\bash.exe";
    if !Path::new(exe).is_file() {
        eprintln!("Git Bash is not installed; skipped");
        return;
    }
    check_folder(bash(format!("\"{exe}\" -i -l")));
}

#[cfg(not(windows))]
#[test]
fn bash_without_startup_files() {
    check(bash("bash --norc --noprofile".into()));
}

#[cfg(not(windows))]
#[test]
fn bash_says_where_it_is_at_every_prompt() {
    check_folder(bash("bash --norc --noprofile".into()));
}

/// zsh as TerminalRooster starts it, with the startup files of a home in
/// `dir` instead of the user's: a stand-in named `zsh`, so it gets zsh's
/// integration, starts the real one with that `HOME`. Its `.zshrc` sets a
/// prompt and a hook of its own, as a user's does. `None` without zsh.
#[cfg(not(windows))]
fn zsh(dir: &Path) -> Option<Shell> {
    use std::os::unix::fs::PermissionsExt;
    let real = ["/bin/zsh", "/usr/bin/zsh", "/usr/local/bin/zsh"].into_iter().find(|p| Path::new(p).is_file())?;
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let rc = "PS1='$ '\nHISTFILE=~/.zsh_history SAVEHIST=100 HISTSIZE=100\nmine() { true }\nprecmd_functions+=(mine)\n";
    std::fs::write(home.join(".zshrc"), rc).unwrap();
    let zsh = dir.join("bin").join("zsh");
    std::fs::create_dir_all(zsh.parent().unwrap()).unwrap();
    std::fs::write(&zsh, format!("#!/bin/sh\nHOME='{}' exec '{real}' \"$@\"\n", home.display())).unwrap();
    std::fs::set_permissions(&zsh, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Typed into as bash is.
    Some(bash(zsh.display().to_string()))
}

#[cfg(not(windows))]
#[test]
fn zsh_with_startup_files() {
    let dir = tempfile::tempdir().unwrap();
    let Some(shell) = zsh(dir.path()) else { return eprintln!("zsh is not installed; skipped") };
    check(shell);
}

#[cfg(not(windows))]
#[test]
fn zsh_says_where_it_is_at_every_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let Some(shell) = zsh(dir.path()) else { return eprintln!("zsh is not installed; skipped") };
    check_folder(shell);
}

fn next_alert(core: &mut Core, pane: PaneId, timeout: Duration) -> Alert {
    let events = core.events();
    let deadline = Instant::now() + timeout;
    loop {
        match events.try_recv() {
            Ok(e) => {
                core.apply_event(&e);
                if let Event::Alert { pane: p, alert } = e
                    && p == pane
                {
                    return alert;
                }
            }
            Err(_) => {
                assert!(Instant::now() < deadline, "timed out waiting for an alert");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

fn wait_for_text(core: &mut Core, pane: PaneId, needle: &str) {
    let events = core.events();
    let deadline = Instant::now() + Duration::from_secs(20);
    let text = |core: &Core| core.terminal(pane).map(|h| h.with_content(|c| c.text())).unwrap_or_default();
    while !text(core).contains(needle) {
        while let Ok(e) = events.try_recv() {
            core.apply_event(&e);
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {needle:?}; the screen shows:
{}",
            text(core)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn check(shell: Shell) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(shell.command.clone()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = core.state().active_tab().unwrap().layout.first_pane();
    wait_for_text(&mut core, pane, shell.prompt);
    let h = core.terminal(pane).unwrap();
    let run = |line: &str| h.write(format!("{line}\r"));
    let long = Duration::from_secs(20);

    // A failing command, reported by the shell integration with its command line.
    run(shell.fail);
    assert_eq!(next_alert(&mut core, pane, long), Alert::CommandFailed { code: 3, command: Some(shell.fail.into()) });
    // An empty line repeats no status.
    run("");

    // Codex's lifecycle state (OSC 7501).
    run(&(shell.print)(r"\e]7501;state=working:app=codex\e\"));
    run(&(shell.print)(r"\e]7501;state=done:app=codex\e\"));
    assert_eq!(
        next_alert(&mut core, pane, long),
        Alert::Agent { agent: Some(AgentKind::Codex), event: AgentEvent::Done, message: None }
    );

    // Antigravity's lifecycle state (OSC 7501, with base64 detail message).
    run(&(shell.print)(r"\e]7501;state=working:app=antigravity\a"));
    wait_for_activity(&mut core, pane, "Antigravity working", |a| a.agent_working && !a.is_idle());
    run(&(shell.print)(r"\e]7501;state=blocked:app=antigravity:kind=permission:msg=UnVuIHRlc3RzPw==\a"));
    assert_eq!(
        next_alert(&mut core, pane, long),
        Alert::Agent {
            agent: Some(AgentKind::Antigravity),
            event: AgentEvent::Approval,
            message: Some("Run tests?".into()),
        }
    );
    assert!(!h.agent_working());

    // Mistral Vibe's lifecycle state (OSC 7501, its blocked kind inside the
    // state field before app=vibe, as its program_status.rs encodes it).
    run(&(shell.print)(r"\e]7501;state=working:app=vibe\e\\"));
    run(&(shell.print)(r"\e]7501;state=blocked:kind=question:app=vibe\e\\"));
    assert_eq!(
        next_alert(&mut core, pane, long),
        Alert::Agent { agent: Some(AgentKind::Vibe), event: AgentEvent::Question, message: None }
    );
    run(&(shell.print)(r"\e]7501;state=done:app=vibe\e\\"));
    assert_eq!(
        next_alert(&mut core, pane, long),
        Alert::Agent { agent: Some(AgentKind::Vibe), event: AgentEvent::Done, message: None }
    );

    // Claude Code's title, which it sets while it runs. (Not from two commands:
    // between them, Git Bash's prompt sets a title of its own.)
    let working = (shell.print)("\\e]0;\u{25d0} Fixing\\a");
    let idle = (shell.print)("\\e]0;\u{2733} Fixing\\a");
    run(&format!("{working}; {}; {idle}", shell.pause));
    assert_eq!(
        next_alert(&mut core, pane, long),
        Alert::Agent { agent: Some(AgentKind::Claude), event: AgentEvent::Done, message: None }
    );

    // A program's own notification (OSC 9).
    run(&(shell.print)(r"\e]9;Build finished\a"));
    assert_eq!(next_alert(&mut core, pane, long), Alert::Notification { title: None, body: "Build finished".into() });

    // Another failure after all that: the integration still runs.
    run(shell.fail);
    assert_eq!(next_alert(&mut core, pane, long), Alert::CommandFailed { code: 3, command: Some(shell.fail.into()) });
}

/// What a program says of the folder (the shell of another computer, over
/// ssh, or a file with such a sequence in it) holds only until the next prompt.
fn check_folder(shell: Shell) {
    let dir = tempfile::tempdir().unwrap();
    // As the shell names it, which can be without a link in it.
    let home = std::fs::canonicalize(dir.path()).unwrap();
    let is_home = |d: Option<&Path>| d.and_then(|d| std::fs::canonicalize(d).ok()).is_some_and(|d| d == home);
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(shell.command.clone()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = core.state().active_tab().unwrap().layout.first_pane();
    wait_for_text(&mut core, pane, shell.prompt);
    let h = core.terminal(pane).unwrap();
    // bash only loads the integration at its first prompt.
    h.write("\r");
    wait_for_folder(&mut core, pane, "its own at a prompt", is_home);

    let slashes = other.display().to_string().replace('\\', "/");
    h.write(format!("{}\r", (shell.print)(&format!(r"\e]633;P;Cwd={slashes}\a"))));
    wait_for_folder(&mut core, pane, "the one a program names", |d| d == Some(&other));
    wait_for_folder(&mut core, pane, "its own at the next prompt", is_home);

    h.write(format!("{}\r", (shell.print)(r"\e]7;file://not-this-computer/home/me\a")));
    wait_for_folder(&mut core, pane, "none, for one without a path here", |d| d.is_none());
    wait_for_folder(&mut core, pane, "its own at the next prompt", is_home);
}

/// Waits until the folder recorded for a terminal passes `check`, looking at
/// it after each event.
fn wait_for_folder(core: &mut Core, pane: PaneId, what: &str, check: impl Fn(Option<&Path>) -> bool) {
    let events = core.events();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !check(core.state().pane(pane).unwrap().cwd.as_deref()) {
        match events.try_recv() {
            Ok(e) => core.apply_event(&e),
            Err(_) => {
                assert!(Instant::now() < deadline, "timed out waiting for a folder: {what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// What the quit confirmation lists: programs started from the shell, not the shell.
#[test]
fn running_programs_are_listed() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    let (shell, prompt, sleep, name) = if cfg!(windows) {
        ("powershell.exe -NoLogo -NoProfile", "PS ", "ping -n 30 127.0.0.1", "ping")
    } else {
        ("bash --norc --noprofile", "$", "sleep 30", "sleep")
    };
    core.dispatch(Command::SetDefaultShell(Some(shell.into()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = core.state().active_tab().unwrap().layout.first_pane();
    wait_for_text(&mut core, pane, prompt);
    assert_eq!(core.running_programs(), vec![], "an idle shell runs nothing");

    core.terminal(pane).unwrap().write(format!("{sleep}\r"));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let running = core.running_programs();
        if let [(p, names)] = running.as_slice()
            && *p == pane
            && names.iter().any(|n| n.name.eq_ignore_ascii_case(name))
        {
            break;
        }
        assert!(Instant::now() < deadline, "{name} not listed: {running:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Waits for an `ActivityChanged` of `pane` after which its activity passes `check`.
fn wait_for_activity(core: &mut Core, pane: PaneId, what: &str, check: impl Fn(&Activity) -> bool) {
    let events = core.events();
    let deadline = Instant::now() + Duration::from_secs(20);
    let activity = |core: &Core| core.terminal(pane).unwrap().activity();
    loop {
        match events.try_recv() {
            Ok(e) => {
                core.apply_event(&e);
                if e == Event::ActivityChanged(pane) && check(&activity(core)) {
                    return;
                }
            }
            Err(_) => {
                assert!(Instant::now() < deadline, "timed out waiting for {what}: {:?}", activity(core));
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Git Bash's own tools leave the Windows process tree, so the scan can't see
/// them; bash's shell integration says what runs. Skipped without Git Bash.
#[cfg(windows)]
#[test]
fn git_bash_says_what_runs() {
    let exe = r"C:\Program Files\Git\bin\bash.exe";
    if !Path::new(exe).is_file() {
        eprintln!("Git Bash is not installed; skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // No scan in this test: what runs comes from the shell alone.
    let mut core = Core::open(Config {
        data_dir: Some(dir.path().to_path_buf()),
        autosave_interval: Duration::from_secs(3600),
        ..Default::default()
    })
    .unwrap();
    core.dispatch(Command::SetDefaultShell(Some(format!("\"{exe}\" -i -l")))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = core.state().active_tab().unwrap().layout.first_pane();
    wait_for_text(&mut core, pane, "$");
    core.terminal(pane).unwrap().write("sleep 3\r");
    wait_for_activity(&mut core, pane, "sleep", |a| a.busy_programs().any(|p| p.name == "sleep"));
    wait_for_activity(&mut core, pane, "sleep to end", Activity::is_idle);
}

/// What the sidebar shows a terminal doing: programs from the periodic scan,
/// and an agent's turn from its own signals.
#[test]
fn activity_is_reported() {
    #[cfg(windows)]
    let (shell, program, name) = (windows_powershell(), "ping -n 4 127.0.0.1", "ping");
    #[cfg(not(windows))]
    let (shell, program, name) = (bash("bash --norc --noprofile".into()), "sleep 3", "sleep");
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(shell.command.clone()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = core.state().active_tab().unwrap().layout.first_pane();
    wait_for_text(&mut core, pane, shell.prompt);
    let h = core.terminal(pane).unwrap();
    assert!(h.activity().is_idle(), "{:?}", h.activity());
    let run = |line: &str| h.write(format!("{line}\r"));

    run(program);
    let runs = |a: &Activity| a.busy_programs().any(|p| p.name.eq_ignore_ascii_case(name));
    wait_for_activity(&mut core, pane, name, runs);
    wait_for_activity(&mut core, pane, "the program to end", Activity::is_idle);

    run(&(shell.print)("\\e]0;\u{25d0} Fixing\\a"));
    wait_for_activity(&mut core, pane, "the agent's turn", |a| a.agent_working && !a.is_idle());
    run(&(shell.print)("\\e]0;\u{2733} Fixing\\a"));
    wait_for_activity(&mut core, pane, "the end of the turn", Activity::is_idle);
}
