//! The helpers this computer has to copy to SSH hosts, one per system and
//! processor, and building those it lacks.
//!
//! Packages bring theirs. Terminal Rooster built from its sources has the
//! one for its own system; the others are built with `cargo xtask remote`,
//! which the front end can run from here: with `--setup` it first installs
//! what that needs (zig, cargo-zigbuild and Rust's targets).

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

use super::bootstrap::{self, Binary, system_of};

/// The systems and processors there are helpers for, as
/// [`std::env::consts`] names them.
const SYSTEMS: [(&str, &str); 5] =
    [("linux", "x86_64"), ("linux", "aarch64"), ("macos", "x86_64"), ("macos", "aarch64"), ("windows", "x86_64")];

/// The helpers found here; `None`: not looked for yet.
static FOUND: Mutex<Option<Arc<Vec<Binary>>>> = Mutex::new(None);

/// The helpers this computer has, as they were found last.
pub(crate) fn found() -> Arc<Vec<Binary>> {
    let found = FOUND.lock().unwrap().clone();
    found.unwrap_or_else(look_again)
}

/// Looks for the helpers again: one may have been built since.
pub(crate) fn look_again() -> Arc<Vec<Binary>> {
    let found = Arc::new(bootstrap::find_binaries());
    for b in found.iter() {
        tracing::info!(binary = %b.path.display(), name = %b.name, os = %b.os, arch = %b.arch, "remote helper to copy");
    }
    if found.is_empty() {
        tracing::info!("no remote helper to copy to hosts");
    }
    *FOUND.lock().unwrap() = Some(found.clone());
    found
}

/// A kind of host, and whether there is a helper here for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Helper {
    /// As [`std::env::consts`] names them.
    pub os: &'static str,
    pub processor: &'static str,
    pub here: bool,
    /// Whether [`build`] makes it.
    pub can_build: bool,
}

/// Which hosts this computer has a helper for. Looks for them anew, reading
/// each: not for the GUI thread.
pub fn for_hosts() -> Vec<Helper> {
    let found = look_again();
    let sources = sources().is_some();
    let one = |(os, processor)| Helper {
        os,
        processor,
        here: found.iter().any(|b| b.os == os && b.arch == processor),
        can_build: sources && builds_for(os, processor),
    };
    SYSTEMS.into_iter().map(one).collect()
}

/// Whether [`build`] makes a helper for a host that says it is `system`
/// (see [`super::RemoteStatus::NoHelper`]).
pub fn can_build(system: &str) -> bool {
    let (os, arch) = system_of(system);
    builds_for(&os, &arch) && sources().is_some()
}

/// Whether `cargo xtask remote` here builds for `os` on `arch`. Windows' own
/// comes with the app's build; Linux has a compiler for its own, and needs
/// zig, which its packages don't all have, for the others.
fn builds_for(os: &str, arch: &str) -> bool {
    let own = (os, arch) == (std::env::consts::OS, std::env::consts::ARCH);
    let here = match std::env::consts::OS {
        "windows" => os != "windows",
        "linux" => own || has_zig(),
        _ => true,
    };
    SYSTEMS.contains(&(os, arch)) && here
}

/// Whether zig is on `PATH`.
fn has_zig() -> bool {
    // Asked as often as [`sources`].
    static ZIG: OnceLock<bool> = OnceLock::new();
    *ZIG.get_or_init(|| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path).any(|dir| dir.join(format!("zig{}", std::env::consts::EXE_SUFFIX)).is_file())
    })
}

/// Terminal Rooster's sources, if this program is in their target folder.
fn sources() -> Option<&'static Path> {
    // Asked with each frame of a window that offers to build from them.
    static SOURCES: OnceLock<Option<PathBuf>> = OnceLock::new();
    SOURCES.get_or_init(|| sources_above(&std::env::current_exe().ok()?)).as_deref()
}

fn sources_above(exe: &Path) -> Option<PathBuf> {
    exe.ancestors().skip(1).find(|dir| dir.join("xtask/src/main.rs").is_file()).map(Path::to_path_buf)
}

/// Says that there is no helper here for `host`, which is `system`.
pub(crate) fn none_for(host: &str, system: &str) -> String {
    let start = format!("{host} is {system}, and this computer has no Terminal Rooster helper for it");
    if can_build(system) {
        format!("{start} yet. `cargo xtask remote --setup` builds it.")
    } else {
        format!("{start}. Put a terminalrooster-remote built for it on PATH there.")
    }
}

/// Builds the helpers for other computers from this program's sources, after
/// installing what that needs. Takes minutes the first time. `line` gets
/// each line it says.
pub fn build(line: &dyn Fn(&str)) -> Result<(), String> {
    let sources = sources().ok_or("Terminal Rooster's sources aren't on this computer")?;
    let mut command = Command::new(cargo());
    command.args(["xtask", "remote", "--setup"]).current_dir(sources);
    run(command, line)?;
    let lacking = for_hosts().into_iter().find(|h| !h.here && h.can_build);
    match lacking {
        // Built, and left out for the version it speaks.
        Some(_) => Err("The helpers were built from newer sources than this Terminal Rooster. Build and start \
                        it again too."
            .into()),
        None => Ok(()),
    }
}

/// `cargo`, which a program started from a desktop may not have on its `PATH`.
fn cargo() -> PathBuf {
    let name = format!("cargo{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH").unwrap_or_default();
    if std::env::split_paths(&path).any(|dir| dir.join(&name).is_file()) {
        return name.into();
    }
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let home = home.or_else(|| directories::BaseDirs::new().map(|d| d.home_dir().join(".cargo")));
    home.map(|home| home.join("bin").join(&name)).filter(|cargo| cargo.is_file()).unwrap_or(name.into())
}

/// Runs `command` to its end, handing `line` what it writes. Fails with what
/// it said was wrong.
fn run(mut command: Command, line: &dyn Fn(&str)) -> Result<(), String> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    bootstrap::no_window(&mut command);
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command.spawn().map_err(|e| format!("can't run {program}: {e}"))?;
    let (tx, rx) = mpsc::channel();
    let outputs: [Option<Box<dyn Read + Send>>; 2] =
        [child.stdout.take().map(|o| Box::new(o) as _), child.stderr.take().map(|e| Box::new(e) as _)];
    for output in outputs.into_iter().flatten() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for text in BufReader::new(output).split(b'\n').map_while(Result::ok) {
                let text = String::from_utf8_lossy(&text);
                // A line drawn over (a download's progress) is what it was last.
                let text = text.trim_end().rsplit('\r').next().unwrap_or("").trim_end().to_owned();
                if !text.is_empty() && tx.send(text).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let (mut last, mut errors) = (String::new(), Vec::new());
    for text in rx {
        tracing::info!("helper build: {text}");
        line(&text);
        if let Some(error) = text.strip_prefix("error: ") {
            errors.push(error.to_owned());
        }
        last = text;
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        return Ok(());
    }
    // The first is what went wrong; those after it say what came of that.
    Err(errors.into_iter().next().or(Some(last).filter(|l| !l.is_empty())).unwrap_or(format!("{program}: {status}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sources_are_found_from_the_target_folder() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        let exe = top.join("target").join("release").join("terminalrooster");
        assert_eq!(sources_above(&exe), None);
        std::fs::create_dir_all(top.join("xtask/src")).unwrap();
        std::fs::write(top.join("xtask/src/main.rs"), "").unwrap();
        assert_eq!(sources_above(&exe).as_deref(), Some(top));
    }

    #[test]
    fn helpers_are_built_for_every_system() {
        // This test runs from the target folder.
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        assert!(can_build(&format!("Linux {arch}")));
        assert!(!can_build("Linux riscv64") && !can_build("FreeBSD amd64"));
        if os != "linux" {
            for system in ["Linux aarch64", "Darwin arm64", "Darwin x86_64"] {
                assert!(can_build(system), "{system}");
            }
            // On Windows it comes with the app's own build.
            assert_eq!(can_build("Windows AMD64"), os != "windows");
        }
        assert!(none_for("droplet", &format!("Linux {arch}")).contains("cargo xtask remote --setup"));
        assert!(none_for("droplet", "Linux riscv64").contains("on PATH there"));
        // What a host is called means the same as what it said.
        assert_eq!(bootstrap::system_name("Darwin arm64"), "macOS arm64");
        for said in ["Darwin arm64", "Linux x86_64", "Windows AMD64", "MINGW64_NT-10.0-26100 x86_64"] {
            assert_eq!(system_of(&bootstrap::system_name(said)), system_of(said));
        }
    }

    #[test]
    fn a_build_says_what_it_does_and_what_went_wrong() {
        let shell = |script: &str| {
            let mut command = if cfg!(windows) { Command::new("cmd") } else { Command::new("sh") };
            command.arg(if cfg!(windows) { "/c" } else { "-c" }).arg(script);
            command
        };
        let said = std::cell::RefCell::new(Vec::new());
        let line = |text: &str| said.borrow_mut().push(text.to_owned());
        assert_eq!(run(shell("echo one&& echo two"), &line), Ok(()));
        assert_eq!(said.take(), ["one", "two"]);
        let failed = run(shell("echo error: no zig&& echo error: cargo failed&& exit 3"), &line);
        assert_eq!(failed, Err("no zig".into()));
        assert_eq!(run(shell("echo just this&& exit 3"), &line), Err("just this".into()));
        assert!(run(Command::new("no-such-program-here"), &line).unwrap_err().contains("can't run"));
    }
}
