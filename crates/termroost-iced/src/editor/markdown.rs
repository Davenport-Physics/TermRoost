//! Reading a Markdown file as it is meant to look: headings, lists, tables,
//! code blocks and links, drawn by iced's Markdown widget. What is shown is
//! read again whenever the file changes on disk (see `App::poll_disk`), so a
//! file an agent writes can be watched. Its text is edited as any other.

use std::path::{Component, Path, PathBuf};

use iced::widget::{container, markdown, scrollable};
use iced::{Element, Length, Theme};
use termroost_core::Machine;

use super::disk::{self, Stamp};

/// The widest a page of prose gets: wider lines are hard to read.
const PAGE_WIDTH: f32 = 820.0;
/// The size of the page's body text; headings scale from it.
const TEXT_SIZE: f32 = 15.0;

/// Whether `path` is a Markdown file, by its name.
pub fn is_markdown(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    matches!(ext.as_deref(), Some("md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdx"))
}

/// A Markdown file as read, laid out in blocks.
#[derive(Clone, Debug)]
pub struct FileMarkdown {
    pub items: Vec<markdown::Item>,
    pub stamp: Stamp,
}

/// A Markdown file shown formatted.
#[derive(Debug)]
pub struct MarkdownDoc {
    pub file: FileMarkdown,
    /// The file was deleted from disk.
    pub deleted: bool,
}

/// Reads the file at `path` on `machine` and lays it out, or says why it can't be shown.
pub fn read(machine: &Machine, path: &Path) -> Result<FileMarkdown, String> {
    let file = disk::read(machine, path)?;
    Ok(FileMarkdown { items: markdown::parse(&file.decoded.text).collect(), stamp: file.stamp })
}

/// The page: the file's blocks, in a column no wider than reads well,
/// scrolled as a whole. A click on a link gives its target.
pub fn page<'a>(doc: &'a MarkdownDoc, theme: &Theme) -> Element<'a, String> {
    let settings = markdown::Settings::with_text_size(TEXT_SIZE, theme);
    let body = container(markdown::view(&doc.file.items, settings)).max_width(PAGE_WIDTH).padding([24, 32]);
    scrollable(container(body).center_x(Length::Fill)).width(Length::Fill).height(Length::Fill).into()
}

/// Where a link in a Markdown file leads.
#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    /// A page to open in the browser (or a mail to write).
    Web(String),
    /// A file, which the link names relative to the Markdown file.
    File(PathBuf),
    /// A folder: the link ends with `/`.
    Folder(PathBuf),
    /// Somewhere in the same page, or a kind of link that isn't followed
    /// (one that would run a program, say).
    Nowhere,
}

/// Where `url`, a link in the Markdown file at `doc`, leads.
pub fn link(doc: &Path, url: &str) -> Link {
    let url = url.trim();
    if url.is_empty() || url.starts_with('#') {
        return Link::Nowhere;
    }
    if let Some((scheme, _)) = url.split_once(':')
        // `C:\notes.md` is a path, not a link with the scheme "C".
        && scheme.len() > 1
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        // Only what a browser or mail program should get: a page can't run
        // a program, or open a file, by way of a scheme.
        return match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" | "mailto" => Link::Web(url.to_owned()),
            _ => Link::Nowhere,
        };
    }
    // Without the place in the target, or what would be asked of it.
    let path = url.split(['#', '?']).next().unwrap_or_default();
    if path.is_empty() {
        return Link::Nowhere;
    }
    let folder = path.ends_with('/') || path.ends_with('\\');
    let path = PathBuf::from(percent_decode(path));
    let dir = doc.parent().unwrap_or_else(|| Path::new(""));
    // As files are open by: `docs/../README.md` is `README.md`, open already.
    let path = tidy(&if path.is_absolute() { path } else { dir.join(path) });
    if folder { Link::Folder(path) } else { Link::File(path) }
}

/// `path` without its `.` and with each `..` taking the name before it
/// away, as far as there is one (without looking at the disk: a link
/// through a symbolic link goes where its text says).
fn tidy(path: &Path) -> PathBuf {
    let mut tidy = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if matches!(tidy.components().next_back(), Some(Component::Normal(_))) => {
                tidy.pop();
            }
            // Above the root is the root.
            Component::ParentDir if tidy.has_root() => {}
            part => tidy.push(part),
        }
    }
    tidy
}

/// `s` with its `%XX` escapes (`%20` for a space, say) undone.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_files_are_known_by_their_names() {
        for name in ["README.md", "notes.MD", "a.markdown", "page.mdx"] {
            assert!(is_markdown(Path::new(name)), "{name}");
        }
        for name in ["md", "main.rs", "notes.txt", "README"] {
            assert!(!is_markdown(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn links_lead_to_pages_files_or_nowhere() {
        let doc = Path::new("/w/docs/guide.md");
        assert_eq!(link(doc, "https://example.com/a?b#c"), Link::Web("https://example.com/a?b#c".into()));
        assert_eq!(link(doc, "MAILTO:someone@example.com"), Link::Web("MAILTO:someone@example.com".into()));
        assert_eq!(link(doc, "other.md"), Link::File("/w/docs/other.md".into()));
        assert_eq!(link(doc, "../README.md#install"), Link::File("/w/README.md".into()));
        assert_eq!(link(doc, "./a/./b/../c.md"), Link::File("/w/docs/a/c.md".into()));
        assert_eq!(link(doc, "../../../../x.md"), Link::File("/x.md".into()), "not above the root");
        assert_eq!(link(doc, "../src/"), Link::Folder("/w/src".into()));
        assert_eq!(link(doc, "./"), Link::Folder("/w/docs".into()));
        assert_eq!(link(doc, "my%20notes.md"), Link::File("/w/docs/my notes.md".into()));
        assert_eq!(link(doc, "/etc/hosts"), Link::File("/etc/hosts".into()));
        assert_eq!(link(doc, "#usage"), Link::Nowhere);
        assert_eq!(link(doc, "  "), Link::Nowhere);
        for unsafe_link in ["javascript:alert(1)", "file:///etc/passwd", "vscode://open", "ssh://host"] {
            assert_eq!(link(doc, unsafe_link), Link::Nowhere, "{unsafe_link}");
        }
    }

    #[test]
    fn escapes_are_undone_and_broken_ones_kept() {
        assert_eq!(percent_decode("a%20b%C3%A9"), "a bé");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn a_file_is_laid_out_in_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("README.md");
        std::fs::write(&path, "# Title\n\nSome *text*.\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n").unwrap();
        let file = read(&Machine::default(), &path).unwrap();
        let kinds: Vec<&str> = file
            .items
            .iter()
            .map(|item| match item {
                markdown::Item::Heading(..) => "heading",
                markdown::Item::Paragraph(_) => "paragraph",
                markdown::Item::List { .. } => "list",
                markdown::Item::CodeBlock { .. } => "code",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["heading", "paragraph", "list", "code"]);
        assert!(read(&Machine::default(), &dir.path().join("missing.md")).is_err());
    }
}
