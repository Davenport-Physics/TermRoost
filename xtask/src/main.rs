//! Build automation for TerminalRooster.
//!
//! ```text
//! cargo xtask setup [--check]                 find or install what building needs
//! cargo xtask package [deb|rpm|all|windows]   build release packages into dist/
//! cargo xtask remote [--setup]                 build the helpers for SSH hosts
//! ```
//!
//! `remote` builds `terminalrooster-remote` for the hosts Terminal Rooster
//! copies it to, into `target/<target>/release/`, where it finds them: for
//! Linux (static, with musl, so it runs whatever the C library there) and
//! macOS on x86_64 and aarch64, and for Windows on x86_64. The C in it (the
//! bundled SQLite) is built and linked by zig, through `cargo zigbuild`. zig
//! has no frameworks of macOS: `xtask/macos-stubs` names what the helper uses
//! of them. On Windows the one for Windows comes with the app's own build. On
//! Linux without zig only the one for Linux on this processor is built, with
//! `musl-gcc` (Debian/Ubuntu `musl-tools`), else `clang`; so are packages'.
//! `--setup` installs what's missing first; without it, `remote` ends with
//! [`NOT_READY`] then. Terminal Rooster runs this itself when a host needs a
//! helper it doesn't have.
//!
//! `setup` is in `setup.rs`. With no format, `package` builds the installer on
//! Windows and the `.deb` and `.rpm` (`all`) elsewhere.
//!
//! Linux packaging builds the release binary and the static helper for remote
//! hosts, stages every installed file under `target/release/packaging-root/`
//! (binary, helper, desktop entry, AppStream metadata and the hicolor icons
//! from `packaging/icons/`), then runs `cargo deb`
//! and `cargo generate-rpm`, whose file lists live in
//! `crates/termroost-iced/Cargo.toml`.
//!
//! The Windows installer is built by NSIS from `packaging/windows/terminalrooster.nsi`.

mod setup;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const APP_ID: &str = "io.github.Davenport_Physics.TerminalRooster";
/// hicolor sizes shipped; each comes from `packaging/icons/terminalrooster-<size>.png`.
const ICON_SIZES: [u32; 10] = [16, 24, 32, 48, 64, 96, 128, 192, 256, 512];

/// What `remote` ends with when something it builds with isn't installed: it
/// installs nothing unasked. Terminal Rooster asks then (`NOT_READY` in the
/// core's `remote::helpers`).
const NOT_READY: u8 = 3;

type Result<T> = std::result::Result<T, String>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["setup"] => setup::setup(false),
        ["setup", "--check"] => setup::setup(true),
        ["package"] if cfg!(windows) => package_windows(),
        ["package"] | ["package", "all"] => package(true, true),
        ["package", "deb"] => package(true, false),
        ["package", "rpm"] => package(false, true),
        ["package", "windows"] => package_windows(),
        ["remote"] => match remote_tools() {
            Ok(zig) => build_remote(zig).map(drop),
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::from(NOT_READY);
            }
        },
        ["remote", "--setup"] => setup::remote().and_then(|()| remote_tools()).and_then(build_remote).map(drop),
        _ => {
            eprintln!("usage: cargo xtask setup [--check]");
            eprintln!("       cargo xtask package [deb|rpm|all|windows]");
            eprintln!("       cargo xtask remote [--setup]");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("workspace root").to_path_buf()
}

fn cargo() -> Command {
    let mut cmd = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.current_dir(root());
    cmd
}

fn run(cmd: &mut Command) -> Result<()> {
    eprintln!("$ {cmd:?}");
    let status = cmd.status().map_err(|e| format!("could not run {:?}: {e}", cmd.get_program()))?;
    if status.success() { Ok(()) } else { Err(format!("{:?} failed ({status})", cmd.get_program())) }
}

/// Fails early with install instructions when a cargo subcommand is missing.
fn require_tool(subcommand: &str, crate_name: &str) -> Result<()> {
    let ok = cargo().args([subcommand, "--version"]).output().is_ok_and(|o| o.status.success());
    if ok {
        Ok(())
    } else {
        Err(format!("`cargo {subcommand}` is not installed; run: cargo install --locked {crate_name}"))
    }
}

/// The workspace version, from `[workspace.package]`.
fn version() -> Result<String> {
    let text = std::fs::read_to_string(root().join("Cargo.toml")).map_err(|e| e.to_string())?;
    let section = text.split("[workspace.package]").nth(1).ok_or("no [workspace.package] in Cargo.toml")?;
    section
        .lines()
        .find_map(|l| l.trim().strip_prefix("version = \"").and_then(|v| v.strip_suffix('"')))
        .map(str::to_owned)
        .ok_or_else(|| "no version in [workspace.package]".into())
}

fn package(deb: bool, rpm: bool) -> Result<()> {
    if deb {
        require_tool("deb", "cargo-deb")?;
    }
    if rpm {
        require_tool("generate-rpm", "cargo-generate-rpm")?;
    }
    let root = root();
    let version = version()?;
    let metainfo = root.join(format!("packaging/linux/{APP_ID}.metainfo.xml"));
    let metainfo_text = std::fs::read_to_string(&metainfo).map_err(|e| format!("{}: {e}", metainfo.display()))?;
    if !metainfo_text.contains(&format!("<release version=\"{version}\"")) {
        return Err(format!(
            "{} has no <release version=\"{version}\"> entry; add one for this version",
            metainfo.display()
        ));
    }

    run(cargo().args(["build", "--release", "--locked", "-p", "termroost-iced"]))?;
    let helper = build_own_linux()?;
    stage(&root, &[helper])?;

    let dist = root.join("dist");
    std::fs::create_dir_all(&dist).map_err(|e| e.to_string())?;
    if deb {
        // Already stripped by the release profile (debug info only; symbols kept).
        run(cargo().args(["deb", "-p", "termroost-iced", "--no-build", "--no-strip", "--output"]).arg(&dist))?;
    }
    if rpm {
        run(cargo().args(["generate-rpm", "-p", "crates/termroost-iced", "--output"]).arg(&dist))?;
    }
    eprintln!("\npackages in {}:", dist.display());
    let mut files: Vec<_> = std::fs::read_dir(&dist).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).collect();
    files.sort();
    for f in files.iter().filter(|f| f.to_string_lossy().contains(&version)) {
        eprintln!("  {}", f.display());
    }
    Ok(())
}

/// Builds `dist/TerminalRooster-<version>-<arch>-setup.exe` with NSIS.
fn package_windows() -> Result<()> {
    if !cfg!(windows) {
        return Err("the Windows installer packages the native terminalrooster.exe; build it on Windows".into());
    }
    let makensis = find_makensis()?;
    let root = root();
    let version = version()?;
    let quad = version_quad(&version)?;
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };

    run(cargo().args(["build", "--release", "--locked", "-p", "termroost-iced"]))?;
    let helper = build_windows_remote()?;
    let others = build_remote(remote_tools()?)?;

    let dist = root.join("dist");
    std::fs::create_dir_all(&dist).map_err(|e| e.to_string())?;
    let out = dist.join(format!("TerminalRooster-{version}-{arch}-setup.exe"));
    run(Command::new(&makensis)
        .arg("/V2")
        .arg(format!("/DVERSION={version}"))
        .arg(format!("/DVERSION_QUAD={quad}"))
        .arg(format!("/DROOT={}", root.display()))
        .arg(format!("/DREMOTE_EXE={}", helper.display()))
        .args(
            others.iter().map(|h| {
                format!("/DREMOTE_{}_{}={}", h.system.os.to_uppercase(), h.system.processor, h.path.display())
            }),
        )
        .arg(format!("/DOUTFILE={}", out.display()))
        .arg(root.join("packaging/windows/terminalrooster.nsi")))?;
    eprintln!("\ninstaller: {}", out.display());
    Ok(())
}

/// Builds the helper the app copies to other Windows computers, and returns
/// where it is. Such a computer has nothing installed for it, so the C
/// runtime is linked into it (as the Linux one is built static): otherwise
/// it would need the Visual C++ runtime there. It is built by itself, in a
/// target folder of its own: built with the app, it would get the app's
/// features (dictation, with its speech and sound libraries), and its
/// flags are not the app's.
fn build_windows_remote() -> Result<PathBuf> {
    let target = root().join("target").join("remote-static");
    let mut flags = std::env::var("RUSTFLAGS").unwrap_or_default();
    flags.push_str(" -C target-feature=+crt-static");
    run(cargo()
        .args(["build", "--release", "--locked", "-p", "termroost-remote", "--target-dir"])
        .arg(&target)
        .env("RUSTFLAGS", flags.trim()))?;
    let built = target.join("release").join("terminalrooster-remote.exe");
    eprintln!("helper for Windows hosts: {}", built.display());
    Ok(built)
}

/// `makensis` from `MAKENSIS`, `PATH` or the default NSIS install folders.
fn find_makensis() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("MAKENSIS") {
        return Ok(path.into());
    }
    if Command::new("makensis").arg("/VERSION").output().is_ok_and(|o| o.status.success()) {
        return Ok("makensis".into());
    }
    ["ProgramFiles(x86)", "ProgramFiles"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|dir| Path::new(&dir).join("NSIS").join("makensis.exe"))
        .find(|p| p.is_file())
        .ok_or_else(|| "NSIS is not installed; run `winget install NSIS.NSIS` or set MAKENSIS to makensis.exe".into())
}

/// Windows version resources need four numbers: `0.2.0-beta.1` becomes `0.2.0.0`.
fn version_quad(version: &str) -> Result<String> {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.parse::<u16>().is_err()) {
        return Err(format!("version {version} is not MAJOR.MINOR.PATCH"));
    }
    Ok(format!("{core}.0"))
}

/// A kind of host there is a helper for.
#[derive(Clone, Copy, PartialEq, Eq)]
struct System {
    /// As [`std::env::consts`] names them.
    os: &'static str,
    processor: &'static str,
    /// Rust's target for it.
    target: &'static str,
}

const SYSTEMS: [System; 5] = [
    System { os: "linux", processor: "x86_64", target: "x86_64-unknown-linux-musl" },
    System { os: "linux", processor: "aarch64", target: "aarch64-unknown-linux-musl" },
    System { os: "macos", processor: "x86_64", target: "x86_64-apple-darwin" },
    System { os: "macos", processor: "aarch64", target: "aarch64-apple-darwin" },
    System { os: "windows", processor: "x86_64", target: "x86_64-pc-windows-gnu" },
];

/// A helper, as built.
struct Helper {
    system: System,
    path: PathBuf,
}

impl Helper {
    /// The one built for `system`.
    fn built(system: System) -> Helper {
        let exe = if system.os == "windows" { ".exe" } else { "" };
        let path =
            root().join("target").join(system.target).join("release").join(format!("terminalrooster-remote{exe}"));
        eprintln!("helper for {} on {}: {}", system.os, system.processor, path.display());
        Helper { system, path }
    }
}

/// The systems [`build_remote`] builds for with zig here: on Windows its own
/// comes with the app's build.
fn systems() -> Vec<System> {
    SYSTEMS.into_iter().filter(|s| !(cfg!(windows) && s.os == "windows")).collect()
}

/// The zig [`build_remote`] builds with, or what is missing for it to build.
/// `None`: there is none, on Linux, which has a compiler for its own.
fn remote_tools() -> Result<Option<PathBuf>> {
    let zig = setup::zig().filter(|_| setup::has_zigbuild());
    let systems = match &zig {
        Some(_) => systems(),
        None if cfg!(target_os = "linux") => own_linux().into_iter().collect(),
        None => {
            return Err("building the helpers for other computers here needs zig and cargo-zigbuild; \
                        run: cargo xtask remote --setup"
                .into());
        }
    };
    systems.iter().try_for_each(|system| require_target(system.target))?;
    Ok(zig)
}

/// Builds the helpers for SSH hosts (see the module docs), with what
/// [`remote_tools`] found.
fn build_remote(zig: Option<PathBuf>) -> Result<Vec<Helper>> {
    let Some(zig) = zig else {
        eprintln!("without zig and cargo-zigbuild, only the helper for Linux on this processor is built");
        return build_own_linux().map(|helper| vec![helper]);
    };
    let systems = systems();
    let mut build = cargo();
    build.args(["zigbuild", "--release", "--locked", "-p", "termroost-remote"]);
    // For all at once: cargo builds them side by side.
    for system in &systems {
        build.args(["--target", system.target]);
    }
    if !cfg!(target_os = "macos") {
        // In this form a path may hold spaces.
        let mut flags: Vec<String> =
            std::env::var("RUSTFLAGS").unwrap_or_default().split_whitespace().map(str::to_owned).collect();
        flags.extend(["-L".into(), format!("framework={}", root().join("xtask").join("macos-stubs").display())]);
        build.env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"));
    }
    // The oldest macOS for both processors; zig's own default is a recent one.
    build.env("MACOSX_DEPLOYMENT_TARGET", "11.0");
    // Just installed, zig isn't on the PATH this was started with.
    build.env("CARGO_ZIGBUILD_ZIG_PATH", zig);
    run(&mut build)?;
    Ok(systems.into_iter().map(Helper::built).collect())
}

/// Linux on this processor.
fn own_linux() -> Option<System> {
    SYSTEMS.into_iter().find(|s| s.os == "linux" && s.processor == std::env::consts::ARCH)
}

/// Builds the static helper for Linux on this processor, on Linux, with its
/// own compiler.
fn build_own_linux() -> Result<Helper> {
    let system = own_linux().ok_or("there is no helper for this processor")?;
    let triple = system.target;
    require_target(triple)?;
    let on_path = |tool: &str| Command::new(tool).arg("--version").output().is_ok_and(|o| o.status.success());
    let env_key = triple.replace('-', "_");
    let mut build = cargo();
    build.args(["build", "--release", "--locked", "-p", "termroost-remote", "--target", triple]);
    if !on_path("musl-gcc") {
        if !on_path("clang") {
            return Err(NO_MUSL_COMPILER.into());
        }
        // clang builds SQLite against this system's headers: without asking
        // for the `open64`-style names, which musl doesn't have (and 64-bit
        // Linux doesn't need).
        build.env(format!("CC_{env_key}"), "clang");
        build.env(format!("CFLAGS_{env_key}"), "-DSQLITE_DISABLE_LFS");
        if on_path("llvm-ar") {
            build.env(format!("AR_{env_key}"), "llvm-ar");
        }
    }
    run(&mut build)?;
    Ok(Helper::built(system))
}

const NO_MUSL_COMPILER: &str = "no C compiler for musl: install musl-gcc (musl-tools) or clang";

/// Whether the Rust target is installed. Without rustup there is no telling,
/// and the build says it.
fn has_target(triple: &str) -> bool {
    let installed = Command::new("rustup").args(["target", "list", "--installed"]).output();
    !installed.is_ok_and(|o| !String::from_utf8_lossy(&o.stdout).lines().any(|l| l.trim() == triple))
}

/// Fails early, saying how to add it, when the Rust target isn't installed.
fn require_target(triple: &str) -> Result<()> {
    if has_target(triple) {
        return Ok(());
    }
    Err(format!("the Rust target {triple} is missing; run: rustup target add {triple}"))
}

/// Lays out every installed file under `target/release/packaging-root`.
/// `helpers`: those for SSH hosts.
fn stage(root: &Path, helpers: &[Helper]) -> Result<()> {
    let stage = root.join("target/release/packaging-root");
    if stage.exists() {
        std::fs::remove_dir_all(&stage).map_err(|e| e.to_string())?;
    }
    let copy = |from: PathBuf, to: &str| -> Result<()> {
        let to = stage.join(to);
        std::fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::copy(&from, &to).map_err(|e| format!("copying {}: {e}", from.display()))?;
        Ok(())
    };
    let exe = if cfg!(windows) { "terminalrooster.exe" } else { "terminalrooster" };
    copy(root.join("target/release").join(exe), "usr/bin/terminalrooster")?;
    // Where Terminal Rooster looks for them (see termroost_core::remote::bootstrap).
    for Helper { system: System { os, processor, .. }, path } in helpers {
        copy(path.clone(), &format!("usr/lib/terminalrooster/terminalrooster-remote-{os}-{processor}"))?;
    }
    copy(root.join(format!("packaging/linux/{APP_ID}.desktop")), &format!("usr/share/applications/{APP_ID}.desktop"))?;
    copy(
        root.join(format!("packaging/linux/{APP_ID}.metainfo.xml")),
        &format!("usr/share/metainfo/{APP_ID}.metainfo.xml"),
    )?;

    for size in ICON_SIZES {
        let src = root.join(format!("packaging/icons/terminalrooster-{size}.png"));
        let icon = image::open(&src).map_err(|e| format!("{}: {e}", src.display()))?;
        if (icon.width(), icon.height()) != (size, size) {
            return Err(format!("{} is {}x{}, expected {size}x{size}", src.display(), icon.width(), icon.height()));
        }
        copy(src, &format!("usr/share/icons/hicolor/{size}x{size}/apps/{APP_ID}.png"))?;
    }
    eprintln!("staged files in {}", stage.display());
    Ok(())
}
