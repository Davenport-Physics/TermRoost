//! Installing a coding agent that is missing, with its maker's own install
//! script, typed into the terminal the agent was to start in: what the
//! script prints, and anything it asks, shows there. Once it is done, the
//! agent starts in the same line.
//!
//! The scripts install into the user's home and need no administrator
//! rights. They add their folder to PATH for shells started later, which
//! shells already running don't see (nor Terminal Rooster itself, on
//! Windows), so every terminal gets the folders added: see
//! [`path_with_install_dirs`].

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use super::AgentKind;
use crate::session::shell::ShellCommand;

/// The command language of a terminal's shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Syntax {
    /// bash, zsh and other POSIX shells.
    Posix,
    PowerShell,
    Cmd,
}

/// A shell an agent can be installed from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstallShell {
    pub syntax: Syntax,
    /// Whether it runs Windows programs (Git Bash does), so the agent's
    /// Windows installer is the one to run.
    pub windows: bool,
}

impl InstallShell {
    /// A POSIX shell on a system that isn't Windows: a remote host's.
    pub const POSIX: InstallShell = InstallShell { syntax: Syntax::Posix, windows: false };

    /// The shell `shell` starts, if agents can be installed from it. Not from
    /// WSL or MSYS2, whose programs come from a PATH of their own that
    /// Terminal Rooster can't look in, nor from shells whose language it
    /// doesn't know (fish, Nushell).
    pub fn of(shell: &ShellCommand) -> Option<InstallShell> {
        let system_root = std::env::var_os("SystemRoot").map(PathBuf::from);
        of_shell(&shell.program, cfg!(windows), system_root.as_deref())
    }

    /// [`InstallShell::of`] for the shell `program` starts on another
    /// computer, which runs Windows: a remote host. Windows is taken to be
    /// in `C:\Windows` there.
    pub fn of_windows_host(program: &str) -> Option<InstallShell> {
        of_shell(program, true, Some(Path::new(r"C:\Windows")))
    }
}

fn of_shell(program: &str, windows: bool, system_root: Option<&Path>) -> Option<InstallShell> {
    let program = program.trim_matches('"');
    let name = program.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let syntax = match name {
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "mksh" | "ash" => Syntax::Posix,
        "pwsh" | "powershell" => Syntax::PowerShell,
        "cmd" if windows => Syntax::Cmd,
        _ => return None,
    };
    // Windows' own bash.exe, which a `bash` without a folder also starts, runs WSL.
    if windows && syntax == Syntax::Posix {
        let lower = |p: &Path| p.to_string_lossy().to_ascii_lowercase();
        let in_windows = system_root.is_some_and(|root| lower(Path::new(program)).starts_with(&lower(root)));
        if !is_absolute(program, windows) || in_windows {
            return None;
        }
    }
    Some(InstallShell { syntax, windows })
}

/// `Path::is_absolute` for the platform the path is for.
fn is_absolute(path: &str, windows: bool) -> bool {
    if windows {
        let b = path.as_bytes();
        path.starts_with(r"\\") || (b.len() > 2 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
    } else {
        path.starts_with('/')
    }
}

impl AgentKind {
    /// The maker's install scripts: for Linux and macOS, and for Windows.
    /// `None` for a platform the maker documents no script for.
    fn install_scripts(self) -> (Option<&'static str>, Option<&'static str>) {
        match self {
            AgentKind::Claude => (Some("https://claude.ai/install.sh"), Some("https://claude.ai/install.ps1")),
            AgentKind::Codex => {
                (Some("https://chatgpt.com/codex/install.sh"), Some("https://chatgpt.com/codex/install.ps1"))
            }
            AgentKind::Grok => (Some("https://x.ai/cli/install.sh"), Some("https://x.ai/cli/install.ps1")),
            AgentKind::Antigravity => {
                (Some("https://antigravity.google/cli/install.sh"), Some("https://antigravity.google/cli/install.ps1"))
            }
            // Mistral Vibe's script installs uv too when it is missing; on
            // Windows Mistral documents a uv install instead of a script.
            AgentKind::Vibe => (Some("https://mistral.ai/vibe/install.sh"), None),
        }
    }

    /// The folder the agent's install script puts it in (unless told otherwise).
    /// `local_app_data` is Windows' `%LOCALAPPDATA%`.
    fn install_dir(self, windows: bool, home: &Path, local_app_data: Option<&Path>) -> Option<PathBuf> {
        Some(match (self, windows) {
            (AgentKind::Grok, _) => home.join(".grok").join("bin"),
            (AgentKind::Claude, _) | (_, false) => home.join(".local").join("bin"),
            // uv puts the tools it installs in `~/.local/bin` on Windows too.
            (AgentKind::Vibe, true) => home.join(".local").join("bin"),
            (AgentKind::Codex, true) => local_app_data?.join(r"Programs\OpenAI\Codex\bin"),
            (AgentKind::Antigravity, true) => local_app_data?.join(r"agy\bin"),
        })
    }
}

/// The command that installs `kind`, as its maker documents it. On Windows
/// the script runs in a PowerShell of its own, from any shell: an `exit` in
/// it then ends that PowerShell and not the terminal's shell.
pub fn install_command(kind: AgentKind, windows: bool) -> String {
    let (sh, ps1) = kind.install_scripts();
    if windows {
        match ps1 {
            Some(ps1) => format!(r#"powershell -NoProfile -ExecutionPolicy Bypass -Command "irm {ps1} | iex""#),
            // No Windows script (Mistral Vibe): the maker's package-manager
            // command, which needs that manager (uv) already on PATH.
            None => "uv tool install --python 3.14 mistral-vibe".into(),
        }
    } else {
        let sh = sh.expect("every agent has a Unix install script");
        // Codex documents its script for sh, the others for bash.
        let runner = if kind == AgentKind::Codex { "sh" } else { "bash" };
        format!("curl -fsSL {sh} | {runner}")
    }
}

/// The line to type into `shell`: installs `kind` unless the shell finds it
/// already, then runs `launch`, unless installing failed.
pub fn install_line(kind: AgentKind, shell: InstallShell, launch: &str) -> String {
    guarded(shell.syntax, kind.as_str(), &install_command(kind, shell.windows), launch)
}

fn guarded(syntax: Syntax, program: &str, install: &str, launch: &str) -> String {
    match syntax {
        Syntax::Posix => format!("command -v {program} >/dev/null 2>&1 || {install} && {launch}"),
        // cmd reads `a || b && c` as `a || (b && c)`.
        Syntax::Cmd => format!("(where /q {program} || {install}) && {launch}"),
        // `return` leaves the script block, so a failed install doesn't start the agent.
        // A command that doesn't exist raises CommandNotFoundException without setting
        // $LASTEXITCODE, so $? must be checked too, or the launch runs anyway.
        Syntax::PowerShell => format!(
            "& {{ if (-not (Get-Command {program} -ErrorAction Ignore)) {{ {install}; if (-not $? -or $LASTEXITCODE) {{ return }} }}; \
             {launch} }}"
        ),
    }
}

/// The folders the agents' install scripts put them in, on this machine.
pub fn install_dirs() -> Vec<PathBuf> {
    let Some(dirs) = directories::BaseDirs::new() else { return Vec::new() };
    let local = cfg!(windows).then(|| dirs.data_local_dir());
    dirs_for(cfg!(windows), dirs.home_dir(), local)
}

fn dirs_for(windows: bool, home: &Path, local_app_data: Option<&Path>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for kind in AgentKind::ALL {
        if let Some(dir) = kind.install_dir(windows, home, local_app_data)
            && !out.contains(&dir)
        {
            out.push(dir);
        }
    }
    out
}

/// Where Homebrew puts programs, on Apple's processors and Intel's. A
/// terminal's shell has them on its `PATH`; what SSH or the desktop starts
/// doesn't.
const HOMEBREW: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// Whether `kind` is installed: on `path` (a `PATH` value), in the folder
/// its install script uses, or on a Mac in Homebrew's.
pub fn is_installed(kind: AgentKind, path: &OsStr) -> bool {
    let Some(dirs) = directories::BaseDirs::new() else { return true };
    let local = cfg!(windows).then(|| dirs.data_local_dir());
    let own = kind.install_dir(cfg!(windows), dirs.home_dir(), local);
    let brew = HOMEBREW.iter().map(PathBuf::from).filter(|_| cfg!(target_os = "macos"));
    let others: Vec<PathBuf> = own.into_iter().chain(brew).collect();
    found(kind.as_str(), path, &others, cfg!(windows))
}

fn found(program: &str, path: &OsStr, others: &[PathBuf], windows: bool) -> bool {
    // npm installs a `.cmd` and a `.ps1` on Windows, which run in the shells as well.
    let names: Vec<String> = if windows {
        ["exe", "cmd", "bat", "com", "ps1"].iter().map(|ext| format!("{program}.{ext}")).collect()
    } else {
        vec![program.to_owned()]
    };
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .chain(others.iter().cloned())
        .any(|d| names.iter().any(|n| d.join(n).is_file()))
}

/// `path` (a `PATH` value) with `dirs` added at the end, the ones it doesn't
/// have yet; `None` when it has them all. Added last, so an agent installed
/// some other way still comes first.
pub fn path_with_install_dirs(path: &OsStr, dirs: &[PathBuf]) -> Option<OsString> {
    let key = |p: &Path| {
        let s = p.to_string_lossy();
        let s = s.trim_end_matches(['/', '\\']);
        if cfg!(windows) { s.to_ascii_lowercase() } else { s.to_owned() }
    };
    let have: Vec<PathBuf> = std::env::split_paths(path).collect();
    let mut missing: Vec<&PathBuf> = Vec::new();
    for d in dirs {
        if !have.iter().chain(missing.iter().copied()).any(|h| key(h) == key(d)) {
            missing.push(d);
        }
    }
    if missing.is_empty() {
        return None;
    }
    std::env::join_paths(have.iter().filter(|p| !p.as_os_str().is_empty()).chain(missing)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shells_agents_install_from() {
        let root = Some(Path::new(r"C:\WINDOWS"));
        let win = |p: &str| of_shell(p, true, root);
        let unix = |p: &str| of_shell(p, false, None);
        let ok = |syntax, windows| Some(InstallShell { syntax, windows });

        assert_eq!(win("powershell.exe"), ok(Syntax::PowerShell, true));
        assert_eq!(win("pwsh"), ok(Syntax::PowerShell, true));
        assert_eq!(win(r"C:\WINDOWS\system32\cmd.exe"), ok(Syntax::Cmd, true));
        assert_eq!(win(r#""C:\Program Files\Git\bin\bash.exe""#), ok(Syntax::Posix, true));
        assert_eq!(win(r"C:\Users\me\AppData\Local\terminalrooster\data\bash\bin\bash.exe"), ok(Syntax::Posix, true));
        // WSL, and MSYS2 with its own PATH.
        assert_eq!(win("wsl.exe"), None);
        assert_eq!(win("bash"), None, "a bare bash is Windows' own, which runs WSL");
        assert_eq!(win(r"C:\Windows\System32\bash.exe"), None);
        assert_eq!(win(r"C:\msys64\msys2_shell.cmd"), None);
        assert_eq!(win("nu"), None);

        assert_eq!(unix("/bin/bash"), ok(Syntax::Posix, false));
        assert_eq!(unix("/usr/bin/zsh"), ok(Syntax::Posix, false));
        assert_eq!(unix("bash"), ok(Syntax::Posix, false));
        assert_eq!(unix("/usr/bin/pwsh"), ok(Syntax::PowerShell, false));
        assert_eq!(unix("/usr/bin/fish"), None);
        assert_eq!(unix("cmd"), None);
    }

    #[test]
    fn install_commands_and_lines() {
        assert_eq!(install_command(AgentKind::Claude, false), "curl -fsSL https://claude.ai/install.sh | bash");
        assert_eq!(install_command(AgentKind::Codex, false), "curl -fsSL https://chatgpt.com/codex/install.sh | sh");
        assert_eq!(
            install_command(AgentKind::Antigravity, true),
            r#"powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://antigravity.google/cli/install.ps1 | iex""#
        );
        // Vibe: its maker's script on Unix (which installs uv too), a uv
        // command on Windows, which has no script of its own.
        assert_eq!(install_command(AgentKind::Vibe, false), "curl -fsSL https://mistral.ai/vibe/install.sh | bash");
        assert_eq!(install_command(AgentKind::Vibe, true), "uv tool install --python 3.14 mistral-vibe");

        let shell = |syntax, windows| InstallShell { syntax, windows };
        assert_eq!(
            install_line(AgentKind::Grok, shell(Syntax::Posix, false), "grok --session-id 1"),
            "command -v grok >/dev/null 2>&1 || curl -fsSL https://x.ai/cli/install.sh | bash && grok --session-id 1"
        );
        assert_eq!(
            install_line(AgentKind::Vibe, shell(Syntax::Posix, false), "vibe --session-id 1"),
            "command -v vibe >/dev/null 2>&1 || curl -fsSL https://mistral.ai/vibe/install.sh | bash && vibe --session-id 1"
        );
        let ps = install_line(AgentKind::Codex, shell(Syntax::PowerShell, true), "codex --yolo");
        assert!(
            ps.starts_with("& { if (-not (Get-Command codex -ErrorAction Ignore)) { powershell -NoProfile"),
            "{ps}"
        );
        assert!(
            ps.ends_with("install.ps1 | iex\"; if (-not $? -or $LASTEXITCODE) { return } }; codex --yolo }"),
            "{ps}"
        );
        let cmd = install_line(AgentKind::Claude, shell(Syntax::Cmd, true), "claude");
        assert!(cmd.starts_with("(where /q claude || powershell -NoProfile"), "{cmd}");
        assert!(cmd.ends_with("install.ps1 | iex\") && claude"), "{cmd}");
        // Git Bash runs the Windows installer.
        let git_bash = install_line(AgentKind::Claude, shell(Syntax::Posix, true), "claude");
        assert!(git_bash.contains("|| powershell -NoProfile"), "{git_bash}");
    }

    /// Runs `line` in a shell of `syntax`; what it printed.
    /// Runs `line` in a shell of `syntax`, if there is one here; what it printed.
    fn run(syntax: Syntax, line: &str) -> Option<String> {
        use std::process::Command;
        let mut cmd = match syntax {
            Syntax::Posix => {
                #[cfg(windows)]
                let sh = crate::session::shell::git_for_windows()?.join(r"bin\bash.exe");
                #[cfg(not(windows))]
                let sh = PathBuf::from("sh");
                let mut c = Command::new(sh);
                c.args(["-c", line]);
                c
            }
            Syntax::PowerShell if cfg!(windows) => {
                let mut c = Command::new("powershell");
                c.args(["-NoProfile", "-NonInteractive", "-Command", line]);
                c
            }
            #[cfg(windows)]
            Syntax::Cmd => {
                use std::os::windows::process::CommandExt;
                let mut c = Command::new("cmd");
                c.raw_arg(format!("/c {line}"));
                c
            }
            _ => return None,
        };
        // As in a terminal: cargo's long PATH is too much for cmd.
        cmd.env("PATH", crate::terminal_path());
        let out = cmd.output().expect("shell runs");
        Some(String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"))
    }

    /// The lines do what they say in real shells: install only what is
    /// missing, and start nothing when installing failed.
    #[test]
    fn guarded_lines_run() {
        let present = if cfg!(windows) { "cmd" } else { "sh" };
        let missing = "terminalrooster-no-such-agent";
        for syntax in [Syntax::Posix, Syntax::PowerShell, Syntax::Cmd] {
            let fail = if syntax == Syntax::Posix { "false" } else { "cmd /c exit 3" };
            let line = |program, install| guarded(syntax, program, install, "echo LAUNCHED");
            let Some(out) = run(syntax, &line(missing, "echo INSTALLING")) else { continue };
            assert_eq!(out.split_whitespace().collect::<Vec<_>>(), ["INSTALLING", "LAUNCHED"], "{syntax:?}");
            let out = run(syntax, &line(present, "echo INSTALLING")).unwrap();
            assert_eq!(out.split_whitespace().collect::<Vec<_>>(), ["LAUNCHED"], "{syntax:?}");
            let out = run(syntax, &line(missing, fail)).unwrap();
            assert_eq!(out.trim(), "", "{syntax:?}: a failed install starts nothing");
            // An installer that doesn't exist at all: PowerShell raises
            // CommandNotFoundException without setting $LASTEXITCODE, which
            // the guard must catch all the same.
            let out = run(syntax, &line(missing, "terminalrooster-no-such-installer")).unwrap();
            assert_eq!(out.trim(), "", "{syntax:?}: a missing installer starts nothing");
        }
    }

    #[test]
    fn install_folders() {
        let home = Path::new("/home/me");
        assert_eq!(dirs_for(false, home, None), [home.join(".local/bin"), home.join(".grok/bin")]);
        // Vibe's own folder, not just what the deduplication leaves: uv puts
        // it in `~/.local/bin`, which Claude already adds to the list.
        assert_eq!(AgentKind::Vibe.install_dir(false, home, None), Some(home.join(".local").join("bin")));
        let (home, local) = (Path::new(r"C:\Users\me"), Path::new(r"C:\Users\me\AppData\Local"));
        assert_eq!(AgentKind::Vibe.install_dir(true, home, Some(local)), Some(home.join(".local").join("bin")));
        assert_eq!(
            dirs_for(true, home, Some(local)),
            [
                // Joined as the code joins them: only Windows reads `\` in
                // `.local\bin` as a separator.
                home.join(".local").join("bin"),
                local.join(r"Programs\OpenAI\Codex\bin"),
                home.join(".grok").join("bin"),
                local.join(r"agy\bin"),
            ]
        );
    }

    #[test]
    fn agents_are_found_on_the_path_or_in_their_folder() {
        let (on_path, own) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let exe = |dir: &Path, name: &str| std::fs::write(dir.join(name), "").unwrap();
        let path = std::env::join_paths([on_path.path()]).unwrap();
        let windows = cfg!(windows);
        assert!(!found("codex", &path, &[own.path().to_path_buf()], windows));
        exe(own.path(), if windows { "codex.exe" } else { "codex" });
        assert!(found("codex", &path, &[own.path().to_path_buf()], windows));
        assert!(!found("grok", &path, &[], windows));
        exe(on_path.path(), if windows { "grok.cmd" } else { "grok" });
        assert!(found("grok", &path, &[], windows), "npm's .cmd counts on Windows");
    }

    #[test]
    fn install_folders_join_the_path_once() {
        let (a, b) = (PathBuf::from(if cfg!(windows) { r"C:\a" } else { "/a" }), PathBuf::from("/b"));
        let path = std::env::join_paths([&a]).unwrap();
        let joined = path_with_install_dirs(&path, &[b.clone(), b.clone()]).unwrap();
        assert_eq!(std::env::split_paths(&joined).collect::<Vec<_>>(), [a.clone(), b.clone()]);
        assert_eq!(path_with_install_dirs(&joined, std::slice::from_ref(&b)), None);
        if cfg!(windows) {
            let path = std::env::join_paths([r"C:\Users\Me\.local\bin\"]).unwrap();
            assert_eq!(path_with_install_dirs(&path, &[PathBuf::from(r"c:\users\me\.local\bin")]), None);
        }
        assert_eq!(
            std::env::split_paths(&path_with_install_dirs(OsStr::new(""), std::slice::from_ref(&b)).unwrap())
                .collect::<Vec<_>>(),
            [b]
        );
    }
}
