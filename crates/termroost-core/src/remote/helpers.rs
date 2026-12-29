//! The helpers this computer has to copy to SSH hosts, one per system and
//! processor, and building those it lacks.
//!
//! Packages bring theirs. Terminal Rooster built from its sources has the
//! one for its own system; the others are built with `cargo xtask remote`,
//! which the front end can run from here: by itself where all it needs is
//! installed, and with `--setup`, when the user says so, to install that
//! first (zig, cargo-zigbuild and Rust's targets).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use super::bootstrap::{self, Binary, system_of};
use crate::session::shell::ShellCommand;

/// The systems and processors there are helpers for, as
/// [`std::env::consts`] names them.
const SYSTEMS: [(&str, &str); 5] =
    [("linux", "x86_64"), ("linux", "aarch64"), ("macos", "x86_64"), ("macos", "aarch64"), ("windows", "x86_64")];

/// What `cargo xtask remote` ends with when something would have to be
/// installed first (`NOT_READY` in xtask).
pub const NOT_READY: i32 = 3;

/// The helpers here, and the files they were found among; `None`: not looked
/// for yet.
static FOUND: Mutex<Option<Found>> = Mutex::new(None);

struct Found {
    files: Vec<(PathBuf, Option<SystemTime>, u64)>,
    helpers: Arc<Vec<Binary>>,
}

/// The helpers this computer has. Reads them only when one was built since,
/// or when they weren't looked for yet: they are some megabytes each.
pub(crate) fn found() -> Arc<Vec<Binary>> {
    let files = bootstrap::binary_files();
    let mut last = FOUND.lock().unwrap();
    if let Some(found) = last.as_ref().filter(|found| found.files == files) {
        return found.helpers.clone();
    }
    let helpers = Arc::new(bootstrap::find_binaries());
    for b in helpers.iter() {
        tracing::info!(binary = %b.path.display(), name = %b.name, os = %b.os, arch = %b.arch, "remote helper to copy");
    }
    if helpers.is_empty() {
        tracing::info!("no remote helper to copy to hosts");
    }
    *last = Some(Found { files, helpers: helpers.clone() });
    helpers
}

/// Whether there is a helper here for a host that says it is `system`.
pub(crate) fn is_here(system: &str) -> bool {
    found().iter().any(|b| b.runs_on(system))
}

/// A kind of host, and whether there is a helper here for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Helper {
    /// As [`std::env::consts`] names them.
    pub os: &'static str,
    pub processor: &'static str,
    pub here: bool,
    /// Whether [`build_command`] makes it.
    pub can_build: bool,
}

/// Which hosts this computer has a helper for. May read each: not for the GUI
/// thread.
pub fn for_hosts() -> Vec<Helper> {
    let found = found();
    let sources = sources().is_some();
    let one = |(os, processor)| Helper {
        os,
        processor,
        here: found.iter().any(|b| b.os == os && b.arch == processor),
        can_build: sources && builds_for(os, processor),
    };
    SYSTEMS.into_iter().map(one).collect()
}

/// Whether [`build_command`] makes a helper for a host that says it is `system`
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

/// What builds the helpers for other computers from this program's sources,
/// and the folder to run it in. Takes minutes the first time. [`built`] says
/// what came of it. `setup`: it installs what is missing for that first;
/// otherwise it ends with [`NOT_READY`] if something is.
pub fn build_command(setup: bool) -> Result<(ShellCommand, PathBuf), String> {
    let sources = sources().ok_or("Terminal Rooster's sources aren't on this computer")?;
    let args = ["xtask", "remote"].into_iter().chain(setup.then_some("--setup")).map(str::to_owned).collect();
    Ok((ShellCommand { program: cargo().to_string_lossy().into_owned(), args }, sources.to_path_buf()))
}

/// Whether the helpers are here, once [`build_command`] ran to its end.
/// May read each: not for the GUI thread.
pub fn built() -> Result<(), String> {
    match for_hosts().into_iter().find(|h| !h.here && h.can_build) {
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
        // They are read once, while no file of theirs changes.
        assert!(Arc::ptr_eq(&found(), &found()));
        // What a host is called means the same as what it said.
        assert_eq!(bootstrap::system_name("Darwin arm64"), "macOS arm64");
        for said in ["Darwin arm64", "Linux x86_64", "Windows AMD64", "MINGW64_NT-10.0-26100 x86_64"] {
            assert_eq!(system_of(&bootstrap::system_name(said)), system_of(said));
        }
    }

    #[test]
    fn the_helpers_are_built_in_the_sources() {
        // This test runs from the target folder.
        let (command, dir) = build_command(true).unwrap();
        assert!(command.program.contains("cargo"), "{}", command.program);
        assert_eq!(command.args, ["xtask", "remote", "--setup"]);
        assert_eq!(build_command(false).unwrap().0.args, ["xtask", "remote"], "installs nothing");
        assert!(dir.join("xtask/src/main.rs").is_file(), "{}", dir.display());
    }
}
