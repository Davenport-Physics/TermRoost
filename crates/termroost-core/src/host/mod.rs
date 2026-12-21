//! Terminals that keep running when TerminalRooster quits.
//!
//! Such a terminal's program runs under a helper process of its own (see
//! [`server`]), which owns its PTY. TerminalRooster shows the terminal as a
//! client of the helper; quitting it only disconnects. Started again, it
//! connects to the helper and finds the terminal as the program left it.

pub(crate) mod client;
mod console;
pub(crate) mod proto;
mod server;

pub use client::HostCommand;
pub use console::attach_console;
pub use server::serve;

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use super::client::{self, Connected, HostCommand};
    use super::proto::{self, Spec};
    use crate::command::Event;
    use crate::model::PaneId;
    use crate::session::{GridSize, HostPlan, StartAs, TerminalHandle};

    const HOST_ENV: &str = "TERMROOST_LIB_TEST_HOST";

    /// This test binary is the helper when started with `HOST_ENV` set.
    #[test]
    fn helper_entry() {
        if std::env::var_os(HOST_ENV).is_some() {
            std::process::exit(super::serve());
        }
    }

    fn start_helper(dir: &Path, pane: PaneId, program: &str, args: &[&str]) -> proto::ConnInfo {
        let command = HostCommand {
            program: std::env::current_exe().unwrap(),
            args: ["host::tests::helper_entry", "--exact", "--nocapture", "--test-threads=1"]
                .map(String::from)
                .to_vec(),
            env: vec![(HOST_ENV.to_owned(), "1".to_owned())],
        };
        let spec = Spec {
            pane,
            conn_file: proto::conn_file(dir, pane),
            token: proto::new_token(),
            program: program.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: dir.to_path_buf(),
            // As in a terminal: cargo's long PATH is too much for cmd.
            env: [("PATH".to_owned(), crate::terminal_path().to_string_lossy().into_owned())].into(),
            size: GridSize::default(),
            scrollback_lines: 1000,
            preload: None,
        };
        client::start(&command, &spec, dir).expect("start a helper")
    }

    fn handle(pane: PaneId) -> TerminalHandle {
        handle_with_events(pane).0
    }

    fn handle_with_events(pane: PaneId) -> (TerminalHandle, async_channel::Receiver<Event>) {
        let (events, rx) = async_channel::unbounded();
        let palette = std::sync::Arc::new(std::sync::RwLock::new(Default::default()));
        (TerminalHandle::new(pane, events, palette, 1000, GridSize::default(), Default::default()), rx)
    }

    /// Shows the terminal of a running helper. `asks_key`: see [`HostPlan`].
    fn plan(file: &Path, info: &proto::ConnInfo, asks_key: Option<bool>) -> HostPlan {
        HostPlan { existing: Some((file.to_owned(), info.clone())), steal: false, start: None, asks_key }
    }

    /// Has `terminal` show what `plan` leads to, as Terminal Rooster brings
    /// a terminal back.
    fn attach(terminal: &TerminalHandle, plan: HostPlan) {
        let start_as = StartAs { asks_key: plan.asks_key == Some(true), reattaches: true, ..StartAs::default() };
        terminal.start(start_as, move |start| assert!(start.attach_host(plan)));
    }

    fn wait(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn text(h: &TerminalHandle) -> String {
        h.with_content(|c| c.text())
    }

    /// A program that echoes typed lines.
    fn echo() -> (&'static str, &'static [&'static str]) {
        if cfg!(windows) { ("cmd", &["/c", "echo ready-1 & more"]) } else { ("sh", &["-c", "echo ready-1; exec cat"]) }
    }

    #[test]
    fn another_client_takes_over_and_gives_the_terminal_back() {
        let dir = tempfile::tempdir().unwrap();
        let pane = PaneId(9);
        let (program, args) = echo();
        let info = start_helper(dir.path(), pane, program, args);
        let file = proto::conn_file(dir.path(), pane);

        let here = handle(pane);
        attach(&here, plan(&file, &info, None));
        wait("the program's output here", || text(&here).contains("ready-1"));
        assert!(!here.is_shown_elsewhere());
        // An idle connection stays (the helper's wait for a hello is over).
        std::thread::sleep(Duration::from_secs(6));
        assert!(here.is_running(), "still connected after a quiet while");
        here.write("typed-later\r");
        wait("typing after a quiet while", || text(&here).contains("typed-later"));

        // A console window takes over; the terminal here waits.
        let size = GridSize { cols: 60, rows: 20, cell_width: 8, cell_height: 16 };
        let Connected::Attached(mut other) = client::connect(&info, true, false, size).unwrap() else { panic!() };
        assert!(other.welcome.is_some());
        wait("the terminal here to pause", || here.is_shown_elsewhere());
        let screen = other.reader.next().unwrap().unwrap();
        assert_eq!(screen.kind, proto::OUTPUT);
        assert!(String::from_utf8_lossy(&screen.payload).contains("ready-1"), "it gets the whole screen");
        proto::write_frame(&mut other.writer, proto::INPUT, b"typed-elsewhere\r").unwrap();
        // What is typed here meanwhile goes nowhere.
        here.write("typed-here\r");
        let mut seen = String::new();
        wait("the echo in the other window", || {
            let frame = other.reader.next().unwrap().unwrap();
            seen.push_str(&String::from_utf8_lossy(&frame.payload));
            seen.contains("typed-elsewhere")
        });

        // The window closes: the terminal shows here again, with what
        // happened meanwhile.
        drop(other);
        wait("the terminal back here", || !here.is_shown_elsewhere() && text(&here).contains("typed-elsewhere"));
        assert!(!text(&here).contains("typed-here"));
        here.write("typed-back\r");
        wait("typing here again", || text(&here).contains("typed-back"));

        // Taking it back from a window closes the window.
        let Connected::Attached(mut other) = client::connect(&info, true, false, size).unwrap() else { panic!() };
        wait("the terminal here to pause", || here.is_shown_elsewhere());
        assert!(here.take_back());
        wait("the window to be let go", || match other.reader.next() {
            Ok(Some(f)) => f.kind == proto::KICKED,
            _ => true,
        });
        wait("the terminal back here", || !here.is_shown_elsewhere());

        // Closing the terminal ends the helper.
        here.shutdown();
        wait("the helper to end", || !file.exists());
    }

    /// Says the word typed as a shell that asks for an API key does.
    fn key_sayer() -> (&'static str, &'static [&'static str]) {
        const POWERSHELL: &str = "Write-Host ready-1; while ($true) { $s = [Console]::ReadLine(); \
            $b = [Convert]::ToBase64String([Text.Encoding]::ASCII.GetBytes($s)); \
            [Console]::Write([char]27 + ']1337;SetUserVar=terminalrooster_key=' + $b + [char]7); \
            Write-Host said-$s }";
        const SH: &str = r#"echo ready-1; while read -r s; do b=$(printf %s "$s" | base64);
            printf '\033]1337;SetUserVar=terminalrooster_key=%s\007said-%s\n' "$b" "$s"; done"#;
        if cfg!(windows) {
            ("powershell", &["-NoLogo", "-NoProfile", "-Command", POWERSHELL])
        } else {
            ("sh", &["-c", SH])
        }
    }

    #[test]
    fn a_terminal_comes_back_where_its_question_for_a_key_is() {
        let dir = tempfile::tempdir().unwrap();
        let pane = PaneId(11);
        let (program, args) = key_sayer();
        let info = start_helper(dir.path(), pane, program, args);
        let file = proto::conn_file(dir.path(), pane);
        // Terminal Rooster is started, and shows the terminal. (It takes it
        // over: the helper may not know yet that the one before is gone.)
        let show = |asks_key| {
            let h = handle(pane);
            attach(&h, HostPlan { steal: true, ..plan(&file, &info, asks_key) });
            wait("the program's output", || text(&h).contains("ready-1"));
            h
        };
        let say = |h: &TerminalHandle, word: &str| {
            let times = || text(h).matches(&format!("said-{word}")).count();
            let before = times();
            h.write(format!("{word}\r"));
            wait("the program to say it", || times() > before);
        };

        let h = show(None);
        assert!(!h.asks_for_key() && !h.runs_with_key(), "nothing said yet");
        say(&h, "ask");
        h.detach();
        let h = show(Some(false));
        assert!(!h.asks_for_key(), "not what another agent's terminal goes by");
        h.detach();
        let h = show(Some(true));
        assert!(h.asks_for_key() && !h.runs_with_key());
        say(&h, "run");
        h.detach();
        let h = show(Some(true));
        assert!(!h.asks_for_key() && h.runs_with_key());
        say(&h, "end");
        h.detach();
        let h = show(Some(true));
        assert!(!h.asks_for_key() && !h.runs_with_key());

        // Another window shows it, and the rest happens there.
        say(&h, "ask");
        h.detach();
        let h = show(Some(true));
        let size = GridSize::default();
        let Connected::Attached(mut other) = client::connect(&info, true, false, size).unwrap() else { panic!() };
        wait("the terminal here to pause", || h.is_shown_elsewhere());
        assert!(h.asks_for_key());
        proto::write_frame(&mut other.writer, proto::INPUT, b"run\r").unwrap();
        wait("the key given there", || h.runs_with_key());
        proto::write_frame(&mut other.writer, proto::INPUT, b"end\r").unwrap();
        wait("its end there", || !h.runs_with_key());
        assert!(h.is_shown_elsewhere() && !h.asks_for_key());
        drop(other);
        wait("the terminal back here", || !h.is_shown_elsewhere());

        // One that has to wait from the start knows too. Ctrl+C ends the
        // question, which bash says nothing about.
        say(&h, "ask");
        let late = handle(pane);
        attach(&late, plan(&file, &info, Some(true)));
        wait("the other terminal to pause", || late.is_shown_elsewhere());
        assert!(late.asks_for_key());
        h.write([3]);
        wait("the question to be over", || !late.asks_for_key());

        h.shutdown();
        wait("the helper to end", || !file.exists());
    }

    #[test]
    fn a_terminal_comes_back_with_the_folder_its_shell_went_to() {
        let dir = tempfile::tempdir().unwrap();
        let pane = PaneId(10);
        // Once a line is typed, says it is in another folder.
        let (program, args, folder): (_, &[&str], _) = if cfg!(windows) {
            let script = "Write-Host ready-1; [void][Console]::ReadLine(); \
                          [Console]::Write([char]27 + ']633;P;Cwd=C:/Windows' + [char]7); \
                          Write-Host moved-on; Start-Sleep 60";
            ("powershell", &["-NoLogo", "-NoProfile", "-Command", script], r"C:\Windows")
        } else {
            let script = r"echo ready-1; read x; printf '\033]633;P;Cwd=/usr\007moved-on\n'; exec cat";
            ("sh", &["-c", script], "/usr")
        };
        let info = start_helper(dir.path(), pane, program, args);
        let file = proto::conn_file(dir.path(), pane);
        let (here, events) = handle_with_events(pane);
        attach(&here, plan(&file, &info, None));
        wait("the program's output here", || text(&here).contains("ready-1"));

        // It goes there while another window shows it.
        let Connected::Attached(mut other) = client::connect(&info, true, false, GridSize::default()).unwrap() else {
            panic!()
        };
        wait("the terminal here to pause", || here.is_shown_elsewhere());
        proto::write_frame(&mut other.writer, proto::INPUT, b"go\r").unwrap();
        let mut seen = String::new();
        wait("the program to move in the other window", || {
            let frame = other.reader.next().unwrap().unwrap();
            seen.push_str(&String::from_utf8_lossy(&frame.payload));
            seen.contains("moved-on")
        });
        let reported = || {
            std::iter::from_fn(|| events.try_recv().ok())
                .filter_map(|e| if let Event::CwdChanged { dir, .. } = e { Some(dir) } else { None })
                .last()
        };
        assert_eq!(reported(), None, "not known here yet");

        drop(other);
        wait("the terminal back here", || !here.is_shown_elsewhere() && text(&here).contains("moved-on"));
        assert_eq!(reported(), Some(Some(folder.into())));
        here.shutdown();
        wait("the helper to end", || !file.exists());
    }
}
