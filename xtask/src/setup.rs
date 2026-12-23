//! `cargo xtask setup`: gets this computer ready to build Terminal Rooster.
//!
//! Dictation's speech recognition is whisper.cpp, which `whisper-rs-sys`'s build script
//! compiles with CMake and a C++ compiler, after bindgen (which loads libclang) makes its
//! Rust bindings. On Linux the microphone (`cpal`) also needs the ALSA headers. Cargo can't
//! fetch any of these, and that build script runs before any of ours, so this looks for
//! each one the way the build will and installs only what's missing: with winget on
//! Windows, with apt, dnf or pacman on Linux. `--check` only reports.

use std::path::PathBuf;
use std::process::Command;

use crate::Result;

/// Installs what `cargo xtask remote` needs and is missing: zig,
/// cargo-zigbuild and Rust's targets. On Linux zig isn't installed, as not
/// every distribution has a package of it: without it only the helper for
/// this processor's Linux is built.
pub fn remote() -> Result<()> {
    if zig().is_none() && !cfg!(target_os = "linux") {
        imp::install_zig()?;
        zig().ok_or("zig still isn't found after installing it")?;
    }
    let own = |s: &crate::System| s.os == "linux" && s.processor == std::env::consts::ARCH;
    let mut systems = crate::systems();
    if zig().is_none() {
        systems.retain(own);
    } else if !has_zigbuild() {
        crate::run(crate::cargo().args(["install", "--locked", "cargo-zigbuild"]))?;
    }
    let missing: Vec<&str> = systems.iter().map(|s| s.target).filter(|t| !crate::has_target(t)).collect();
    if !missing.is_empty() {
        crate::run(Command::new("rustup").args(["target", "add"]).args(missing))?;
    }
    Ok(())
}

/// The zig to build with: the one on `PATH`, else where it gets installed.
pub fn zig() -> Option<PathBuf> {
    let works = |zig: &PathBuf| Command::new(zig).arg("version").output().is_ok_and(|o| o.status.success());
    std::iter::once(PathBuf::from("zig")).chain(imp::installed_zigs()).find(works)
}

pub fn has_zigbuild() -> bool {
    // (It has no `--version` of its own.)
    crate::cargo().args(["zigbuild", "--help"]).output().is_ok_and(|o| o.status.success())
}

/// whisper.cpp's `cmake_minimum_required`.
#[cfg(any(windows, target_os = "linux"))]
const CMAKE_MIN: (u32, u32) = (3, 14);

pub fn setup(check: bool) -> Result<()> {
    eprintln!("Building dictation (whisper.cpp) needs:");
    imp::setup(check)?;
    eprintln!("Ready to build.");
    Ok(())
}

/// One line of the report.
#[cfg(any(windows, target_os = "linux"))]
fn report(what: &str, status: impl std::fmt::Display) {
    eprintln!("  {what:<11}{status}");
}

/// The version `cmake --version` prints, if `cmake` is new enough for whisper.cpp and (on
/// Windows) knows `generator`; otherwise what's wrong with it.
#[cfg(any(windows, target_os = "linux"))]
fn check_cmake(cmake: &std::ffi::OsStr, generator: Option<&str>) -> std::result::Result<String, String> {
    use std::process::Command;
    let out = Command::new(cmake).arg("--version").output().map_err(|_| "doesn't run".to_owned())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let version = text
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("cmake version "))
        .map(|v| v.trim().to_owned())
        .ok_or_else(|| "doesn't run".to_owned())?;
    if version_of(&version).is_some_and(|v| v < CMAKE_MIN) {
        return Err(format!("is {version}; whisper.cpp needs {}.{} or newer", CMAKE_MIN.0, CMAKE_MIN.1));
    }
    if let Some(generator) = generator {
        let help = Command::new(cmake).arg("--help").output().map_err(|_| "doesn't run".to_owned())?;
        if !String::from_utf8_lossy(&help.stdout).contains(generator) {
            return Err(format!("{version} doesn't know {generator}"));
        }
    }
    Ok(version)
}

/// `3.31.6-msvc6` → `(3, 31)`.
#[cfg(any(windows, target_os = "linux", test))]
fn version_of(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// The libclang bindgen will load: clang-sys searches for it the same way for both.
#[cfg(any(windows, target_os = "linux"))]
fn libclang() -> std::result::Result<std::path::PathBuf, String> {
    clang_sys::load()?;
    let library = clang_sys::get_library().ok_or("libclang didn't load")?;
    Ok(library.path().to_owned())
}

#[cfg(any(windows, target_os = "linux"))]
fn on_path(program: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(program)).find(|p| p.is_file())
}

#[cfg(windows)]
mod imp {
    use super::{check_cmake, libclang, on_path, report};
    use crate::Result;
    use cc::windows_registry::{VsVers, find_tool, find_vs_version};
    use std::env;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Where Visual Studio keeps the CMake that comes with it.
    const BUNDLED_CMAKE: &str = r"Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe";

    pub fn setup(check: bool) -> Result<()> {
        let generator = generator()?;
        let cmake = cmake(generator.as_deref(), check)?;
        let clang = clang(check)?;
        if cmake && clang { Ok(()) } else { Err("not ready to build; `cargo xtask setup` sets this up".into()) }
    }

    /// The generator the `cmake` crate asks for: `CMAKE_GENERATOR`, or else one for the
    /// newest Visual Studio. `None` for a Visual Studio newer than this knows.
    fn generator() -> Result<Option<String>> {
        if let Ok(generator) = env::var("CMAKE_GENERATOR") {
            return Ok(Some(generator));
        }
        let version = find_vs_version().map_err(|_| {
            "Visual Studio's C++ build tools aren't installed; Rust needs them too (rustup's installer offers them)"
                .to_owned()
        })?;
        let generator = match version {
            VsVers::Vs18 => "Visual Studio 18 2026",
            VsVers::Vs17 => "Visual Studio 17 2022",
            VsVers::Vs16 => "Visual Studio 16 2019",
            VsVers::Vs15 => "Visual Studio 15 2017",
            VsVers::Vs14 => "Visual Studio 14 2015",
            _ => return Ok(None),
        };
        Ok(Some(generator.to_owned()))
    }

    /// Makes sure the build gets a CMake that works with its generator. Returns whether it
    /// does (with `check`, nothing is changed).
    fn cmake(generator: Option<&str>, check: bool) -> Result<bool> {
        let used = build_cmake();
        match &used {
            Some((path, _)) => match check_cmake(path.as_os_str(), generator) {
                Ok(version) => {
                    report("CMake", format!("{} ({version})", shown(path)));
                    return Ok(true);
                }
                Err(problem) => report("CMake", format!("{}: {problem}", shown(path))),
            },
            None => report("CMake", "not found"),
        }
        if let Some((path, Some(variable))) = &used
            && !(variable == "CMAKE" && configured_cmake().is_some_and(|c| Path::new(&c) == path))
        {
            // Set outside cargo's config, where setting it again wouldn't override it.
            return Err(format!("{variable} is {}; fix or unset it", shown(path)));
        }

        let usable = || {
            other_cmakes()
                .into_iter()
                .find_map(|path| check_cmake(path.as_os_str(), generator).ok().map(|version| (path, version)))
        };
        let (path, version) = match usable() {
            Some(found) => found,
            None if check => return Ok(false),
            None => {
                winget("Kitware.CMake", "CMake")?;
                usable().ok_or("CMake still isn't found after installing it")?
            }
        };
        if check {
            report("", format!("{} ({version}) would work", shown(&path)));
            return Ok(false);
        }
        let config = point_cargo_at(&path)?;
        report("CMake", format!("{} ({version}), set in {}", shown(&path), config.display()));
        Ok(true)
    }

    /// The CMake the `cmake` crate will run, and the variable that named it, if one did:
    /// a `CMAKE` variable, else `cmake.exe` on PATH, else the CMake of the Visual Studio
    /// that `cc` finds.
    fn build_cmake() -> Option<(PathBuf, Option<String>)> {
        let target = format!("{}-pc-windows-msvc", env::consts::ARCH);
        let variables = [
            format!("CMAKE_{target}"),
            format!("CMAKE_{}", target.replace('-', "_")),
            "HOST_CMAKE".to_owned(),
            "CMAKE".to_owned(),
        ];
        if let Some((variable, path)) = variables.into_iter().find_map(|v| env::var_os(&v).map(|p| (v, p))) {
            return Some((path.into(), Some(variable)));
        }
        if let Some(path) = on_path("cmake.exe") {
            return Some((path, None));
        }
        let devenv = find_tool(&target, "devenv")?;
        let cmake = devenv.path().join(r"..\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe");
        Some((cmake.canonicalize().ok()?, None))
    }

    /// Other CMakes on this computer: a standalone one, then each Visual Studio's, newest
    /// Visual Studio first.
    fn other_cmakes() -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = ["ProgramFiles", "ProgramW6432"]
            .into_iter()
            .filter_map(env::var_os)
            .map(|dir| Path::new(&dir).join(r"CMake\bin\cmake.exe"))
            .collect();
        found.extend(on_path("cmake.exe"));
        found.extend(visual_studios().into_iter().map(|vs| vs.join(BUNDLED_CMAKE)));
        found.retain(|p| p.is_file());
        found.dedup();
        found
    }

    /// Every Visual Studio, newest first, previews included (`cc` counts them too).
    fn visual_studios() -> Vec<PathBuf> {
        let Some(dir) = env::var_os("ProgramFiles(x86)") else { return Vec::new() };
        let vswhere = Path::new(&dir).join(r"Microsoft Visual Studio\Installer\vswhere.exe");
        let args = ["-all", "-prerelease", "-sort", "-products", "*", "-property", "installationPath", "-utf8"];
        let Ok(out) = Command::new(vswhere).args(args).output() else { return Vec::new() };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(PathBuf::from)
            .collect()
    }

    /// Sets `CMAKE` in the user's cargo config, so every build (an editor's too) finds this
    /// CMake from now on, without a new terminal.
    fn point_cargo_at(cmake: &Path) -> Result<PathBuf> {
        let path = user_config()?;
        let mut doc = read_config(&path)?;
        let env = doc
            .entry("env")
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .ok_or_else(|| format!("{}: env isn't a table", path.display()))?;
        env.insert("CMAKE", toml_edit::value(shown(cmake)));
        if let Some(mut key) = env.key_mut("CMAKE") {
            key.leaf_decor_mut()
                .set_prefix("# Builds whisper.cpp for Terminal Rooster's dictation; from `cargo xtask setup`.\n");
        }
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
            std::fs::write(&path, doc.to_string())
        };
        write().map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(path)
    }

    /// `CMAKE` as the user's cargo config sets it.
    fn configured_cmake() -> Option<String> {
        let doc = read_config(&user_config().ok()?).ok()?;
        let cmake = doc.get("env")?.get("CMAKE")?;
        cmake.as_str().or_else(|| cmake.get("value")?.as_str()).map(str::to_owned)
    }

    fn read_config(path: &Path) -> Result<toml_edit::DocumentMut> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        text.parse().map_err(|e| format!("{}: {e}", path.display()))
    }

    /// `$CARGO_HOME/config.toml`, or the older `config` if only that exists.
    fn user_config() -> Result<PathBuf> {
        let home = env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("USERPROFILE").map(|home| Path::new(&home).join(".cargo")))
            .ok_or("can't tell where cargo's home is")?;
        let old = home.join("config");
        Ok(if old.is_file() && !home.join("config.toml").exists() { old } else { home.join("config.toml") })
    }

    /// Makes sure bindgen finds libclang, installing LLVM if not.
    fn clang(check: bool) -> Result<bool> {
        match libclang() {
            Ok(path) => {
                report("libclang", shown(&path));
                return Ok(true);
            }
            Err(_) => report("libclang", "not found"),
        }
        if let Some(dir) = env::var_os("LIBCLANG_PATH") {
            // clang-sys looks nowhere else then, so installing LLVM wouldn't help.
            return Err(format!("LIBCLANG_PATH is {}, with no usable libclang.dll; fix or unset it", dir.display()));
        }
        if check {
            return Ok(false);
        }
        winget("LLVM.LLVM", "LLVM")?;
        let path = libclang().map_err(|e| format!("libclang still isn't found after installing LLVM: {e}"))?;
        report("libclang", shown(&path));
        Ok(true)
    }

    fn winget(id: &str, name: &str) -> Result<()> {
        eprintln!("Installing {name} with winget; Windows may ask for permission.");
        let status = Command::new("winget")
            .args(["install", "--id", id, "--exact", "--source", "winget", "--no-upgrade"])
            .args(["--accept-package-agreements", "--accept-source-agreements", "--disable-interactivity"])
            .status()
            .map_err(|e| format!("couldn't run winget ({e}); install {name} with `winget install {id}`"))?;
        if !status.success() {
            eprintln!("winget: {status}");
        }
        Ok(())
    }

    pub fn install_zig() -> Result<()> {
        winget("zig.zig", "zig")
    }

    /// Where winget puts zig. A `PATH` read before it was installed doesn't
    /// have it.
    pub fn installed_zigs() -> Vec<PathBuf> {
        let Some(local) = env::var_os("LOCALAPPDATA") else { return Vec::new() };
        let winget = Path::new(&local).join(r"Microsoft\WinGet");
        let mut found = vec![winget.join(r"Links\zig.exe")];
        // `Packages\zig.zig_<source>\zig-<system>-<version>\zig.exe`: without
        // the rights to make links, winget leaves it there alone.
        let inside = |dir: PathBuf| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
        let packages = inside(winget.join("Packages"));
        let zigs = packages.filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("zig.zig_")));
        found.extend(zigs.flat_map(inside).map(|dir| dir.join("zig.exe")));
        found.retain(|p| p.is_file());
        found
    }

    /// `path` without the `\\?\` that `canonicalize` adds.
    fn shown(path: &Path) -> String {
        let path = path.to_string_lossy();
        match path.strip_prefix(r"\\?\") {
            Some(rest) if !rest.starts_with("UNC\\") => rest.to_owned(),
            _ => path.into_owned(),
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{check_cmake, libclang, on_path, report};
    use crate::Result;
    use std::env;
    use std::process::Command;

    pub fn install_zig() -> Result<()> {
        Err("zig isn't needed on Linux".into())
    }

    pub fn installed_zigs() -> Vec<std::path::PathBuf> {
        Vec::new()
    }

    /// Something the build needs, how to tell it's here, and the packages that bring it.
    struct Need {
        name: &'static str,
        found: fn() -> std::result::Result<String, String>,
        apt: &'static [&'static str],
        dnf: &'static [&'static str],
        pacman: &'static [&'static str],
    }

    const NEEDS: [Need; 5] = [
        Need { name: "CMake", found: cmake, apt: &["cmake"], dnf: &["cmake"], pacman: &["cmake"] },
        Need { name: "C++", found: cxx, apt: &["g++"], dnf: &["gcc-c++"], pacman: &["gcc"] },
        Need {
            name: "libclang",
            found: clang,
            apt: &["clang", "libclang-dev"],
            dnf: &["clang", "clang-devel"],
            pacman: &["clang"],
        },
        Need {
            name: "pkg-config",
            found: pkg_config,
            apt: &["pkg-config"],
            dnf: &["pkgconf-pkg-config"],
            pacman: &["pkgconf"],
        },
        Need { name: "ALSA", found: alsa, apt: &["libasound2-dev"], dnf: &["alsa-lib-devel"], pacman: &["alsa-lib"] },
    ];

    pub fn setup(check: bool) -> Result<()> {
        let missing = survey();
        if missing.is_empty() {
            return Ok(());
        }
        let names = missing.iter().map(|need| need.name).collect::<Vec<_>>().join(", ");
        if check {
            return Err(format!("missing {names}; `cargo xtask setup` installs them"));
        }
        let manager = Manager::here().ok_or_else(|| {
            format!("missing {names}, and there's no apt-get, dnf or pacman here to install them with")
        })?;
        let packages: Vec<&str> = missing.iter().flat_map(|need| manager.packages(need)).copied().collect();
        for command in manager.commands(&packages) {
            as_root(&command)?;
        }
        eprintln!();
        let missing = survey();
        if missing.is_empty() {
            Ok(())
        } else {
            let names = missing.iter().map(|need| need.name).collect::<Vec<_>>().join(", ");
            Err(format!("still missing {names} after installing {}", packages.join(" ")))
        }
    }

    /// Reports on each need; returns the missing ones.
    fn survey() -> Vec<&'static Need> {
        NEEDS
            .iter()
            .filter(|need| match (need.found)() {
                Ok(what) => {
                    report(need.name, what);
                    false
                }
                Err(problem) => {
                    report(need.name, problem);
                    true
                }
            })
            .collect()
    }

    /// The CMake the `cmake` crate will run: a `CMAKE` variable, else `cmake` on PATH.
    fn cmake() -> std::result::Result<String, String> {
        let target = format!("{}-unknown-linux-gnu", env::consts::ARCH);
        let variables = [
            format!("CMAKE_{target}"),
            format!("CMAKE_{}", target.replace('-', "_")),
            "HOST_CMAKE".into(),
            "CMAKE".into(),
        ];
        let cmake = variables.iter().find_map(env::var_os).unwrap_or_else(|| "cmake".into());
        if cmake == "cmake" && on_path("cmake").is_none() {
            return Err("not found".into());
        }
        check_cmake(&cmake, None).map(|version| format!("cmake {version}"))
    }

    /// A compiler CMake will pick for C++: `CXX`, else `c++`, `g++` or `clang++`.
    fn cxx() -> std::result::Result<String, String> {
        if let Ok(cxx) = env::var("CXX") {
            return Ok(cxx);
        }
        ["c++", "g++", "clang++"]
            .into_iter()
            .find_map(on_path)
            .map(|path| path.display().to_string())
            .ok_or_else(|| "not found".into())
    }

    fn clang() -> std::result::Result<String, String> {
        libclang().map(|path| path.display().to_string()).map_err(|_| "not found".into())
    }

    fn pkg_config() -> std::result::Result<String, String> {
        let program = env::var_os("PKG_CONFIG").unwrap_or_else(|| "pkg-config".into());
        let out = Command::new(&program).arg("--version").output().map_err(|_| "not found".to_owned())?;
        Ok(format!("pkg-config {}", String::from_utf8_lossy(&out.stdout).trim()))
    }

    /// The ALSA headers, as `alsa-sys` looks for them: through pkg-config.
    fn alsa() -> std::result::Result<String, String> {
        let program = env::var_os("PKG_CONFIG").unwrap_or_else(|| "pkg-config".into());
        let out = Command::new(&program).args(["--modversion", "alsa"]).output();
        match out {
            Ok(out) if out.status.success() => Ok(format!("alsa {}", String::from_utf8_lossy(&out.stdout).trim())),
            _ => Err("headers not found".into()),
        }
    }

    #[derive(Clone, Copy)]
    enum Manager {
        Apt,
        Dnf,
        Pacman,
    }

    impl Manager {
        fn here() -> Option<Manager> {
            [("apt-get", Manager::Apt), ("dnf", Manager::Dnf), ("pacman", Manager::Pacman)]
                .into_iter()
                .find(|(program, _)| on_path(program).is_some())
                .map(|(_, manager)| manager)
        }

        fn packages(self, need: &Need) -> &'static [&'static str] {
            match self {
                Manager::Apt => need.apt,
                Manager::Dnf => need.dnf,
                Manager::Pacman => need.pacman,
            }
        }

        /// The commands that install `packages`, in order.
        fn commands(self, packages: &[&str]) -> Vec<Vec<String>> {
            let command = |base: &[&str]| base.iter().chain(packages).map(|s| (*s).to_owned()).collect();
            match self {
                Manager::Apt => vec![vec!["apt-get".into(), "update".into()], command(&["apt-get", "install", "-y"])],
                Manager::Dnf => vec![command(&["dnf", "install", "-y"])],
                Manager::Pacman => vec![command(&["pacman", "-S", "--needed", "--noconfirm"])],
            }
        }
    }

    /// Runs `command` as root: directly if this is root, else with sudo (which may ask for a
    /// password).
    fn as_root(command: &[String]) -> Result<()> {
        let root = Command::new("id").arg("-u").output().is_ok_and(|out| out.stdout.trim_ascii() == b"0");
        let mut cmd;
        if root {
            cmd = Command::new(&command[0]);
        } else if on_path("sudo").is_some() {
            cmd = Command::new("sudo");
            cmd.arg(&command[0]);
        } else {
            return Err(format!("installing needs root; run as root: {}", command.join(" ")));
        }
        cmd.args(&command[1..]);
        crate::run(&mut cmd)
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    pub fn install_zig() -> crate::Result<()> {
        crate::run(std::process::Command::new("brew").args(["install", "zig"]))
            .map_err(|e| format!("{e}; install zig from https://ziglang.org/download"))
    }

    /// Where Homebrew puts it, on Apple's processors and Intel's: an app
    /// started from the desktop has neither on its `PATH`.
    pub fn installed_zigs() -> Vec<std::path::PathBuf> {
        ["/opt/homebrew/bin/zig", "/usr/local/bin/zig"].map(Into::into).to_vec()
    }

    pub fn setup(_check: bool) -> crate::Result<()> {
        Err("`cargo xtask setup` knows Windows and Linux; here, install CMake 3.14 or newer, a C++ compiler and libclang".into())
    }
}

#[cfg(test)]
mod tests {
    use super::version_of;

    #[test]
    fn cmake_versions_are_read() {
        assert_eq!(version_of("3.31.6-msvc6"), Some((3, 31)));
        assert_eq!(version_of("4.4.4"), Some((4, 4)));
        assert_eq!(version_of("3.14"), Some((3, 14)));
        assert_eq!(version_of("unknown"), None);
    }
}
