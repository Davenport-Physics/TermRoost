//! The interface's icons: line drawings on a 16 px grid, drawn for Terminal
//! Rooster (see `icons/LICENSES.md`). They take the color they're given.

use std::sync::LazyLock;

use iced::widget::{Svg, svg};
use iced::{Color, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Plus,
    Close,
    Edit,
    Trash,
    Settings,
    SplitRight,
    SplitDown,
    Open,
    ChevronDown,
    ChevronRight,
    ChevronLeft,
    ArrowDown,
    ArrowUp,
    Search,
    Copy,
    Terminal,
    Branch,
    Bell,
    Archive,
    More,
    Mic,
    Tasks,
    Refresh,
    /// A file with changes: uncommitted ones are counted beside it.
    Modified,
    /// A commit on its line of history.
    Commit,
    /// Running a command.
    Run,
    Stop,
    /// The map of a project's code.
    Map,
    Folder,
    Shield,
    /// Removing a git worktree.
    RemoveWorktree,
    /// Other computers, reached over SSH.
    Connections,
    /// Sound playing.
    Speaker,
    /// Sound muted.
    SpeakerMuted,
}

/// The files, in the order of [`Icon`].
const SOURCES: [&[u8]; 34] = [
    include_bytes!("../icons/ui/plus.svg"),
    include_bytes!("../icons/ui/close.svg"),
    include_bytes!("../icons/ui/edit.svg"),
    include_bytes!("../icons/ui/trash.svg"),
    include_bytes!("../icons/ui/settings.svg"),
    include_bytes!("../icons/ui/split_right.svg"),
    include_bytes!("../icons/ui/split_down.svg"),
    include_bytes!("../icons/ui/open.svg"),
    include_bytes!("../icons/ui/chevron_down.svg"),
    include_bytes!("../icons/ui/chevron_right.svg"),
    include_bytes!("../icons/ui/chevron_left.svg"),
    include_bytes!("../icons/ui/arrow_down.svg"),
    include_bytes!("../icons/ui/arrow_up.svg"),
    include_bytes!("../icons/ui/search.svg"),
    include_bytes!("../icons/ui/copy.svg"),
    include_bytes!("../icons/ui/terminal.svg"),
    include_bytes!("../icons/ui/branch.svg"),
    include_bytes!("../icons/ui/bell.svg"),
    include_bytes!("../icons/ui/archive.svg"),
    include_bytes!("../icons/ui/more.svg"),
    include_bytes!("../icons/ui/mic.svg"),
    include_bytes!("../icons/ui/tasks.svg"),
    include_bytes!("../icons/ui/refresh.svg"),
    include_bytes!("../icons/ui/modified.svg"),
    include_bytes!("../icons/ui/commit.svg"),
    include_bytes!("../icons/ui/run.svg"),
    include_bytes!("../icons/ui/stop.svg"),
    include_bytes!("../icons/ui/map.svg"),
    include_bytes!("../icons/ui/folder.svg"),
    include_bytes!("../icons/ui/shield.svg"),
    include_bytes!("../icons/ui/remove_worktree.svg"),
    include_bytes!("../icons/ui/connections.svg"),
    include_bytes!("../icons/ui/speaker.svg"),
    include_bytes!("../icons/ui/speaker_muted.svg"),
];

// Built once so every view hands iced the same handles, and their rasterized
// copies are reused instead of drawn again.
static HANDLES: LazyLock<Vec<svg::Handle>> =
    LazyLock::new(|| SOURCES.iter().map(|bytes| svg::Handle::from_memory(*bytes)).collect());

/// `icon`, `size` pixels square, in the color `ink` gives.
pub fn icon<'a>(icon: Icon, size: f32, ink: impl Fn(&Theme) -> Color + 'a) -> Svg<'a> {
    svg(HANDLES[icon as usize].clone()).width(size).height(size).style(move |t, _| svg::Style { color: Some(ink(t)) })
}
