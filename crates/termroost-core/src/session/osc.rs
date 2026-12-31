//! Finds the escape sequences alacritty ignores but notifications need, in
//! the raw output of a terminal:
//!
//! * `OSC 133 ; C` and `OSC 133 ; D ; <exit code>` (and VS Code's `OSC 633`):
//!   a shell integration reports that a command started and finished;
//!   `OSC 633 ; E ; <command>` names the command.
//! * `OSC 9 ; 4 ; <state> ; <percent>`: a progress indicator (ConEmu, Windows
//!   Terminal). Agents such as Grok show one while they work.
//! * `OSC 7501 ; state=<state>:app=<name>[:kind=<why>][:msg=<b64>]`: a program's
//!   lifecycle state (`working`, `done`, `error`, `blocked`, `idle`, `clear`),
//!   and `OSC 7501 ; ?` to query support. Codex, Antigravity (`agy`) and
//!   Mistral Vibe send it; the fields can come in any order.
//! * `OSC 9 ; <text>` (iTerm2), `OSC 777 ; notify ; <title> ; <body>`
//!   (urxvt, Ghostty, VTE) and `OSC 99` (kitty): a program asks for a desktop
//!   notification, e.g. Codex or Grok at the end of a turn.
//! * `OSC 7 ; file://<host>/<path>`, `OSC 9 ; 9 ; <path>` (ConEmu, Windows
//!   Terminal) and `OSC 633 ; P ; Cwd=<path>` (VS Code): the shell's working
//!   directory, so a restored terminal can start there again.
//! * `OSC 1337 ; SetUserVar=<name>=<b64>` (iTerm2, WezTerm): a program sets a
//!   variable of the terminal. Neovim, with Terminal Rooster's setup, says so
//!   that it listed a name's usages for the right panel.
//! * `CSI 2 J`, `CSI 3 J` and `ESC c` outside the alternate screen: the screen
//!   was cleared (see `terminal::Pin`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Where a shell says it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Cwd {
    /// An absolute path of this system.
    Dir(PathBuf),
    /// A directory without a path here: inside WSL, or on a computer the
    /// terminal is logged in to.
    Elsewhere,
}

impl Cwd {
    /// The directory, if this system has a path for it. One read from a
    /// helper may be named as its own computer names it.
    pub fn dir(self) -> Option<PathBuf> {
        match self {
            Cwd::Dir(dir) if dir.is_absolute() => Some(dir),
            _ => None,
        }
    }
}

/// A sequence of interest found in the output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Signal {
    /// A shell command started.
    CommandStart,
    /// A shell command finished, with its exit status when the shell sent one.
    CommandDone(Option<i32>),
    /// The command line of the command that is starting or finishing (`OSC 633 ; E`).
    CommandLine(String),
    /// `OSC 9;4` progress: 0 clears it, 1–4 show it (normal, error, busy, paused).
    Progress(u8),
    /// `OSC 7501` program state, e.g. `working` or `done`, with the program's
    /// name, what it waits for (`permission`, `question`, `auth`) when
    /// `blocked`, and any optional detail message (`msg=`).
    Status { state: String, app: Option<String>, kind: Option<String>, message: Option<String> },
    /// `OSC 7501 ; ?`: a program probing whether the terminal supports OSC 7501.
    StatusQuery,
    /// A program asked for a desktop notification.
    Notify { title: Option<String>, body: String },
    /// The shell's working directory.
    Cwd(Cwd),
    /// The main screen was cleared, or the terminal reset.
    Cleared,
    /// A program set a user variable of the terminal.
    UserVar { name: String, value: String },
}

/// Longest OSC payload kept; longer ones (e.g. huge OSC 52 copies) are skipped.
const MAX_OSC: usize = 4096;
/// Longest CSI parameter list kept; the ones of interest are a few bytes.
const MAX_CSI: usize = 32;

/// Reply to `OSC 7501 ; ?` telling programs which states and blocked kinds
/// this terminal understands.
pub(crate) const STATUS_QUERY_REPLY: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Escape,
    Csi,
    Osc,
    /// ESC inside an OSC: `\` ends it, anything else aborts it.
    OscEscape,
}

/// Incremental scanner; sequences may be split across reads.
#[derive(Debug, Default)]
pub(crate) struct OscScanner {
    state: State,
    buf: Vec<u8>,
    overflow: bool,
    /// Parameters of the CSI sequence being read.
    csi: Vec<u8>,
    /// A full-screen program switched to the alternate screen, whose clears
    /// leave the main screen alone.
    alt_screen: bool,
    /// Kitty notification being assembled from chunks (`d=0`).
    kitty: Option<(Option<String>, String)>,
    /// The output is of a terminal on another computer, whose name isn't
    /// this one's: any name an `OSC 7` URL gives is taken for that computer.
    remote: bool,
}

impl OscScanner {
    /// `remote`: for a terminal on another computer.
    pub fn new(remote: bool) -> Self {
        Self { remote, ..Self::default() }
    }

    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Signal>) {
        for &b in bytes {
            match self.state {
                State::Ground => {
                    if b == 0x1b {
                        self.state = State::Escape;
                    }
                }
                State::Escape => self.escape(b, out),
                State::Csi => match b {
                    0x20..=0x3f => {
                        if self.csi.len() < MAX_CSI {
                            self.csi.push(b);
                        }
                    }
                    0x40..=0x7e => {
                        self.csi_final(b, out);
                        self.state = State::Ground;
                    }
                    0x1b => self.state = State::Escape,
                    0x18 | 0x1a => self.state = State::Ground,
                    // Other control characters run without ending the sequence.
                    _ => {}
                },
                State::Osc => match b {
                    0x07 => {
                        self.dispatch(out);
                        self.state = State::Ground;
                    }
                    0x1b => self.state = State::OscEscape,
                    // CAN and SUB cancel the sequence.
                    0x18 | 0x1a => self.state = State::Ground,
                    _ if self.buf.len() < MAX_OSC => self.buf.push(b),
                    _ => self.overflow = true,
                },
                State::OscEscape => {
                    if b == b'\\' {
                        self.dispatch(out);
                        self.state = State::Ground;
                    } else {
                        self.escape(b, out);
                    }
                }
            }
        }
    }

    fn escape(&mut self, b: u8, out: &mut Vec<Signal>) {
        self.state = match b {
            b']' => {
                self.buf.clear();
                self.overflow = false;
                State::Osc
            }
            b'[' => {
                self.csi.clear();
                State::Csi
            }
            b'c' => {
                // RIS: a full reset, which also leaves the alternate screen.
                self.alt_screen = false;
                out.push(Signal::Cleared);
                State::Ground
            }
            0x1b => State::Escape,
            _ => State::Ground,
        };
    }

    fn csi_final(&mut self, b: u8, out: &mut Vec<Signal>) {
        let params = self.csi.as_slice();
        match b {
            // ED 2 (the screen) and ED 3 (the scrollback); ED 0 and 1 clear a part only.
            b'J' if (params == b"2" || params == b"3") && !self.alt_screen => out.push(Signal::Cleared),
            // Private modes 47, 1047 and 1049 switch to and from the alternate screen.
            b'h' | b'l'
                if params.strip_prefix(b"?").is_some_and(|modes| {
                    modes.split(|c| *c == b';').any(|m| matches!(m, b"47" | b"1047" | b"1049"))
                }) =>
            {
                self.alt_screen = b == b'h';
            }
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<Signal>) {
        if self.overflow {
            return;
        }
        let buf = std::mem::take(&mut self.buf);
        let text = String::from_utf8_lossy(&buf);
        let (code, rest) = text.split_once(';').unwrap_or((&text, ""));
        match code {
            "133" | "633" => {
                let (kind, args) = rest.split_once(';').unwrap_or((rest, ""));
                match kind {
                    "C" => out.push(Signal::CommandStart),
                    "D" => out.push(Signal::CommandDone(args.split(';').next().and_then(|c| c.trim().parse().ok()))),
                    "E" if code == "633" => {
                        let line = unescape(args.split(';').next().unwrap_or_default());
                        out.push(Signal::CommandLine(clean(&line)));
                    }
                    "P" if code == "633" => {
                        if let Some(dir) = args.strip_prefix("Cwd=").and_then(|d| cwd(&unescape(d))) {
                            out.push(Signal::Cwd(dir));
                        }
                    }
                    _ => {}
                }
            }
            "7" => {
                if let Some((host, path)) = split_file_url(rest) {
                    let at = if self.remote || is_this_computer(host) { cwd(&path) } else { Some(Cwd::Elsewhere) };
                    out.extend(at.map(Signal::Cwd));
                }
            }
            "9" => {
                let (sub, args) = rest.split_once(';').unwrap_or((rest, ""));
                if sub == "4" {
                    let state = args.split(';').next().and_then(|s| s.trim().parse::<u8>().ok()).unwrap_or(0);
                    out.push(Signal::Progress(state.min(4)));
                } else if sub == "9" {
                    let dir = args.trim();
                    let dir = dir.strip_prefix('"').and_then(|d| d.strip_suffix('"')).unwrap_or(dir);
                    if let Some(dir) = cwd(dir) {
                        out.push(Signal::Cwd(dir));
                    }
                } else if !sub.is_empty() && sub.bytes().all(|b| b.is_ascii_digit()) {
                    // Other ConEmu commands, not notifications.
                } else if !rest.trim().is_empty() {
                    out.push(Signal::Notify { title: None, body: clean(rest) });
                }
            }
            "777" => {
                let mut parts = rest.splitn(3, ';');
                if parts.next() == Some("notify") {
                    let title = parts.next().map(clean).filter(|t| !t.is_empty());
                    let body = parts.next().map(clean).unwrap_or_default();
                    if title.is_some() || !body.is_empty() {
                        out.push(Signal::Notify { title, body });
                    }
                }
            }
            "99" => self.kitty(rest, out),
            "1337" => {
                if let Some((name, value)) = rest.strip_prefix("SetUserVar=").and_then(|var| var.split_once('='))
                    && let Some(value) = decode_base64_utf8(value.trim())
                {
                    out.push(Signal::UserVar { name: name.to_owned(), value });
                }
            }
            "7501" => {
                if rest.trim() == "?" {
                    out.push(Signal::StatusQuery);
                    return;
                }
                let (mut state, mut app, mut kind, mut msg) = (None, None, None, None);
                for kv in rest.split(':') {
                    match kv.split_once('=') {
                        Some(("state", v)) => state = Some(v.trim().to_owned()),
                        Some(("app", v)) => app = Some(v.trim().to_owned()),
                        Some(("kind", v)) => kind = Some(v.trim().to_owned()),
                        Some(("msg", v)) => {
                            msg = decode_base64_utf8(v.trim()).map(|s| clean(&s)).filter(|s| !s.is_empty());
                        }
                        _ => {}
                    }
                }
                if let Some(state) = state.filter(|s| !s.is_empty()) {
                    out.push(Signal::Status { state, app, kind, message: msg });
                }
            }
            _ => {}
        }
    }

    /// Kitty's protocol: `99 ; key=value:key=value ; payload`. The payload is
    /// the title unless `p=body`; `d=0` means more chunks follow.
    fn kitty(&mut self, rest: &str, out: &mut Vec<Signal>) {
        let (meta, payload) = rest.split_once(';').unwrap_or((rest, ""));
        let mut done = true;
        let mut part = "title";
        let mut base64 = false;
        for kv in meta.split(':') {
            match kv.split_once('=') {
                Some(("d", v)) => done = v != "0",
                Some(("p", v)) => part = v,
                Some(("e", v)) => base64 = v == "1",
                _ => {}
            }
        }
        if base64 || !matches!(part, "title" | "body") {
            // Queries, icons and the like; and encoded text is rare enough to skip.
            if done {
                self.kitty = None;
            }
            return;
        }
        let (title, body) = self.kitty.get_or_insert_with(Default::default);
        if part == "title" {
            title.get_or_insert_with(String::new).push_str(payload);
        } else {
            body.push_str(payload);
        }
        if done && let Some((title, body)) = self.kitty.take() {
            let title = title.map(|t| clean(&t)).filter(|t| !t.is_empty());
            let body = clean(&body);
            if title.is_some() || !body.is_empty() {
                out.push(Signal::Notify { title, body });
            }
        }
    }
}

/// Undoes VS Code's escaping of command lines: `\\` for a backslash and
/// `\xHH` for `;` and control characters.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            if b.get(i + 1) == Some(&b'\\') {
                out.push(b'\\');
                i += 2;
                continue;
            }
            if b.get(i + 1) == Some(&b'x')
                && let Some(v) = s.get(i + 2..i + 4).and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The host and the path of an `OSC 7` URL: `file://<host>/<path>` (or
/// kitty's `kitty-shell-cwd://`), the path percent-decoded.
fn split_file_url(url: &str) -> Option<(&str, String)> {
    let rest = url.strip_prefix("file://").or_else(|| url.strip_prefix("kitty-shell-cwd://"))?;
    let (host, path) = rest.split_at(rest.find('/')?);
    let b = path.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = path.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    Some((host, String::from_utf8_lossy(&out).into_owned()))
}

/// Whether the host of an `OSC 7` URL is this computer: after `ssh`, the
/// shell of another one reports its directories.
fn is_this_computer(host: &str) -> bool {
    // On Windows the path tells: those of other systems aren't on a drive,
    // and WSL, whose can be (`/mnt/c`), may go by a name of its own.
    if cfg!(windows) || host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // Asked each time: it can change (macOS takes one from the network).
    match sysinfo::System::host_name() {
        Ok(own) => same_host(&own, host),
        Err(_) => true,
    }
}

/// Whether two names are one host's, which some shells give with its domain
/// and others without.
fn same_host(a: &str, b: &str) -> bool {
    let name = |h: &str| h.split('.').next().unwrap_or_default().to_lowercase();
    name(a) == name(b)
}

/// Where a reported directory is. `None` for what isn't an absolute path on
/// any system.
fn cwd(reported: &str) -> Option<Cwd> {
    if reported.chars().any(char::is_control) {
        return None;
    }
    let path = PathBuf::from(if cfg!(windows) { windows_path(reported) } else { reported.to_owned() });
    if path.is_absolute() {
        return Some(Cwd::Dir(path));
    }
    let drive = matches!(reported.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    (drive || reported.starts_with(['/', '\\'])).then_some(Cwd::Elsewhere)
}

/// A directory as Windows names it. Shells that know only Unix-style paths
/// report drives as `/c/...` (Git Bash, MSYS2), `/cygdrive/c/...` (Cygwin) or
/// `/mnt/c/...` (WSL), and `file://` URLs give `/C:/...`.
fn windows_path(path: &str) -> String {
    let drive = |rest: &str| -> Option<String> {
        let mut chars = rest.chars();
        let letter = chars.next().filter(char::is_ascii_alphabetic)?;
        let tail = chars.as_str();
        let tail = match tail.strip_prefix(':') {
            Some(t) => t,
            None => tail,
        };
        (tail.is_empty() || tail.starts_with('/')).then(|| format!("{}:{}", letter.to_ascii_uppercase(), tail))
    };
    let converted = path
        .strip_prefix("/cygdrive/")
        .or_else(|| path.strip_prefix("/mnt/"))
        .or_else(|| path.strip_prefix('/'))
        .and_then(drive)
        .unwrap_or_else(|| path.to_owned());
    let converted = converted.replace('/', "\\");
    // `C:` alone is the current directory on drive C, not its root.
    if converted.len() == 2 && converted.ends_with(':') { converted + "\\" } else { converted }
}

/// Turns a `file://` URL into an absolute path of this system.
pub(crate) fn file_url_to_path(url: &str) -> Option<PathBuf> {
    split_file_url(url).and_then(|(_, path)| cwd(&path)).and_then(Cwd::dir)
}

/// Decodes standard (or URL-safe, padded or unpadded) base64 into UTF-8.
fn decode_base64_utf8(s: &str) -> Option<String> {
    let mut buf = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u8;
    for b in s.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            buf.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    String::from_utf8(buf).ok()
}

/// Notification text without control characters, trimmed and kept short.
fn clean(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    let s = s.trim();
    match s.char_indices().nth(300) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(chunks: &[&[u8]]) -> Vec<Signal> {
        let mut s = OscScanner::default();
        let mut out = Vec::new();
        for c in chunks {
            s.feed(c, &mut out);
        }
        out
    }

    #[test]
    fn command_status() {
        assert_eq!(scan(&[b"\x1b]133;D;1\x07"]), vec![Signal::CommandDone(Some(1))]);
        assert_eq!(scan(&[b"\x1b]133;D;0\x1b\\"]), vec![Signal::CommandDone(Some(0))]);
        assert_eq!(scan(&[b"\x1b]133;D\x07"]), vec![Signal::CommandDone(None)]);
        assert_eq!(scan(&[b"\x1b]633;D;127\x07"]), vec![Signal::CommandDone(Some(127))]);
        assert_eq!(scan(&[b"\x1b]133;A\x07\x1b]133;C\x07"]), vec![Signal::CommandStart]);
        assert_eq!(scan(&[b"\x1b]633;C\x07"]), vec![Signal::CommandStart]);
        assert_eq!(scan(&[b"\x1b]633;E;echo a\\x3bb \\\\ c\x07"]), vec![Signal::CommandLine(r"echo a;b \ c".into())]);
    }

    #[test]
    fn split_across_reads() {
        assert_eq!(scan(&[b"out\x1b", b"]13", b"3;D;", b"2\x1b", b"\\more"]), vec![Signal::CommandDone(Some(2))]);
    }

    #[test]
    fn progress_and_notifications() {
        assert_eq!(scan(&[b"\x1b]9;4;3;0\x07\x1b]9;4;0\x07"]), vec![Signal::Progress(3), Signal::Progress(0)]);
        assert_eq!(
            scan(&[b"\x1b]9;Agent turn complete\x07"]),
            vec![Signal::Notify { title: None, body: "Agent turn complete".into() }]
        );
        assert!(scan(&[b"\x1b]9;9;C:\\Users\x07"]).iter().all(|s| matches!(s, Signal::Cwd(_))), "ConEmu cwd report");
        assert_eq!(
            scan(&[b"\x1b]777;notify;Codex;Done; all good\x1b\\"]),
            vec![Signal::Notify { title: Some("Codex".into()), body: "Done; all good".into() }]
        );
        assert_eq!(
            scan(&[b"\x1b]99;i=1:d=0;Grok\x1b\\\x1b]99;i=1:p=body;Turn finished\x1b\\"]),
            vec![Signal::Notify { title: Some("Grok".into()), body: "Turn finished".into() }]
        );
    }

    #[test]
    fn program_status() {
        // What Codex writes.
        assert_eq!(
            scan(&[b"\x1b]7501;state=working:app=codex\x1b\\"]),
            vec![Signal::Status { state: "working".into(), app: Some("codex".into()), kind: None, message: None }]
        );
        assert_eq!(
            scan(&[b"\x1b]7501;state=blocked:app=codex:kind=permission\x1b\\\x1b]7501;state=clear\x1b\\"]),
            vec![
                Signal::Status {
                    state: "blocked".into(),
                    app: Some("codex".into()),
                    kind: Some("permission".into()),
                    message: None,
                },
                Signal::Status { state: "clear".into(), app: None, kind: None, message: None },
            ]
        );
        // Capability probe and Antigravity status with a base64 message.
        assert_eq!(scan(&[b"\x1b]7501;?\x07"]), vec![Signal::StatusQuery]);
        assert_eq!(
            scan(&[b"\x1b]7501;state=blocked:app=agy:kind=permission:msg=UnVuIHRlc3RzPw==\x1b\\"]),
            vec![Signal::Status {
                state: "blocked".into(),
                app: Some("agy".into()),
                kind: Some("permission".into()),
                message: Some("Run tests?".into()),
            }]
        );
        // Live Antigravity (`agy`) sequences: BEL-terminated with `app=antigravity`.
        assert_eq!(
            scan(&[
                b"\x1b]7501;state=working:app=antigravity\x07\x1b]7501;state=blocked:kind=auth:app=antigravity:msg=U2lnbiBpbiByZXF1aXJlZA==\x07"
            ]),
            vec![
                Signal::Status {
                    state: "working".into(),
                    app: Some("antigravity".into()),
                    kind: None,
                    message: None,
                },
                Signal::Status {
                    state: "blocked".into(),
                    app: Some("antigravity".into()),
                    kind: Some("auth".into()),
                    message: Some("Sign in required".into()),
                },
            ]
        );
        // Vibe, as its program_status.rs encodes it: the blocked kind inside
        // the state field before `app=vibe`, and a base64 message on errors.
        assert_eq!(
            scan(&[
                b"\x1b]7501;state=blocked:kind=question:app=vibe\x1b\\\x1b]7501;state=error:app=vibe:msg=U2hlbGwgY29tbWFuZCBmYWlsZWQ=\x1b\\"
            ]),
            vec![
                Signal::Status {
                    state: "blocked".into(),
                    app: Some("vibe".into()),
                    kind: Some("question".into()),
                    message: None,
                },
                Signal::Status {
                    state: "error".into(),
                    app: Some("vibe".into()),
                    kind: None,
                    message: Some("Shell command failed".into()),
                },
            ]
        );
    }

    #[test]
    fn user_variables() {
        // What Neovim writes with Terminal Rooster's setup, and iTerm2's own form.
        assert_eq!(
            scan(&[b"\x1b]1337;SetUserVar=terminalrooster_usages=Mw==\x1b\\"]),
            vec![Signal::UserVar { name: "terminalrooster_usages".into(), value: "3".into() }]
        );
        assert_eq!(
            scan(&[b"\x1b]1337;SetUserVar=who=aGk=\x07"]),
            vec![Signal::UserVar { name: "who".into(), value: "hi".into() }]
        );
        // Other iTerm2 commands, and a value that isn't base64.
        assert!(scan(&[b"\x1b]1337;CurrentDir=/tmp\x07\x1b]1337;SetUserVar=who=h!\x07"]).is_empty());
    }

    #[test]
    fn titles_and_aborted_sequences_are_ignored() {
        assert!(scan(&[b"\x1b]0;\xe2\x9c\xb3 Claude Code\x07"]).is_empty());
        // ESC aborts the first OSC; the second one still counts.
        assert_eq!(scan(&[b"\x1b]133;D;1\x1b[0m\x1b]133;D;3\x07"]), vec![Signal::CommandDone(Some(3))]);
        let mut big = b"\x1b]52;c;".to_vec();
        big.extend(std::iter::repeat_n(b'A', MAX_OSC * 2));
        big.extend(b"\x07\x1b]133;D;4\x07");
        assert_eq!(scan(&[&big]), vec![Signal::CommandDone(Some(4))]);
    }

    /// The directories reported; `-` for one without a path here.
    fn cwds(chunks: &[&[u8]]) -> Vec<String> {
        shown(scan(chunks))
    }

    fn shown(signals: Vec<Signal>) -> Vec<String> {
        signals
            .into_iter()
            .map(|s| match s {
                Signal::Cwd(Cwd::Dir(d)) => d.display().to_string(),
                Signal::Cwd(Cwd::Elsewhere) => "-".to_owned(),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn working_directory_reports() {
        assert_eq!(cwds(&[b"\x1b]7;file:///home/me/my%20dir\x07"]), ["/home/me/my dir"]);
        assert_eq!(cwds(&[b"\x1b]7;kitty-shell-cwd://localhost/srv\x1b\\"]), ["/srv"]);
        let own = sysinfo::System::host_name().unwrap();
        assert_eq!(cwds(&[format!("\x1b]7;file://{own}/srv\x07").as_bytes()]), ["/srv"]);
        assert_eq!(cwds(&[b"\x1b]633;P;Cwd=/home/me/a\\x3bb\x07"]), ["/home/me/a;b"]);
        assert_eq!(cwds(&[b"\x1b]9;9;\"/opt/x\"\x07"]), ["/opt/x"]);
        // Not absolute, not a file URL, or another VS Code property.
        assert!(cwds(&[b"\x1b]7;relative\x07\x1b]7;http://x/y\x07\x1b]633;P;IsWindows=False\x07"]).is_empty());
        // Another computer's: logged in to with ssh, or a Windows one's.
        let other = b"\x1b]7;file://not-this-computer/home/me\x07";
        assert_eq!(cwds(&[other]), ["-"]);
        assert_eq!(cwds(&[b"\x1b]9;9;C:\\Users\x07"]), ["-"]);
        // A remote terminal's shell names its own computer.
        let mut remote = OscScanner::new(true);
        let mut out = Vec::new();
        remote.feed(other, &mut out);
        assert_eq!(shown(out), ["/home/me"]);
    }

    #[cfg(windows)]
    #[test]
    fn working_directory_reports() {
        assert_eq!(cwds(&[b"\x1b]9;9;\"C:\\Users\\me\"\x07"]), [r"C:\Users\me"]);
        assert_eq!(cwds(&[b"\x1b]633;P;Cwd=D:/projects/a\\x3bb\x07"]), [r"D:\projects\a;b"]);
        assert_eq!(cwds(&[b"\x1b]7;file://box/C:/Program%20Files\x07"]), [r"C:\Program Files"]);
        assert_eq!(cwds(&[b"\x1b]7;file://box/d/projects\x07"]), [r"D:\projects"]);
        // A path inside MSYS2 or WSL that has no Windows name.
        assert_eq!(cwds(&[b"\x1b]7;file://box/home/me\x07"]), ["-"]);
        assert!(cwds(&[b"\x1b]7;relative\x07\x1b]9;9;~\x07"]).is_empty());
    }

    #[test]
    fn hosts_are_one_with_and_without_a_domain() {
        assert!(same_host("Box.local", "box") && same_host("box", "box.example.com"));
        assert!(!same_host("box", "box2") && !same_host("box", "droplet.box"));
    }

    #[test]
    fn a_helpers_directory_counts_only_with_a_path_here() {
        let (here, there) = if cfg!(windows) { (r"C:\Users", "/home/me") } else { ("/home/me", r"C:\Users") };
        assert_eq!(Cwd::Dir(here.into()).dir(), Some(here.into()));
        assert_eq!(Cwd::Dir(there.into()).dir(), None);
        assert_eq!(Cwd::Elsewhere.dir(), None);
    }

    #[test]
    fn unix_style_paths_become_windows_paths() {
        assert_eq!(windows_path("/c/Users/me"), r"C:\Users\me");
        assert_eq!(windows_path("/cygdrive/d/x"), r"D:\x");
        assert_eq!(windows_path("/mnt/e/src"), r"E:\src");
        assert_eq!(windows_path("/C:/Windows"), r"C:\Windows");
        assert_eq!(windows_path("C:/projects/app"), r"C:\projects\app");
        assert_eq!(windows_path("/d"), r"D:\");
        assert_eq!(windows_path(r"\\server\share"), r"\\server\share");
        // Not a drive: left alone (and not absolute on Windows).
        assert_eq!(windows_path("/home/me"), r"\home\me");
        assert_eq!(windows_path("/mnt/wsl"), r"\mnt\wsl");
    }

    #[test]
    fn screen_clears() {
        assert_eq!(scan(&[b"a\x1b[2J", b"\x1b[3J\x1bc"]), [Signal::Cleared, Signal::Cleared, Signal::Cleared]);
        assert_eq!(scan(&[b"\x1b[", b"2", b"J"]), [Signal::Cleared]);
        // Partial clears, other sequences, and selective erase.
        assert!(scan(&[b"\x1b[J\x1b[1J\x1b[2K\x1b[?2J\x1b[2;3H\x1b[32m"]).is_empty());
        // A full-screen program clearing the alternate screen.
        assert!(scan(&[b"\x1b[?1049h\x1b[2J\x1b[H\x1b[?1049l"]).is_empty());
        assert_eq!(scan(&[b"\x1b[?1049h\x1b[2J\x1b[?1049l\x1b[2J"]), [Signal::Cleared]);
        assert_eq!(scan(&[b"\x1b[?1;1049h\x1bc\x1b[2J"]), [Signal::Cleared, Signal::Cleared]);
        // An OSC right after a CSI still counts.
        assert_eq!(scan(&[b"\x1b[2J\x1b]133;D;0\x07"]), [Signal::Cleared, Signal::CommandDone(Some(0))]);
    }
}
