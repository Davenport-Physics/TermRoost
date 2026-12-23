//! Where the work in each listed session stands: which files are not
//! committed in its working tree, and how many of its commits are in no
//! main branch. For the marks beside a session's branch, the Git tab's
//! count of changes, and the marks on the Files tab's changed files and
//! their folders. They are read in the background at every git poll, a
//! few working trees at a time: the one on screen, those never read, and of
//! the others the one read longest ago. So a project of many working trees
//! starts no more git than one of two, and what shows for a session out of
//! view is a few polls old at most. The commits are only measured again
//! when a ref moved, or the branches marked main changed.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use iced::Task;
use termroost_core::Tab;
use termroost_core::git::{Changed, Repo, Uncommitted, Unmerged};

use crate::app::{App, Message};

/// Where the work in a working tree stands, as last read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// What is not committed, file by file; `None` when git could not tell.
    pub changed: Option<Changed>,
    /// The commits checked out that are in no main branch; `None` without
    /// a main branch to measure them against, or when git could not tell.
    pub unmerged: Option<Unmerged>,
}

impl Standing {
    /// How much is not committed; `None` when git could not tell.
    pub fn uncommitted(&self) -> Option<Uncommitted> {
        self.changed.as_ref().map(Changed::count)
    }
}

/// A working tree's [`Standing`], and what says when to read it again.
struct Kept {
    /// The host the working tree is on (`None`: this computer): the same
    /// path is another folder on another computer.
    host: Option<String>,
    standing: Standing,
    /// [`Repo::unmerged_stamp`] as the commits were measured; `None` when
    /// they have to be measured again whatever it is.
    stamp: Option<u64>,
    read: Instant,
}

/// What a round read of a working tree.
#[derive(Clone, Debug)]
pub struct StandingRead {
    worktree: PathBuf,
    host: Option<String>,
    changed: Option<Changed>,
    /// As [`Kept::stamp`].
    stamp: Option<u64>,
    /// `None` when not measured: the stamp was the one kept.
    unmerged: Option<Option<Unmerged>>,
}

/// The standings kept, by working tree.
#[derive(Default)]
pub struct Standings {
    known: HashMap<PathBuf, Kept>,
    /// A round is reading.
    reading: bool,
    /// Something changed while a round was reading: another follows it.
    again: bool,
}

impl Standings {
    /// Where the work in a working tree stands, as last read.
    pub fn of(&self, repo: &Repo) -> Option<&Standing> {
        self.kept(repo).map(|k| &k.standing)
    }

    /// What is kept of `repo`'s working tree, on its computer.
    fn kept(&self, repo: &Repo) -> Option<&Kept> {
        self.known.get(&repo.worktree).filter(|k| k.host.as_deref() == repo.machine.host())
    }

    /// Forgets the working trees not among `kept`.
    pub fn keep(&mut self, kept: &HashSet<PathBuf>) {
        self.known.retain(|worktree, _| kept.contains(worktree));
    }

    /// Takes in what a round read.
    fn take(&mut self, read: StandingRead, now: Instant) {
        let StandingRead { worktree, host, changed, stamp, unmerged } = read;
        // Forgotten while it was read (or it is that folder of another
        // computer that is kept): what was not measured is not known.
        let known = self.known.get(&worktree).is_some_and(|k| k.host == host);
        if !known {
            self.known.remove(&worktree);
        }
        let new = || Kept { host, standing: Standing::default(), stamp: None, read: now };
        let kept = self.known.entry(worktree).or_insert_with(new);
        kept.standing.changed = changed;
        kept.stamp = stamp.filter(|_| known || unmerged.is_some());
        if let Some(unmerged) = unmerged {
            kept.standing.unmerged = unmerged;
        }
        kept.read = now;
    }
}

/// Reads where the work in `repo` stands; the commits only when its stamp
/// is not the one `known`.
fn read(repo: &Repo, known: Option<u64>) -> StandingRead {
    let failed = |e: String| tracing::debug!(repo = %repo.worktree.display(), error = %e, "reading a standing failed");
    // The stamp first: a commit landing in between is caught next time.
    let stamp = repo.unmerged_stamp();
    // At once: starting git is most of what each costs.
    let (changed, unmerged) = std::thread::scope(|s| {
        let unmerged = (known != Some(stamp)).then(|| s.spawn(|| repo.unmerged()));
        let changed = repo.changed();
        (changed, unmerged.map(|t| t.join().unwrap_or_else(|_| Err("measuring the commits failed".to_owned()))))
    });
    let (stamp, unmerged) = match unmerged {
        None => (Some(stamp), None),
        Some(Ok(unmerged)) => (Some(stamp), Some(unmerged)),
        Some(Err(e)) => {
            failed(e);
            (None, Some(None))
        }
    };
    let host = repo.machine.host().map(str::to_owned);
    let changed = changed.map_err(failed).ok();
    StandingRead { worktree: repo.worktree.clone(), host, changed, stamp, unmerged }
}

/// The count shown for `n` changes or commits: three figures at most.
pub fn count_text(n: usize) -> String {
    if n > 99 { "99+".to_owned() } else { n.to_string() }
}

/// "1 uncommitted change", "3 uncommitted changes".
pub fn uncommitted_label(n: usize) -> String {
    format!("{n} uncommitted change{}", if n == 1 { "" } else { "s" })
}

impl App {
    /// Where the work of a session stands, as last read.
    pub(crate) fn standing_of(&self, tab: &Tab) -> Option<&Standing> {
        self.standings.of(&self.git_of(tab)?.repo)
    }

    /// What is not committed in the working tree on screen, file by file,
    /// as last read.
    pub(crate) fn changed_on_screen(&self) -> Option<&Changed> {
        self.standings.of(self.active_repo()?)?.changed.as_ref()
    }

    /// The working trees the next round reads (see the module), of those
    /// the sessions list shows, each with the stamp kept for it.
    fn standing_round(&self) -> Vec<(Repo, Option<u64>)> {
        let s = self.core.state();
        let Some(project) = s.selected_project else { return Vec::new() };
        let on_screen = self.active_repo().map(|r| &r.worktree);
        let mut seen = HashSet::new();
        let listed: Vec<&Repo> = s
            .tabs_of(project)
            .filter_map(|t| self.git_of(t))
            .map(|g| &g.repo)
            .filter(|r| seen.insert(&r.worktree))
            .collect();
        let kept = |r: &Repo| self.standings.kept(r);
        let oldest = listed
            .iter()
            .filter(|r| Some(&r.worktree) != on_screen)
            .filter_map(|r| Some((kept(r)?.read, &r.worktree)))
            .min_by_key(|(read, _)| *read)
            .map(|(_, worktree)| worktree);
        let due = |r: &Repo| Some(&r.worktree) == on_screen || Some(&r.worktree) == oldest || kept(r).is_none();
        listed.into_iter().filter(|r| due(r)).map(|r| (r.clone(), kept(r).and_then(|k| k.stamp))).collect()
    }

    /// Reads a round of standings, unless one is being read still. The
    /// thread starts with the task: one never run reads nothing.
    pub(crate) fn read_standings(&mut self) -> Task<Message> {
        if self.standings.reading {
            return Task::none();
        }
        let round = self.standing_round();
        if round.is_empty() {
            return Task::none();
        }
        self.standings.reading = true;
        let reads = async move {
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                // Every working tree at once, too.
                let reads: Vec<StandingRead> = std::thread::scope(|s| {
                    let threads: Vec<_> =
                        round.iter().map(|(repo, known)| s.spawn(move || read(repo, *known))).collect();
                    threads.into_iter().filter_map(|t| t.join().ok()).collect()
                });
                let _ = tx.send_blocking(reads);
            });
            rx.recv().await.unwrap_or_default()
        };
        Task::perform(reads, Message::Standings)
    }

    /// Reads them again now that something changed them (a commit, a
    /// stash): at once, or after the round being read, which may have
    /// looked before the change.
    pub(crate) fn reread_standings(&mut self) -> Task<Message> {
        self.standings.again = self.standings.reading;
        self.read_standings()
    }

    /// Keeps what a round read.
    pub(crate) fn standings_read(&mut self, reads: Vec<StandingRead>) -> Task<Message> {
        let now = Instant::now();
        for read in reads {
            self.standings.take(read, now);
        }
        self.standings.reading = false;
        if std::mem::take(&mut self.standings.again) { self.read_standings() } else { Task::none() }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use termroost_core::git::{Change, FileStatus};

    use super::*;

    /// The repository whose working tree is `worktree`, on this computer.
    fn at(worktree: &str) -> Repo {
        Repo {
            machine: Default::default(),
            worktree: worktree.into(),
            git_dir: PathBuf::from(worktree).join(".git"),
            common_dir: PathBuf::from(worktree).join(".git"),
        }
    }

    fn read_of(worktree: &str, changes: usize, stamp: Option<u64>, unmerged: Option<Option<usize>>) -> StandingRead {
        let unmerged = unmerged.map(|n| n.map(|commits| Unmerged { commits, mains: vec!["main".into()] }));
        let files: Vec<String> = (0..changes).map(|i| format!("f{i}.rs")).collect();
        let modified = Change { status: FileStatus::Modified, ignored: false };
        let changed = Some(Changed::of(Path::new(worktree), files.iter().map(|f| (f.as_str(), modified))));
        StandingRead { worktree: worktree.into(), host: None, changed, stamp, unmerged }
    }

    /// Has `app` believe this many changes and unmerged commits are in
    /// `worktree`.
    pub(crate) fn stand(app: &mut App, worktree: &Path, changes: usize, commits: usize) {
        let read = read_of(worktree.to_str().unwrap(), changes, Some(1), Some(Some(commits)));
        app.standings.take(read, Instant::now());
    }

    #[test]
    fn commits_not_measured_again_stay_as_they_were() {
        let mut all = Standings::default();
        let now = Instant::now();
        let shown = |all: &Standings| {
            let s = all.of(&at("/w")).unwrap();
            (s.uncommitted().map(|n| n.changes), s.unmerged.as_ref().map(|u| u.commits))
        };
        all.take(read_of("/w", 2, Some(7), Some(Some(3))), now);
        assert_eq!(shown(&all), (Some(2), Some(3)));
        assert_eq!(all.known[Path::new("/w")].stamp, Some(7));

        // The refs as they were: only the changes were counted.
        all.take(read_of("/w", 0, Some(7), None), now);
        assert_eq!(shown(&all), (Some(0), Some(3)));

        // git failed to measure: nothing shown, and no stamp, so it tries again.
        all.take(read_of("/w", 0, None, Some(None)), now);
        assert_eq!(shown(&all), (Some(0), None));
        assert_eq!(all.known[Path::new("/w")].stamp, None);
    }

    #[test]
    fn a_working_tree_forgotten_while_read_is_measured_again() {
        let mut all = Standings::default();
        all.take(read_of("/w", 1, Some(7), Some(Some(3))), Instant::now());
        all.keep(&HashSet::new());
        assert!(all.of(&at("/w")).is_none());
        // Read with the stamp it had, so its commits were not measured.
        all.take(read_of("/w", 1, Some(7), None), Instant::now());
        assert_eq!(all.known[Path::new("/w")].stamp, None, "the commits are not known");
        assert_eq!(all.of(&at("/w")).unwrap().unmerged, None);
    }
}
