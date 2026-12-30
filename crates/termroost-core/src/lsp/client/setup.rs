//! How the built-in editor runs each language server: which files it
//! serves, where its project starts, and what it is told at the start. The
//! Neovim setup's `servers.lua` says the same to Neovim, in Lua.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::super::Package;

/// A server for a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Its name among [`super::super::servers`].
    pub server: &'static str,
    /// What installs it.
    pub package: Package,
    /// What the protocol calls the file's language.
    pub language_id: &'static str,
    pub root: Root,
}

/// Where a server's project starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Root {
    Dir(PathBuf),
    /// The file is outside any project (a library's source, reached from
    /// one): the server of its kind that runs already serves it.
    Running,
}

/// The server that serves file `path` in the built-in editor, if any does.
pub fn target(path: &Path) -> Option<Target> {
    let ext = path.extension().and_then(OsStr::to_str).map(str::to_ascii_lowercase).unwrap_or_default();
    let dir = path.parent()?;
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
    let own = || Root::Dir(dir.to_path_buf());
    // A lock file or a repository in the home folder makes no project of
    // everything under it.
    let nearest = |markers: &[&str]| {
        up_to(dir, |d| markers.iter().any(|m| d.join(m).exists())).filter(|d| !too_wide(d)).map(Root::Dir)
    };
    let (server, package, language_id, root) = match ext.as_str() {
        "rs" => ("rust-analyzer", Package::Rust, "rust", rust_root(path)),
        "py" | "pyi" | "pyw" => (
            "pyright",
            Package::Python,
            "python",
            nearest(&[
                "pyrightconfig.json",
                "pyproject.toml",
                "setup.py",
                "setup.cfg",
                "requirements.txt",
                "Pipfile",
                ".git",
            ])
            .unwrap_or_else(own),
        ),
        _ if matches!(ext.as_str(), "go" | "gotmpl") || matches!(name, "go.mod" | "go.work") => {
            let id = match name {
                "go.mod" => "gomod",
                "go.work" => "gowork",
                _ if ext == "gotmpl" => "gotmpl",
                _ => "go",
            };
            (
                "gopls",
                Package::Go,
                id,
                nearest(&["go.work"]).or_else(|| nearest(&["go.mod", ".git"])).unwrap_or_else(own),
            )
        }
        _ if matches!(ext.as_str(), "ml" | "mli" | "mll" | "mly")
            || matches!(name, "dune" | "dune-project" | "dune-workspace") =>
        {
            let id = match ext.as_str() {
                "mli" => "ocaml.interface",
                "mll" => "ocaml.ocamllex",
                "mly" => "ocaml.menhir",
                "ml" => "ocaml",
                _ => "dune",
            };
            let root = if up_to(dir, |d| d.join(".opam-switch").is_dir()).is_some() {
                Root::Running
            } else {
                nearest(&["dune-workspace", "dune-project"])
                    .or_else(|| up_to(dir, |d| has_file_ending(d, ".opam")).filter(|d| !too_wide(d)).map(Root::Dir))
                    .or_else(|| nearest(&[".git"]))
                    .unwrap_or_else(own)
            };
            ("ocamllsp", Package::OCaml, id, root)
        }
        "hs" | "lhs" | "hsc" | "cabal" => {
            let id = match ext.as_str() {
                "lhs" => "lhaskell",
                "cabal" => "cabal",
                _ => "haskell",
            };
            let root = nearest(&["hie.yaml", "stack.yaml", "cabal.project"]).or_else(|| {
                up_to(dir, |d| d.join("package.yaml").is_file() || has_file_ending(d, ".cabal"))
                    .filter(|d| !too_wide(d))
                    .map(Root::Dir)
            });
            ("hls", Package::Haskell, id, root.unwrap_or_else(own))
        }
        "cs" | "csx" => ("roslyn", Package::CSharp, "csharp", csharp_root(dir)),
        "dart" => {
            // One server for a repository, else for the package.
            let root = nearest(&[".git"]).or_else(|| nearest(&["pubspec.yaml"])).unwrap_or_else(own);
            ("dart", Package::Dart, "dart", root)
        }
        "html" | "htm" => ("html", Package::Web, "html", nearest(&["package.json", ".git"]).unwrap_or_else(own)),
        "css" | "scss" | "less" => {
            let id = match ext.as_str() {
                "scss" => "scss",
                "less" => "less",
                _ => "css",
            };
            ("css", Package::Web, id, nearest(&["package.json", ".git"]).unwrap_or_else(own))
        }
        "json" | "jsonc" => {
            let id = if ext == "jsonc" { "jsonc" } else { "json" };
            ("json", Package::Web, id, nearest(&[".git"]).unwrap_or_else(own))
        }
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" => {
            let id = match ext.as_str() {
                "jsx" => "javascriptreact",
                "tsx" => "typescriptreact",
                "ts" | "mts" | "cts" => "typescript",
                _ => "javascript",
            };
            // The whole project, also a monorepo: TypeScript finds each
            // package's tsconfig.json itself.
            let root = nearest(&[".git", "package-lock.json", "yarn.lock", "pnpm-lock.yaml", "bun.lock", "bun.lockb"]);
            ("typescript", Package::TypeScript, id, root.unwrap_or_else(own))
        }
        _ => return None,
    };
    Some(Target { server, package, language_id, root })
}

/// Whether `dir` holds too much to be one project: the user's home
/// folder, or the top of a drive.
fn too_wide(dir: &Path) -> bool {
    let home = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf());
    dir.parent().is_none() || home.is_some_and(|home| super::uri::key(&home) == super::uri::key(dir))
}

/// Tailwind supplies class names alongside the file's own language server.
pub(super) fn tailwind(path: &Path, primary: Option<&Target>) -> Option<Target> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let language_id = match ext.as_str() {
        "vue" => "vue",
        "svelte" => "svelte",
        "astro" => "astro",
        "pcss" | "postcss" => "postcss",
        "md" | "markdown" => "markdown",
        "mdx" => "mdx",
        "razor" | "cshtml" => "razor",
        _ => primary.filter(|t| matches!(t.server, "html" | "css" | "typescript"))?.language_id,
    };
    let root = super::super::project_root(path.parent()?, super::super::uses_tailwind)?;
    Some(Target { server: "tailwind", package: Package::Tailwind, language_id, root: Root::Dir(root.to_owned()) })
}

/// The nearest folder, from `dir` upward, that `is` holds for.
fn up_to(dir: &Path, is: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    dir.ancestors().find(|d| is(d)).map(Path::to_path_buf)
}

/// Whether `dir` has a file whose name ends with `ending`. A folder can have
/// such a name too (`~/.cabal`), and says nothing of a project.
fn has_file_ending(dir: &Path, ending: &str) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name().to_string_lossy().to_ascii_lowercase().ends_with(ending) && e.path().is_file())
    })
}

/// A Rust file's project: its workspace, so one server serves every crate
/// of it, else its crate. Sources of dependencies and of Rust itself belong
/// to whatever project led to them.
fn rust_root(path: &Path) -> Root {
    let dir = path.parent().unwrap_or(path);
    let home = |var: &str, default: &str| {
        std::env::var_os(var)
            .map(PathBuf::from)
            .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().join(default)))
    };
    let libraries = [
        home("CARGO_HOME", ".cargo").map(|c| c.join("registry")),
        home("CARGO_HOME", ".cargo").map(|c| c.join("git")),
        home("RUSTUP_HOME", ".rustup").map(|r| r.join("toolchains")),
    ];
    let inside = |lib: &PathBuf| super::uri::key(path).starts_with(&super::uri::key(lib));
    if libraries.iter().flatten().any(inside) {
        return Root::Running;
    }
    let Some(krate) = up_to(dir, |d| d.join("Cargo.toml").is_file()) else {
        let root = up_to(dir, |d| d.join("rust-project.json").is_file() || d.join(".git").exists());
        return Root::Dir(root.unwrap_or_else(|| dir.to_path_buf()));
    };
    // The outermost manifest with a `[workspace]`, no further up than the
    // repository: a workspace lists its crates there.
    let mut root = krate.clone();
    for above in krate.ancestors() {
        if is_workspace(&above.join("Cargo.toml")) {
            root = above.to_path_buf();
        }
        if above.join(".git").exists() {
            break;
        }
    }
    Root::Dir(root)
}

/// Whether the manifest at `path` has a `[workspace]` section.
fn is_workspace(manifest: &Path) -> bool {
    std::fs::read_to_string(manifest).is_ok_and(|text| {
        text.lines().any(|line| line.trim() == "[workspace]" || line.trim().starts_with("[workspace."))
    })
}

/// A C# file's project: the solution's folder, else the project's. Roslyn
/// opens what it finds there itself.
fn csharp_root(dir: &Path) -> Root {
    up_to(dir, |d| has_file_ending(d, ".sln") || has_file_ending(d, ".slnx"))
        .or_else(|| up_to(dir, |d| has_file_ending(d, ".csproj")))
        .map_or(Root::Running, Root::Dir)
}

/// What a server is told when it starts (`initializationOptions`), beyond
/// `settings`, which Terminal Rooster chooses for it where it is installed.
pub(super) fn init_options(server: &str, settings: Option<&Value>) -> Value {
    match server {
        // rust-analyzer takes its settings here.
        "rust-analyzer" => settings.and_then(|s| s.get("rust-analyzer")).cloned().unwrap_or(Value::Null),
        "html" => json!({
            "provideFormatter": true,
            "embeddedLanguages": { "css": true, "javascript": true },
            "configurationSection": ["html", "css", "javascript"],
        }),
        "css" | "json" => json!({ "provideFormatter": true }),
        "dart" => json!({ "onlyAnalyzeProjectsWithOpenFiles": true, "suggestFromUnimportedLibraries": true }),
        _ => Value::Null,
    }
}

/// The settings a server may ask for, with `installed` (those of where it
/// is installed) over the ones every such server gets.
pub(super) fn settings(server: &str, installed: Option<&Value>) -> Value {
    let mut all = match server {
        "tailwind" => {
            json!({"editor":{"tabSize":4}, "tailwindCSS":{"validate": false, "classAttributes":["class","className","class:list","classList","ngClass"]}})
        }
        "css" => json!({ "css": { "validate": true }, "scss": { "validate": true }, "less": { "validate": true } }),
        "dart" => json!({ "dart": { "completeFunctionCalls": true } }),
        "roslyn" => json!({
            "csharp|completion": {
                "dotnet_show_completion_items_from_unimported_namespaces": true,
                "dotnet_show_name_completion_suggestions": true,
            }
        }),
        _ => json!({}),
    };
    if let (Some(all), Some(Value::Object(installed))) = (all.as_object_mut(), installed) {
        for (key, value) in installed {
            all.insert(key.clone(), value.clone());
        }
    }
    all
}

/// The part of `settings` a server asks for by `section`, such as
/// `rust-analyzer` or `css.validate`; all of them without one.
pub(super) fn section(settings: &Value, section: Option<&str>) -> Value {
    let Some(section) = section.filter(|s| !s.is_empty()) else { return settings.clone() };
    if let Some(whole) = settings.get(section) {
        return whole.clone();
    }
    section.split('.').try_fold(settings, |at, key| at.get(key)).cloned().unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    #[test]
    fn files_are_served_by_their_languages_server() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let of = |name: &str| target(&repo.join("web").join(name)).map(|t| (t.server, t.language_id));
        assert_eq!(of("App.tsx"), Some(("typescript", "typescriptreact")));
        assert_eq!(of("index.mjs"), Some(("typescript", "javascript")));
        assert_eq!(of("a.SCSS"), Some(("css", "scss")));
        assert_eq!(of("index.htm"), Some(("html", "html")));
        assert_eq!(of("tsconfig.jsonc"), Some(("json", "jsonc")));
        assert_eq!(of("main.dart"), Some(("dart", "dart")));
        for (file, server, language) in [
            ("a.rs", "rust-analyzer", "rust"),
            ("a.csx", "roslyn", "csharp"),
            ("a.jsx", "typescript", "javascriptreact"),
            ("a.mts", "typescript", "typescript"),
            ("a.less", "css", "less"),
            ("a.py", "pyright", "python"),
            ("a.pyi", "pyright", "python"),
            ("a.go", "gopls", "go"),
            ("go.mod", "gopls", "gomod"),
            ("go.work", "gopls", "gowork"),
            ("a.ml", "ocamllsp", "ocaml"),
            ("a.mli", "ocamllsp", "ocaml.interface"),
            ("a.mly", "ocamllsp", "ocaml.menhir"),
            ("a.mll", "ocamllsp", "ocaml.ocamllex"),
            ("dune-project", "ocamllsp", "dune"),
            ("a.hs", "hls", "haskell"),
            ("a.lhs", "hls", "lhaskell"),
            ("a.cabal", "hls", "cabal"),
        ] {
            assert_eq!(of(file), Some((server, language)), "{file}");
        }
        assert_eq!(of("notes.md"), None);
        assert_eq!(of("Makefile"), None);
        assert_eq!(target(&repo.join("web").join("App.tsx")).unwrap().root, Root::Dir(repo.clone()), "the repository");
    }

    #[test]
    fn the_home_folder_is_no_project() {
        let Some(home) = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()) else { return };
        assert!(too_wide(&home));
        assert!(too_wide(home.ancestors().last().unwrap()), "the top of the drive");
        assert!(!too_wide(&home.join("work")));
        // Whatever lies about in it, a file somewhere under it that is in no
        // project of its own is served from its own folder.
        let dir = tempfile::tempdir_in(&home).unwrap();
        let in_a_project = up_to(dir.path(), |d| d != home && d.join(".git").exists()).is_some();
        if !in_a_project && !dir.path().join("package.json").exists() {
            let file = dir.path().join("page.html");
            let own = Root::Dir(dir.path().to_path_buf());
            let root = target(&file).unwrap().root;
            let above_home = matches!(&root, Root::Dir(d) if home.starts_with(d));
            assert!(root == own || !above_home, "{root:?}");
        }
    }

    #[test]
    fn a_rust_file_belongs_to_its_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\n").unwrap();
        let member = repo.join("crates").join("core");
        touch(&member.join("src").join("lib.rs"));
        std::fs::write(member.join("Cargo.toml"), "[package]\nname = \"core\"\n").unwrap();
        assert_eq!(rust_root(&member.join("src").join("lib.rs")), Root::Dir(repo.clone()));

        // A crate of its own in the same repository, outside the workspace's
        // folder, is its own project.
        let tool = dir.path().join("other").join("tool");
        std::fs::create_dir_all(dir.path().join("other").join(".git")).unwrap();
        touch(&tool.join("src").join("main.rs"));
        std::fs::write(tool.join("Cargo.toml"), "[package]\nname = \"tool\"\n").unwrap();
        assert_eq!(rust_root(&tool.join("src").join("main.rs")), Root::Dir(tool.clone()));

        // A workspace's table of dependencies counts as one too.
        std::fs::write(repo.join("Cargo.toml"), "[workspace.dependencies]\nserde = \"1\"\n").unwrap();
        assert!(is_workspace(&repo.join("Cargo.toml")));
        assert!(!is_workspace(&tool.join("Cargo.toml")));
    }

    #[test]
    fn sources_of_dependencies_go_to_the_server_that_runs() {
        let Some(home) = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()) else { return };
        let cargo = std::env::var_os("CARGO_HOME").map_or_else(|| home.join(".cargo"), PathBuf::from);
        let file = cargo.join("registry").join("src").join("index").join("serde-1.0.0").join("src").join("lib.rs");
        assert_eq!(rust_root(&file), Root::Running);
    }

    #[test]
    fn a_csharp_file_belongs_to_its_solution() {
        let dir = tempfile::tempdir().unwrap();
        let solution = dir.path().join("app");
        let project = solution.join("src").join("Api");
        touch(&project.join("Api.csproj"));
        touch(&project.join("Controllers").join("Home.cs"));
        let file = project.join("Controllers").join("Home.cs");
        // A folder isn't a solution, whatever it is called.
        std::fs::create_dir(dir.path().join("Old.sln")).unwrap();
        assert_eq!(target(&file).unwrap().root, Root::Dir(project.clone()), "no solution: the project");
        touch(&solution.join("App.sln"));
        assert_eq!(target(&file).unwrap().root, Root::Dir(solution));
        let loose = dir.path().join("loose").join("Script.cs");
        touch(&loose);
        assert_eq!(target(&loose).unwrap().root, Root::Running, "no project at all");
    }

    #[test]
    fn servers_get_the_settings_they_ask_for() {
        let installed = json!({ "rust-analyzer": { "check": { "command": "clippy" } } });
        assert_eq!(init_options("rust-analyzer", Some(&installed)), json!({ "check": { "command": "clippy" } }));
        assert_eq!(init_options("rust-analyzer", None), Value::Null);
        assert_eq!(init_options("typescript", None), Value::Null);

        let css = settings("css", None);
        assert_eq!(section(&css, Some("css")), json!({ "validate": true }));
        assert_eq!(section(&css, Some("css.validate")), json!(true));
        assert_eq!(section(&css, Some("html")), Value::Null);
        assert_eq!(section(&css, None), css);
        let roslyn = settings("roslyn", None);
        let asked = "csharp|completion.dotnet_show_name_completion_suggestions";
        assert_eq!(section(&roslyn, Some(asked)), json!(true));
        assert_eq!(settings("rust-analyzer", Some(&installed)), installed);
    }
}
