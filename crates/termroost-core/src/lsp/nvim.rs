//! Terminal Rooster's setup for Neovim: an `init.lua` of its own, given
//! with `-u` so the user's configuration is left alone, which starts the
//! language servers Terminal Rooster installed and turns on completion and
//! diagnostics, shows a name's usages (see [`super::usages`]), and colors
//! code as Terminal Rooster's own editor does ([`Colors`]). The files come
//! from this program, so a newer Terminal Rooster brings a newer setup.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::Serialize;

use super::usages;
use crate::Error;
use crate::session::bundle;

const INIT: &str = include_str!("nvim/init.lua");
const SERVERS: &str = include_str!("nvim/servers.lua");
const USAGES: &str = include_str!("nvim/usages.lua");
const COLORSCHEME: &str = include_str!("nvim/colorscheme.lua");

/// The setup's colorscheme, as Neovim knows it: the file of that name in
/// the setup's `colors` folder.
pub const COLORSCHEME_NAME: &str = "terminalrooster";

/// How to run each installed server ([`super::servers`]), which `init.lua`
/// reads at the start and again when it changes, so servers installed
/// while Neovim runs start in it.
const INSTALLED: &str = "installed.json";

/// The [`Settings`], which the setup reads when it needs one, so a change
/// holds in the Neovims that run already.
const SETTINGS: &str = "settings.json";

/// The [`Colors`], which the colorscheme reads when it is applied, and
/// again when they change.
const COLORS: &str = "colors.json";

/// The colors the setup's colorscheme gives Neovim: those of the theme
/// code has in Terminal Rooster's own editor. Each is `#rrggbb`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Colors {
    /// A colorscheme of a plugin to use in place of the setup's own, with
    /// these colors for when Neovim doesn't find it.
    pub plugin: Option<Plugin>,
    /// The theme they are from.
    pub name: String,
    pub dark: bool,
    /// Neovim paints `background`. Otherwise it leaves the terminal's,
    /// which `background` then is.
    pub page: bool,
    pub background: String,
    pub foreground: String,
    pub selection: String,
    /// Behind the line the cursor is on.
    pub line: String,
    /// The line numbers.
    pub numbers: String,
    pub comment: Ink,
    pub string: Ink,
    /// An escape in a string, such as `\n`.
    pub escape: Ink,
    pub number: Ink,
    /// `true`, `nil` and other values a language names.
    pub constant: Ink,
    pub keyword: Ink,
    /// What starts a declaration: `fn`, `let`, `class`.
    pub storage: Ink,
    pub operator: Ink,
    pub function: Ink,
    #[serde(rename = "type")]
    pub ty: Ink,
    pub variable: Ink,
    pub parameter: Ink,
    /// A field of a value.
    pub property: Ink,
    /// A tag of markup, and an attribute of one.
    pub tag: Ink,
    pub attribute: Ink,
    pub punctuation: Ink,
    pub heading: Ink,
    pub link: Ink,
    pub error: String,
    pub warning: String,
    pub added: String,
    pub changed: String,
    pub removed: String,
}

/// A colorscheme from a plugin (see [`crate::session::nvim_themes`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Plugin {
    /// What Neovim's `:colorscheme` takes.
    pub colorscheme: String,
    /// The `background` to set first: `dark` or `light`.
    pub background: Option<String>,
}

/// How a kind of code is written: its color, and whether bold or italic.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Ink {
    pub color: String,
    pub bold: bool,
    pub italic: bool,
}

/// What the setup takes from Terminal Rooster's settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Settings {
    /// Where a name's usages show.
    pub usages: usages::View,
}

/// Where the setup lives: `nvim-setup` in the local data directory.
pub fn dir() -> Option<PathBuf> {
    bundle::local_data_subdir("nvim-setup")
}

/// What the setup is to hold of Terminal Rooster's settings.
type Wanted = (Settings, Box<dyn Fn() -> Colors + Send>);

/// What it was last told to hold (see [`want`]).
static WANTED: Mutex<Option<Wanted>> = Mutex::new(None);
/// Held while the setup's files are written: one thread at a time, so that
/// none takes another's file away half done, and what is wanted last stays.
static WRITING: Mutex<()> = Mutex::new(());

/// Says what the setup is to hold from now on. Writing it is for
/// [`prepare`] and [`update`], on a thread: that waits for the disk.
/// `colors` may look at the disk too.
pub fn want(settings: Settings, colors: impl Fn() -> Colors + Send + 'static) {
    *WANTED.lock().unwrap_or_else(PoisonError::into_inner) = Some((settings, Box::new(colors)));
}

/// What was wanted last. Call it while writing.
fn wanted() -> (Settings, Colors) {
    let wanted = WANTED.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Some((settings, colors)) = wanted else { return Default::default() };
    // Not locked while it looks at the disk: the window says what it wants.
    let found = colors();
    WANTED.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert((settings, colors));
    (settings, found)
}

/// Writes the setup where it isn't what is wanted (see [`want`]) and returns
/// its `init.lua`, for `nvim -u`.
pub fn prepare() -> crate::Result<PathBuf> {
    let dir = dir().ok_or(Error::NoDataDir)?;
    write_wanted(&dir)?;
    write_servers()?;
    Ok(dir.join("init.lua"))
}

fn write_wanted(dir: &Path) -> crate::Result<()> {
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let (settings, colors) = wanted();
    write_setup(dir, settings, &colors)
}

/// The setup's own files, in `dir`.
fn write_setup(dir: &Path, settings: Settings, colors: &Colors) -> crate::Result<()> {
    std::fs::create_dir_all(dir.join("colors"))?;
    write_if_changed(&dir.join("init.lua"), INIT)?;
    write_if_changed(&dir.join("servers.lua"), SERVERS)?;
    write_if_changed(&dir.join("usages.lua"), USAGES)?;
    write_if_changed(&dir.join("colors").join(format!("{COLORSCHEME_NAME}.lua")), COLORSCHEME)?;
    write_json(dir, SETTINGS, &settings)?;
    write_json(dir, COLORS, colors)
}

/// Brings the setup's copies of the settings and the colors up to date with
/// what is wanted (see [`want`]): the Neovims that run take them on at once.
/// Nothing to do before Neovim first ran with the setup.
pub fn update() -> crate::Result<()> {
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(dir) = dir().filter(|d| d.is_dir()) else { return Ok(()) };
    let (settings, colors) = wanted();
    write_json(&dir, SETTINGS, &settings)?;
    write_json(&dir, COLORS, &colors)
}

fn write_json(dir: &Path, name: &str, value: &impl Serialize) -> crate::Result<()> {
    let json = serde_json::to_string(value).map_err(|e| Error::Invalid(e.to_string()))?;
    write_if_changed(&dir.join(name), &json)
}

/// Brings the setup's list of installed servers up to date. Nothing to do
/// before Neovim first ran with the setup.
pub fn write_servers() -> crate::Result<()> {
    // One at a time, so the list of an install that finished earlier
    // can't land after a newer one.
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(dir) = dir().filter(|d| d.is_dir()) else { return Ok(()) };
    let json = serde_json::to_string_pretty(&super::servers()).map_err(|e| Error::Invalid(e.to_string()))?;
    write_if_changed(&dir.join(INSTALLED), &json)
}

/// Writes `content` to `path` unless it holds that already. Whole: a
/// Neovim reading the file meanwhile sees the old or the new one.
fn write_if_changed(path: &Path, content: &str) -> crate::Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|s| s == content) {
        return Ok(());
    }
    let part = path.with_extension("part");
    std::fs::write(&part, content)?;
    std::fs::rename(&part, path)?;
    Ok(())
}

/// The user's own Neovim configuration, if they have one: `init.lua` or
/// `init.vim` where Neovim looks for it.
pub fn own_config() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| {
        let dirs = directories::BaseDirs::new()?;
        Some(if cfg!(windows) { dirs.data_local_dir().to_path_buf() } else { dirs.home_dir().join(".config") })
    })?;
    let app = std::env::var("NVIM_APPNAME").ok().filter(|a| !a.is_empty()).unwrap_or_else(|| "nvim".into());
    ["init.lua", "init.vim"].into_iter().map(|f| base.join(&app).join(f)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::super::Package;
    use super::*;

    #[test]
    fn every_server_has_a_setup() {
        let configured: Vec<&str> = SERVERS.split("servers['").skip(1).filter_map(|s| s.split("']").next()).collect();
        let named: Vec<&str> = Package::ALL.iter().flat_map(|p| p.server_names()).copied().collect();
        for name in &named {
            assert!(configured.contains(name), "servers.lua has no {name}");
        }
        for name in &configured {
            assert!(named.contains(name), "servers.lua sets up {name}, which no package installs");
        }
    }

    #[test]
    fn the_setup_reads_the_settings_as_written() {
        let json = serde_json::to_string(&Settings { usages: usages::View::Popup }).unwrap();
        assert_eq!(json, r#"{"usages":"popup"}"#);
        // `usages.lua` takes these three, and the list for anything else.
        for view in ["'list'", "'popup'", "'panel'"] {
            assert!(USAGES.contains(view), "usages.lua knows no {view}");
        }
        assert!(USAGES.contains(SETTINGS) && INIT.contains("usages.lua"));
        assert!(USAGES.contains(usages::FILE_ENV) && USAGES.contains(usages::USER_VAR));
    }

    #[test]
    fn the_colorscheme_reads_the_colors_as_written() {
        let json = serde_json::to_value(Colors::default()).unwrap();
        for key in json.as_object().unwrap().keys() {
            let read = COLORSCHEME.contains(&format!("c.{key}")) || COLORSCHEME.contains(&format!("c['{key}']"));
            // Which colorscheme to use is for the setup to read.
            assert!(read || (key == "plugin" && INIT.contains("colors.plugin")), "colorscheme.lua doesn't read {key}");
        }
        let plugin = Plugin { colorscheme: "gruvbox".into(), background: Some("light".into()) };
        assert_eq!(serde_json::to_string(&plugin).unwrap(), r#"{"colorscheme":"gruvbox","background":"light"}"#);
        assert!(INIT.contains("chosen.colorscheme") && INIT.contains("chosen.background"));
        let themes = crate::session::nvim_themes::dir().unwrap();
        assert_eq!(themes.parent(), dir().unwrap().parent(), "the setup looks for the themes beside itself");
        assert!(INIT.contains(&format!("'{}'", themes.file_name().unwrap().to_string_lossy())));
        let ink = serde_json::to_string(&Ink { color: "#102030".into(), bold: true, italic: false }).unwrap();
        assert_eq!(ink, r##"{"color":"#102030","bold":true,"italic":false}"##);
        assert!(COLORSCHEME.contains(COLORS) && COLORSCHEME.contains(&format!("colors_name = '{COLORSCHEME_NAME}'")));
        // The setup applies it, and again when the colors change.
        assert!(INIT.contains(&format!("'{COLORSCHEME_NAME}'")) && INIT.contains(&format!("'{COLORS}'")));
    }

    #[test]
    fn files_opened_at_once_write_the_setup_one_after_another() {
        let dir = tempfile::tempdir().unwrap();
        let setup = dir.path().join("nvim-setup");
        std::thread::scope(|s| {
            for n in 0..40 {
                want(Settings::default(), move || Colors { name: format!("theme {n}"), ..Colors::default() });
                s.spawn(|| write_wanted(&setup).unwrap());
            }
        });
        let colors = std::fs::read_to_string(setup.join(COLORS)).unwrap();
        assert!(colors.contains("theme 39"), "the last one stays: {colors}");
    }

    #[test]
    fn the_setup_is_written_whole() {
        let dir = tempfile::tempdir().unwrap();
        let setup = dir.path().join("nvim-setup");
        let colors = Colors { name: "Nord".into(), dark: true, ..Colors::default() };
        write_setup(&setup, Settings::default(), &colors).unwrap();
        let colorscheme = format!("colors/{COLORSCHEME_NAME}.lua");
        for file in ["init.lua", "servers.lua", "usages.lua", SETTINGS, COLORS, colorscheme.as_str()] {
            assert!(setup.join(file).is_file(), "{file}");
        }
        let written = std::fs::read_to_string(setup.join(COLORS)).unwrap();
        assert!(written.contains(r#""plugin":null,"name":"Nord","dark":true,"page":false"#), "{written}");
        // Written again, the same files stay.
        write_setup(&setup, Settings::default(), &colors).unwrap();
        assert!(std::fs::read_dir(&setup).unwrap().all(|e| e.unwrap().path().extension().is_none_or(|x| x != "part")));
    }

    #[test]
    fn files_are_rewritten_only_when_they_change() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("init.lua");
        write_if_changed(&file, "a").unwrap();
        let first = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_if_changed(&file, "a").unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), first);
        write_if_changed(&file, "b").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "b");
        assert!(!dir.path().join("init.part").exists());
    }
}
