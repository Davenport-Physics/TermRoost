//! The branches of a repository as the Branches dialog lists them, and
//! deleting them. Each says where it is checked out (and how many changes
//! are uncommitted there), and which main branches have all of its commits,
//! or how many of them are in none.
//!
//! A main branch has a commit that is behind it, and one whose change it
//! made in a commit of its own: rebasing and cherry-picking write a commit
//! anew, with another id (see [`count_changes`]).
//!
//! Main branches, and branches never to delete, are marks the user puts on
//! branch names: `master` covers `origin/master` too. They are kept as JSON
//! in the git directory all working trees of the repository share, which
//! git leaves alone. A main branch measures the others as it is here and on
//! the remote it tracks, not on every remote: a fork's `master` may hold
//! work that never went into the user's.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Branches, Head, Repo, git, git_each, git_remote, git_remote_each};
use crate::remote::wire::GitOp;

/// The file in the repository's shared git directory.
const MARKS_FILE: &str = "terminalrooster-branches.json";

/// How long the branch names (and such) given to one git command may be
/// together. Windows cuts a command line off at 32,767 characters; this
/// leaves room for the rest of it.
const MAX_ARGS_LEN: usize = 8_000;

/// How many branch tips [`Repo::branch_list`] asks git about at once:
/// starting git is most of what each costs, and there may be hundreds.
const TIPS_AT_ONCE: usize = 8;

/// A branch of a repository: one of its own, or a remote's.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Branch {
    /// The remote it is on; `None` for a local branch.
    pub remote: Option<String>,
    /// Its name there: `feature/x`, also for `origin/feature/x`.
    pub name: String,
}

impl Branch {
    /// The full name of its ref.
    fn refname(&self) -> String {
        match &self.remote {
            Some(r) => format!("refs/remotes/{r}/{}", self.name),
            None => format!("refs/heads/{}", self.name),
        }
    }
}

impl std::fmt::Display for Branch {
    /// As git shows it: `feature/x`, or `origin/feature/x`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.remote {
            Some(r) => write!(f, "{r}/{}", self.name),
            None => f.write_str(&self.name),
        }
    }
}

/// The marks the user put on a repository's branches, by branch name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchMarks {
    /// The branches work is merged into, such as `master` and `testing`.
    /// `None` until the user picks: the remote's default branch stands in.
    pub main: Option<Vec<String>>,
    /// Branches never to delete. Main branches aren't deleted either.
    pub keep: Vec<String>,
}

/// A branch, and where it stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchInfo {
    pub branch: Branch,
    /// The commit it points at (full id). Deleting it checks it is still there.
    pub commit: String,
    /// When its newest commit was made, in seconds since the epoch.
    pub time: i64,
    /// Its newest commit's subject.
    pub subject: String,
    /// The working tree that has it checked out (a local branch only).
    pub worktree: Option<PathBuf>,
    /// Uncommitted changes in that working tree; `None` when it has none
    /// checked out, its folder is gone, or git could not tell.
    pub changes: Option<usize>,
    /// The main branches that have all of its commits, here or on the
    /// remote each tracks.
    pub merged_into: Vec<String>,
    /// How many of its commits are in no main branch.
    pub unmerged: usize,
}

/// How a local branch stands, for deleting it with the worktree that has it
/// checked out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchStanding {
    /// The commit it points at (full id). It is deleted only while there.
    pub commit: String,
    /// Marked main, or never to delete.
    pub kept: bool,
    /// How many of its commits are in no main branch; `None` when there is
    /// no main branch to measure it against.
    pub unmerged: Option<usize>,
    /// The main branches it was measured against.
    pub mains: Vec<String>,
}

/// How the commits checked out in a working tree stand against the main
/// branches (see [`Repo::unmerged`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unmerged {
    /// How many of them are in no main branch.
    pub commits: usize,
    /// The main branches they were measured against.
    pub mains: Vec<String>,
}

/// A repository's branches, for the Branches dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchList {
    /// Local branches, then each remote's; the newest first within each.
    pub branches: Vec<BranchInfo>,
    /// The main branches the others were measured against.
    pub mains: Vec<String>,
}

/// A line of `git for-each-ref` output, as [`Repo::branch_list`] asks for it.
#[derive(Debug, PartialEq, Eq)]
struct RefLine {
    branch: Branch,
    commit: String,
    time: i64,
    /// The full ref name of the branch it tracks; empty when none.
    upstream: String,
    subject: String,
}

impl Repo {
    /// The branches, local and the remotes' (as of the last fetch), and how
    /// they stand against the main branches: `mains`, or when `None` the
    /// remote's default branch (`origin/HEAD`), else `main` or `master`.
    /// Uncommitted changes are counted in all working trees at once.
    pub fn branch_list(&self, mains: Option<&[String]>) -> Result<BranchList, String> {
        if let Some(out) = self.on_host(GitOp::BranchList(mains.map(<[String]>::to_vec)), Err) {
            return out;
        }
        let dir = &self.worktree;
        let (refs, defaults) = read_refs(dir)?;
        let worktrees = Branches::parse("", &git(dir, &["worktree", "list", "--porcelain"])?).worktrees;
        let mains = match mains {
            Some(m) => m.to_vec(),
            None => default_mains(&defaults, &refs),
        };

        // Which branches each main branch (here and on its remote) has whole.
        let main_refs = main_refs(&mains, &refs);
        let mut merged_into: HashMap<String, Vec<String>> = HashMap::new();
        for (main, refname) in &main_refs {
            let merged = format!("--merged={refname}");
            let out = git(dir, &["for-each-ref", "--format=%(refname)", &merged, "refs/heads", "refs/remotes"])?;
            for line in out.lines() {
                let into = merged_into.entry(line.trim().to_owned()).or_default();
                if !into.contains(main) {
                    into.push(main.clone());
                }
            }
        }
        // The commits of any branch that are behind no main branch, with
        // their parents, to tell each branch's.
        let outside = if main_refs.is_empty() {
            String::new()
        } else {
            let mut args = vec!["rev-list", "--parents", "--branches", "--remotes", "--not"];
            args.extend(main_refs.iter().map(|(_, refname)| refname.as_str()));
            git(dir, &args)?
        };
        let graph = parse_parents(&outside);
        // A branch that has some may still be merged: by its changes. Asked
        // per tip, which a branch and its remote copy often share; the
        // merges among them are looked at once for all.
        let changed = if graph.values().any(|parents| parents.len() > 1) {
            changed_merges(dir, &["--branches", "--remotes"], &main_refs)?
        } else {
            HashSet::new()
        };
        let mut tips: Vec<(&str, usize)> = Vec::new();
        for r in &refs {
            let behind_none = reachable(&graph, &r.commit);
            if !behind_none.is_empty() && !tips.iter().any(|(tip, _)| *tip == r.commit) {
                tips.push((&r.commit, behind_none.iter().filter(|id| changed.contains(**id)).count()));
            }
        }
        let own = own_of_tips(dir, &tips, &mains, &main_refs)?;

        // Uncommitted changes, in every working tree at once.
        let checked_out: Vec<(&str, &PathBuf, bool)> = worktrees
            .iter()
            .filter_map(|w| match &w.head {
                Some(Head::Branch(b)) => Some((b.as_str(), &w.path, w.prunable)),
                _ => None,
            })
            .collect();
        let changes: Vec<Option<usize>> = std::thread::scope(|s| {
            let counts: Vec<_> = checked_out
                .iter()
                .map(|&(_, path, gone)| s.spawn(move || if gone { None } else { super::changes_at(path).ok() }))
                .collect();
            counts.into_iter().map(|c| c.join().ok().flatten()).collect()
        });

        let mut branches: Vec<BranchInfo> = refs
            .into_iter()
            .map(|r| {
                let at = match r.branch.remote {
                    None => checked_out.iter().position(|(b, ..)| *b == r.branch.name),
                    Some(_) => None,
                };
                let own = own.get(&r.commit);
                BranchInfo {
                    worktree: at.map(|i| checked_out[i].1.clone()),
                    changes: at.and_then(|i| changes[i]),
                    merged_into: match own {
                        Some(own) => own.into.clone(),
                        None => merged_into.remove(&r.branch.refname()).unwrap_or_default(),
                    },
                    unmerged: own.map_or(0, |own| own.commits),
                    commit: r.commit,
                    time: r.time,
                    subject: r.subject,
                    branch: r.branch,
                }
            })
            .collect();
        // Local ones (no remote) first; the newest first.
        branches.sort_by(|a, b| {
            (&a.branch.remote, b.time, &a.branch.name).cmp(&(&b.branch.remote, a.time, &b.branch.name))
        });
        Ok(BranchList { branches, mains })
    }

    /// How the local branch `name` stands against the main branches (the
    /// marked ones, else the default), measured as [`Repo::branch_list`]
    /// does. Fails when the marks can't be read: a branch never to delete
    /// would not be known.
    pub fn branch_standing(&self, name: &str) -> Result<BranchStanding, String> {
        if let Some(out) = self.on_host(GitOp::BranchStanding(name.to_owned()), Err) {
            return out;
        }
        let marks = self.branch_marks()?;
        let dir = &self.worktree;
        let (refs, defaults) = read_refs(dir)?;
        let branch = Branch { remote: None, name: name.to_owned() };
        let Some(tip) = refs.iter().find(|r| r.branch == branch) else {
            return Err(format!("There is no branch {name}."));
        };
        let mains = marks.main.unwrap_or_else(|| default_mains(&defaults, &refs));
        let kept = mains.iter().chain(&marks.keep).any(|m| m == name);
        let main_refs = main_refs(&mains, &refs);
        let unmerged =
            if main_refs.is_empty() { None } else { Some(count_outside(dir, name, &tip.commit, &main_refs)?) };
        Ok(BranchStanding { commit: tip.commit.clone(), kept, unmerged, mains })
    }

    /// How many of the commits checked out here are in no main branch (the
    /// marked ones, else the default), measured as [`Repo::branch_list`]
    /// does. `None` when there is no main branch to measure them against,
    /// or no commit yet.
    pub fn unmerged(&self) -> Result<Option<Unmerged>, String> {
        if let Some(out) = self.on_host(GitOp::Unmerged, Err) {
            return out;
        }
        let marks = self.branch_marks()?;
        let dir = &self.worktree;
        let (refs, defaults) = read_refs(dir)?;
        let mains = marks.main.unwrap_or_else(|| default_mains(&defaults, &refs));
        let main_refs = main_refs(&mains, &refs);
        // A branch without a commit yet (a new one, made with nothing on it)
        // is no ref.
        let unborn = match self.head() {
            Some(Head::Branch(name)) => !refs.iter().any(|r| r.branch.remote.is_none() && r.branch.name == name),
            Some(Head::Detached(_)) => false,
            None => true,
        };
        if main_refs.is_empty() || unborn {
            return Ok(None);
        }
        let commits = count_outside(dir, "HEAD", "HEAD", &main_refs)?;
        Ok(Some(Unmerged { commits, mains }))
    }

    /// A fingerprint of what [`Repo::unmerged`] goes by: where the refs
    /// point (see [`Repo::ref_stamp`]), and which branches are marked main.
    /// While it stays the same, so does the answer. It only reads files.
    pub fn unmerged_stamp(&self) -> u64 {
        if let Some(out) = self.on_host(GitOp::UnmergedStamp, |_| 0) {
            return out;
        }
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.ref_stamp().hash(&mut h);
        std::fs::read(self.marks_file()).ok().hash(&mut h);
        h.finish()
    }

    fn marks_file(&self) -> PathBuf {
        self.common_dir.join(MARKS_FILE)
    }

    /// The marks on the repository's branches.
    pub fn branch_marks(&self) -> Result<BranchMarks, String> {
        if let Some(out) = self.on_host_quick(GitOp::BranchMarks, Err) {
            return out;
        }
        let path = self.marks_file();
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("Could not read the branch marks in {}: {e}", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(BranchMarks::default()),
            Err(e) => Err(format!("Could not read the branch marks in {}: {e}", path.display())),
        }
    }

    /// Saves the marks on the repository's branches; none leave no file.
    pub fn set_branch_marks(&self, marks: &BranchMarks) -> Result<(), String> {
        if let Some(out) = self.on_host_quick(GitOp::SetBranchMarks(marks.clone()), Err) {
            return out;
        }
        let path = self.marks_file();
        let failed = |e: std::io::Error| format!("Could not save the branch marks in {}: {e}", path.display());
        if *marks == BranchMarks::default() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(failed(e)),
                _ => Ok(()),
            };
        }
        let json = serde_json::to_vec_pretty(marks).map_err(|e| e.to_string())?;
        // Written whole beside it, then put in its place: a crash leaves the
        // old marks or the new ones, never half of them.
        let fresh = self.common_dir.join(format!("{MARKS_FILE}.new"));
        std::fs::write(&fresh, json).and_then(|()| std::fs::rename(&fresh, &path)).map_err(failed)
    }

    /// Deletes these branches, each only while it still points at the
    /// commit given with it (as listed): local ones here, and the remotes'
    /// on their remote. A remote branch the remote no longer has, or of a
    /// remote that is gone, is only forgotten here. Goes on past a branch
    /// that fails, then says what went wrong with each.
    pub fn delete_branches(&self, branches: &[(Branch, String)]) -> Result<(), String> {
        if let Some(out) = self.on_host(GitOp::DeleteBranches(branches.to_vec()), Err) {
            return out;
        }
        let dir = &self.worktree;
        let mut errors = Vec::new();
        let local: Vec<&(Branch, String)> = branches.iter().filter(|(b, _)| b.remote.is_none()).collect();
        if !local.is_empty() {
            let tips = tips(dir, "refs/heads/")?;
            let mut names = Vec::new();
            for (b, commit) in local {
                match tips.get(&b.refname()) {
                    // Gone already.
                    None => {}
                    Some(now) if now != commit => {
                        errors.push(format!("{b} changed since it was listed, so it was kept."))
                    }
                    Some(_) => names.push(b.name.as_str()),
                }
            }
            for batch in batches(&names, |n| n.len()) {
                let mut args = vec!["branch", "-D", "--"];
                args.extend(batch);
                if let Err(e) = git_each(dir, &args) {
                    errors.push(e);
                }
            }
        }
        let configured: Vec<String> =
            git(dir, &["remote"])?.lines().map(str::trim).filter(|r| !r.is_empty()).map(Into::into).collect();
        let mut remotes: Vec<&str> = branches.iter().filter_map(|(b, _)| b.remote.as_deref()).collect();
        remotes.sort_unstable();
        remotes.dedup();
        for remote in remotes {
            let these: Vec<(&str, &str)> = branches
                .iter()
                .filter(|(b, _)| b.remote.as_deref() == Some(remote))
                .map(|(b, commit)| (b.name.as_str(), commit.as_str()))
                .collect();
            let done = if configured.iter().any(|r| r == remote) {
                delete_on_remote(dir, remote, &these)
            } else {
                // Left from a remote no longer set up: nothing to reach.
                forget_remote_branches(dir, remote, these.iter().map(|(n, _)| *n))
            };
            if let Err(e) = done {
                errors.push(e);
            }
        }
        if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
    }
}

/// The ref format [`parse_refs`] reads.
const REF_FORMAT: &str =
    "--format=%(refname)%1f%(symref)%1f%(objectname)%1f%(committerdate:unix)%1f%(upstream)%1f%(subject)";

/// The branches, local and the remotes', and each remote's default branch
/// as `(remote, branch name)`.
type Refs = (Vec<RefLine>, Vec<(String, String)>);

/// Reads the [`Refs`] of the repository `dir` is in.
fn read_refs(dir: &Path) -> Result<Refs, String> {
    let remotes: Vec<String> =
        git(dir, &["remote"])?.lines().map(str::trim).filter(|r| !r.is_empty()).map(Into::into).collect();
    Ok(parse_refs(&git(dir, &["for-each-ref", REF_FORMAT, "refs/heads", "refs/remotes"])?, &remotes))
}

/// Where each ref under `prefix` (such as `refs/heads/`) points, by full name.
fn tips(dir: &Path, prefix: &str) -> Result<HashMap<String, String>, String> {
    let out = git(dir, &["for-each-ref", "--format=%(refname)%1f%(objectname)", prefix])?;
    Ok(out.lines().filter_map(|l| l.split_once('\u{1f}')).map(|(r, c)| (r.to_owned(), c.trim().to_owned())).collect())
}

/// Deletes the branches `names` (each with the commit it must still be at)
/// on `remote`. git refuses the whole push when one of them is gone there
/// already, so those are only forgotten here. One that moved there since
/// it was fetched is kept: its new commits were never seen.
fn delete_on_remote(dir: &Path, remote: &str, names: &[(&str, &str)]) -> Result<(), String> {
    let heads = git_remote(dir, &["ls-remote", "--heads", "--", remote])
        .map_err(|e| format!("Could not reach {remote}, so its branches were left as they are.\n{e}"))?;
    let there: HashMap<&str, &str> = heads
        .lines()
        .filter_map(|l| {
            let (commit, refname) = l.split_once('\t')?;
            Some((refname.trim().strip_prefix("refs/heads/")?, commit.trim()))
        })
        .collect();
    let mut errors = Vec::new();
    let mut gone = Vec::new();
    let mut delete = Vec::new();
    for &(name, commit) in names {
        match there.get(name) {
            None => gone.push(name),
            Some(now) if now != &commit => {
                errors.push(format!("{remote}/{name} changed on {remote} since it was fetched, so it was kept."))
            }
            // Full ref names, so a tag of the same name is left alone; the
            // lease keeps it if it moves before the push gets there.
            Some(_) => {
                delete.push((format!("--force-with-lease=refs/heads/{name}:{commit}"), format!(":refs/heads/{name}")))
            }
        }
    }
    if let Err(e) = forget_remote_branches(dir, remote, gone.into_iter()) {
        errors.push(e);
    }
    for batch in batches(&delete, |(lease, spec)| lease.len() + spec.len() + 1) {
        let mut args: Vec<&str> = batch.iter().map(|(lease, _)| lease.as_str()).collect();
        args.insert(0, "push");
        args.extend(["--", remote]);
        args.extend(batch.iter().map(|(_, spec)| spec.as_str()));
        if let Err(e) = git_remote_each(dir, &args) {
            errors.push(e);
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

/// Deletes the remote-tracking branches `names` of `remote` here only.
fn forget_remote_branches<'a>(dir: &Path, remote: &str, names: impl Iterator<Item = &'a str>) -> Result<(), String> {
    let tracking: Vec<String> = names.map(|n| format!("{remote}/{n}")).collect();
    let mut errors = Vec::new();
    for batch in batches(&tracking, String::len) {
        let mut args = vec!["branch", "-D", "-r", "--"];
        args.extend(batch.iter().map(String::as_str));
        if let Err(e) = git_each(dir, &args) {
            errors.push(e);
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

/// `items` in runs whose arguments, `len` long each, stay within
/// [`MAX_ARGS_LEN`] together, so every git command line fits on Windows.
fn batches<T>(items: &[T], len: impl Fn(&T) -> usize) -> Vec<&[T]> {
    let mut out = Vec::new();
    let (mut start, mut total) = (0, 0);
    for (i, item) in items.iter().enumerate() {
        // A space, or quotes, around each.
        let n = len(item) + 3;
        if i > start && total + n > MAX_ARGS_LEN {
            out.push(&items[start..i]);
            (start, total) = (i, 0);
        }
        total += n;
    }
    if start < items.len() {
        out.push(&items[start..]);
    }
    out
}

/// How many commits of `rev` (called `name`) are in none of `main_refs`.
fn count_outside(dir: &Path, name: &str, rev: &str, main_refs: &[(String, String)]) -> Result<usize, String> {
    let mut args = vec!["rev-list", "--parents", rev, "--not"];
    args.extend(main_refs.iter().map(|(_, refname)| refname.as_str()));
    let behind_none = git(dir, &args)?;
    let graph = parse_parents(&behind_none);
    if graph.is_empty() {
        return Ok(0);
    }
    let merges =
        if graph.values().any(|parents| parents.len() > 1) { changed_merges(dir, &[rev], main_refs)?.len() } else { 0 };
    Ok(count_changes(dir, name, rev, main_refs)? + merges)
}

/// How many commits of `rev` (called `name`), merges aside, hold a change
/// that none of `main_refs` has.
///
/// A commit behind no main ref is still a main ref's when that made the
/// same change in a commit of its own. git compares the changes
/// (`--cherry-pick`) of the two sides of a range per main ref. What is
/// behind both ends of a range is on neither side, which leaves the commits
/// of `rev` that are behind no main ref on one side, and what the main refs
/// have besides on the other. To git, commits that change nothing are all
/// the same change.
fn count_changes(dir: &Path, name: &str, rev: &str, main_refs: &[(String, String)]) -> Result<usize, String> {
    let ranges: Vec<String> = main_refs.iter().map(|(_, refname)| format!("{refname}...{rev}")).collect();
    let mut args = vec!["rev-list", "--count", "--cherry-pick", "--right-only", "--no-merges"];
    args.extend(ranges.iter().map(String::as_str));
    let count = git(dir, &args)?;
    count.trim().parse().map_err(|_| format!("git counted the commits of {name} as {count:?}"))
}

/// The merges behind `revs` and none of `main_refs` that changed something
/// themselves, such as a conflict settled by hand. A merge has no change of
/// its own to compare with a main ref's commits (see [`count_changes`]), so
/// these count and the others don't.
///
/// What a merge changed is what differs from all of its parents at once
/// (`--cc`): nothing in one git made alone.
fn changed_merges(dir: &Path, revs: &[&str], main_refs: &[(String, String)]) -> Result<HashSet<String>, String> {
    let mut args = vec!["-c", "log.showSignature=false", "log", "--merges", "--cc", "--unified=0"];
    args.extend(["--no-color", "--no-ext-diff", "--no-textconv", "--format=%x01%H"]);
    args.extend(revs);
    args.push("--not");
    args.extend(main_refs.iter().map(|(_, refname)| refname.as_str()));
    // A mark and its id per merge, then what it changed.
    let merges = git(dir, &args)?;
    Ok(merges
        .split('\u{1}')
        .filter_map(|merge| merge.split_once('\n'))
        .filter(|(_, changed)| !changed.trim().is_empty())
        .map(|(id, _)| id.trim().to_owned())
        .collect())
}

/// What [`Repo::branch_list`] says of a branch whose tip is behind no main
/// ref.
struct Own {
    /// How many of its commits are in no main branch.
    commits: usize,
    /// When none: the main branches that have all of them.
    into: Vec<String>,
}

/// The [`Own`] of each of `tips` (a commit, and how many merges that
/// changed something themselves are among its commits behind no main ref),
/// asked of git a few at once.
fn own_of_tips(
    dir: &Path,
    tips: &[(&str, usize)],
    mains: &[String],
    main_refs: &[(String, String)],
) -> Result<HashMap<String, Own>, String> {
    let own_of = |tip: &str, merges: usize| -> Result<Own, String> {
        let commits = count_changes(dir, tip, tip, main_refs)? + merges;
        let mut into = Vec::new();
        if commits == 0 {
            // Merged by its changes: into which, each main branch on its own.
            for main in mains {
                let its: Vec<(String, String)> = main_refs.iter().filter(|(of, _)| of == main).cloned().collect();
                if !its.is_empty() && count_outside(dir, tip, tip, &its)? == 0 {
                    into.push(main.clone());
                }
            }
        }
        Ok(Own { commits, into })
    };
    let own_of = &own_of;
    let mut own = HashMap::new();
    for some in tips.chunks(TIPS_AT_ONCE) {
        let read: Vec<Result<Own, String>> = std::thread::scope(|s| {
            let threads: Vec<_> = some.iter().map(|&(tip, merges)| s.spawn(move || own_of(tip, merges))).collect();
            threads.into_iter().map(super::joined).collect()
        });
        for (&(tip, _), its) in some.iter().zip(read) {
            own.insert(tip.to_owned(), its?);
        }
    }
    Ok(own)
}

/// The refs that measure the others for each main branch: the main branch
/// here and the remote branch it tracks; without one here, its copy on
/// `origin`, else on another remote. As `(main name, full ref name)`.
fn main_refs(mains: &[String], refs: &[RefLine]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for main in mains {
        let copies: Vec<&RefLine> = refs.iter().filter(|r| &r.branch.name == main).collect();
        match copies.iter().find(|r| r.branch.remote.is_none()) {
            Some(local) => {
                out.push((main.clone(), local.branch.refname()));
                if refs.iter().any(|r| r.branch.remote.is_some() && r.branch.refname() == local.upstream) {
                    out.push((main.clone(), local.upstream.clone()));
                }
            }
            None => {
                let remote = copies.iter().find(|r| r.branch.remote.as_deref() == Some("origin")).or(copies.first());
                out.extend(remote.map(|r| (main.clone(), r.branch.refname())));
            }
        }
    }
    out
}

/// Parses `for-each-ref` output in the format [`REF_FORMAT`] asks for: the
/// branches, and each remote's default branch (its `HEAD`).
fn parse_refs(out: &str, remotes: &[String]) -> Refs {
    let mut refs = Vec::new();
    let mut defaults = Vec::new();
    for line in out.lines() {
        let mut f = line.split('\u{1f}');
        let (Some(refname), Some(symref), Some(commit), Some(time), Some(upstream)) =
            (f.next(), f.next(), f.next(), f.next(), f.next())
        else {
            continue;
        };
        let subject = f.next().unwrap_or("").to_owned();
        let Some(branch) = branch_of(refname, remotes) else { continue };
        if !symref.is_empty() {
            // `origin/HEAD`: which branch the remote starts clones on.
            if let (Some(remote), Some(Branch { remote: Some(r), name })) = (branch.remote, branch_of(symref, remotes))
                && r == remote
            {
                defaults.push((remote, name));
            }
            continue;
        }
        refs.push(RefLine {
            branch,
            commit: commit.to_owned(),
            time: time.parse().unwrap_or(0),
            upstream: upstream.to_owned(),
            subject,
        });
    }
    (refs, defaults)
}

/// The branch a full ref name stands for. A remote's is split off at the
/// longest remote name that fits, since branch names (and rarely remote
/// names) have slashes.
fn branch_of(refname: &str, remotes: &[String]) -> Option<Branch> {
    if let Some(name) = refname.strip_prefix("refs/heads/") {
        return Some(Branch { remote: None, name: name.to_owned() });
    }
    let rest = refname.strip_prefix("refs/remotes/")?;
    let remote = remotes
        .iter()
        .filter(|r| rest.strip_prefix(r.as_str()).is_some_and(|n| n.starts_with('/')))
        .max_by_key(|r| r.len())
        .map(String::as_str)
        .or_else(|| rest.split_once('/').map(|(r, _)| r))?;
    let name = rest[remote.len() + 1..].to_owned();
    Some(Branch { remote: Some(remote.to_owned()), name })
}

/// The main branch when none were picked: the default branch of `origin`
/// (or else of another remote), else `main` or `master`.
fn default_mains(defaults: &[(String, String)], refs: &[RefLine]) -> Vec<String> {
    let remote = defaults.iter().find(|(r, _)| r == "origin").or(defaults.first());
    if let Some((_, name)) = remote {
        return vec![name.clone()];
    }
    ["main", "master"].into_iter().filter(|n| refs.iter().any(|r| r.branch.name == *n)).map(Into::into).collect()
}

/// Parses `git rev-list --parents`: each commit and its parents.
fn parse_parents(out: &str) -> HashMap<&str, Vec<&str>> {
    out.lines()
        .filter_map(|l| {
            let mut ids = l.split_whitespace();
            Some((ids.next()?, ids.collect()))
        })
        .collect()
}

/// The commits of `graph` that can be reached from `tip`, following parents.
fn reachable<'a>(graph: &HashMap<&'a str, Vec<&'a str>>, tip: &'a str) -> HashSet<&'a str> {
    let mut seen = HashSet::new();
    let mut stack = vec![tip];
    while let Some(id) = stack.pop() {
        if let Some(parents) = graph.get(id)
            && seen.insert(id)
        {
            stack.extend(parents.iter().copied());
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::super::diff::tests::{real_dir, repo, run, write};
    use super::*;

    fn remotes(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    fn local(name: &str) -> Branch {
        Branch { remote: None, name: name.into() }
    }

    fn remote(r: &str, name: &str) -> Branch {
        Branch { remote: Some(r.into()), name: name.into() }
    }

    #[test]
    fn names_branches() {
        let rs = remotes(&["origin", "my/fork"]);
        assert_eq!(branch_of("refs/heads/feature/x", &rs), Some(local("feature/x")));
        assert_eq!(branch_of("refs/remotes/origin/feature/x", &rs), Some(remote("origin", "feature/x")));
        assert_eq!(branch_of("refs/remotes/my/fork/main", &rs), Some(remote("my/fork", "main")));
        // A remote since removed: up to the first slash.
        assert_eq!(branch_of("refs/remotes/old/main", &rs), Some(remote("old", "main")));
        assert_eq!(branch_of("refs/tags/v1", &rs), None);
        assert_eq!(remote("origin", "feature/x").to_string(), "origin/feature/x");
        assert_eq!(remote("origin", "feature/x").refname(), "refs/remotes/origin/feature/x");
    }

    #[test]
    fn parses_refs_and_remote_defaults() {
        let out = "refs/heads/main\u{1f}\u{1f}aaa\u{1f}100\u{1f}refs/remotes/origin/main\u{1f}first\n\
                   refs/remotes/origin/HEAD\u{1f}refs/remotes/origin/main\u{1f}aaa\u{1f}100\u{1f}\u{1f}first\n\
                   refs/remotes/origin/main\u{1f}\u{1f}aaa\u{1f}100\u{1f}\u{1f}first\n\
                   refs/heads/odd\u{1f}\u{1f}bbb\u{1f}200\u{1f}\u{1f}a \u{1f} in it\n";
        let (refs, defaults) = parse_refs(out, &remotes(&["origin"]));
        let names: Vec<String> = refs.iter().map(|r| r.branch.to_string()).collect();
        assert_eq!(names, ["main", "origin/main", "odd"]);
        assert_eq!(defaults, vec![("origin".to_owned(), "main".to_owned())]);
        assert_eq!(refs[0].upstream, "refs/remotes/origin/main");
        assert_eq!((refs[2].time, refs[2].subject.as_str()), (200, "a "), "the subject up to a separator");
        assert_eq!(default_mains(&defaults, &refs), ["main"]);
        // No remote default: main or master, when there is one.
        assert_eq!(default_mains(&[], &refs), ["main"]);
        assert!(default_mains(&[], &refs[2..]).is_empty());
    }

    fn ref_line(branch: Branch, upstream: &str) -> RefLine {
        RefLine { branch, commit: String::new(), time: 0, upstream: upstream.into(), subject: String::new() }
    }

    #[test]
    fn mains_count_here_and_on_the_remote_they_track() {
        let refs = [
            ref_line(local("master"), "refs/remotes/origin/master"),
            ref_line(remote("origin", "master"), ""),
            ref_line(remote("fork", "master"), ""),
            ref_line(remote("fork", "testing"), ""),
            ref_line(remote("origin", "testing"), ""),
            ref_line(remote("fork", "only-fork"), ""),
            // Tracks a branch that is gone.
            ref_line(local("next"), "refs/remotes/origin/next"),
        ];
        let mains = remotes(&["master", "testing", "only-fork", "next", "missing"]);
        let found: Vec<String> = main_refs(&mains, &refs).into_iter().map(|(_, r)| r).collect();
        assert_eq!(
            found,
            [
                "refs/heads/master",
                "refs/remotes/origin/master",
                // Not here: origin's copy, though fork's comes first.
                "refs/remotes/origin/testing",
                "refs/remotes/fork/only-fork",
                "refs/heads/next",
            ]
        );
    }

    #[test]
    fn long_lists_go_in_batches() {
        let names: Vec<String> = (0..1000).map(|i| format!("feature/a-reasonably-long-branch-name-{i:04}")).collect();
        let runs = batches(&names, String::len);
        assert!(runs.len() > 1);
        assert_eq!(runs.iter().map(|r| r.len()).sum::<usize>(), names.len(), "every name, once");
        assert!(runs.iter().all(|r| r.iter().map(|n| n.len() + 3).sum::<usize>() <= MAX_ARGS_LEN));
        assert_eq!(batches(&names[..3], String::len).len(), 1);
        assert!(batches(&names[..0], String::len).is_empty());
        // One too long on its own still goes, alone.
        let huge = ["x".repeat(MAX_ARGS_LEN * 2), "y".into()];
        assert_eq!(batches(&huge, String::len).len(), 2);
    }

    #[test]
    fn counts_commits_outside_the_mains() {
        // c3 -> c2 -> c1 (c1's parent m is in a main); merge -> c2, x.
        let out = "c3 c2\nc2 c1\nc1 m\nmerge c2 x\nx m\n";
        let graph = parse_parents(out);
        assert_eq!(reachable(&graph, "c3").len(), 3);
        assert_eq!(reachable(&graph, "c1").len(), 1);
        assert_eq!(reachable(&graph, "merge").len(), 4);
        assert_eq!(reachable(&graph, "m").len(), 0, "in a main");
    }

    #[test]
    fn marks_are_saved_in_the_shared_git_dir() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repo {
            machine: Default::default(),
            worktree: dir.path().into(),
            git_dir: dir.path().into(),
            common_dir: dir.path().into(),
        };
        assert_eq!(repo.branch_marks().unwrap(), BranchMarks::default());
        let marks = BranchMarks { main: Some(vec!["master".into(), "testing".into()]), keep: vec!["old".into()] };
        repo.set_branch_marks(&marks).unwrap();
        assert_eq!(repo.branch_marks().unwrap(), marks);
        repo.set_branch_marks(&BranchMarks::default()).unwrap();
        assert!(!repo.marks_file().exists(), "no marks leave no file");
        std::fs::write(repo.marks_file(), "{").unwrap();
        assert!(repo.branch_marks().is_err(), "a broken file is an error, not no marks");
    }

    /// Merged state, uncommitted changes and deleting, with git.
    #[test]
    fn lists_and_deletes_branches_with_git() {
        let Some((dir, repo)) = repo() else { return eprintln!("git not available; skipping") };
        // A change each: to git, commits that change nothing are all the
        // same change, so those of one branch would be in any other.
        let commit = |msg: &str| {
            write(&repo, &format!("{msg}.txt"), msg);
            run(&repo, &["add", "-A"]);
            run(&repo, &["commit", "-q", "-m", msg]);
        };
        commit("first");
        run(&repo, &["branch", "testing"]);
        run(&repo, &["switch", "-q", "-c", "done"]);
        commit("done");
        run(&repo, &["switch", "-q", "testing"]);
        run(&repo, &["merge", "-q", "--ff-only", "done"]);
        run(&repo, &["switch", "-q", "-c", "wip", "main"]);
        commit("wip 1");
        commit("wip 2");
        run(&repo, &["switch", "-q", "main"]);
        let other = real_dir(dir.path()).join("app-wip");
        run(&repo, &["worktree", "add", "-q", &other.to_string_lossy(), "wip"]);
        std::fs::write(other.join("new.txt"), "x").unwrap();

        let find =
            |list: &BranchList, name: &str| list.branches.iter().find(|b| b.branch.name == name).cloned().unwrap();
        // No remote: main stands in.
        let list = repo.branch_list(None).unwrap();
        assert_eq!(list.mains, ["main"]);
        let (done, wip) = (find(&list, "done"), find(&list, "wip"));
        assert_eq!((done.unmerged, done.merged_into.len()), (1, 0));
        assert_eq!(wip.unmerged, 2);
        assert!(super::super::same_path(wip.worktree.as_deref().unwrap(), &other));
        assert_eq!(wip.changes, Some(1));
        assert_eq!(find(&list, "main").changes, Some(0));

        let mains = ["main".to_owned(), "testing".to_owned()];
        let list = repo.branch_list(Some(&mains)).unwrap();
        let done = find(&list, "done");
        assert_eq!((done.unmerged, done.merged_into.as_slice()), (0, &["testing".to_owned()][..]));
        assert_eq!(find(&list, "wip").unmerged, 2);
        let at = |b: &BranchInfo| (b.branch.clone(), b.commit.clone());

        // Moved since it was listed: kept.
        let seen = at(&done);
        run(&repo, &["branch", "-f", "done", "main"]);
        let err = repo.delete_branches(std::slice::from_ref(&seen)).unwrap_err();
        assert!(err.contains("done changed since it was listed"), "{err}");
        run(&repo, &["branch", "-f", "done", &seen.1]);
        repo.delete_branches(&[seen]).unwrap();

        // Checked out: git refuses each, and every refusal is told.
        let list = repo.branch_list(None).unwrap();
        let err = repo.delete_branches(&[at(&find(&list, "main")), at(&find(&list, "wip"))]).unwrap_err();
        assert!(err.contains("'main'") && err.contains("'wip'"), "{err}");
        let names: Vec<String> =
            repo.branch_list(None).unwrap().branches.iter().map(|b| b.branch.name.clone()).collect();
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(!names.contains(&"done".to_owned()));
    }

    /// How a worktree's branch stands, and deleting it once the worktree,
    /// the one the `Repo` was found in, is gone.
    #[test]
    fn deletes_the_branch_of_a_removed_worktree_with_git() {
        let Some((dir, repo)) = repo() else { return eprintln!("git not available; skipping") };
        run(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let path = |name: &str| dir.path().join(format!("app-{name}"));
        for name in ["done", "wip", "old"] {
            run(&repo, &["worktree", "add", "-q", "-b", name, &path(name).to_string_lossy()]);
        }
        let wip = Repo::discover(&path("wip")).unwrap();
        run(&wip, &["commit", "-q", "--allow-empty", "-m", "wip 1"]);
        run(&wip, &["commit", "-q", "--allow-empty", "-m", "wip 2"]);
        repo.set_branch_marks(&BranchMarks { main: None, keep: vec!["old".into()] }).unwrap();

        let done = Repo::discover(&path("done")).unwrap();
        let standing = done.branch_standing("done").unwrap();
        assert_eq!((standing.kept, standing.unmerged), (false, Some(0)), "no commits of its own");
        assert_eq!(standing.mains, ["main"]);
        assert_eq!(wip.branch_standing("wip").unwrap().unmerged, Some(2));
        assert!(repo.branch_standing("old").unwrap().kept);
        assert!(repo.branch_standing("main").unwrap().kept, "the default main branch is kept");
        assert!(repo.branch_standing("nope").is_err());

        done.remove_worktree(&path("done"), false).unwrap();
        done.at_main_worktree().delete_branches(&[(local("done"), standing.commit)]).unwrap();
        assert_eq!(run(&repo, &["branch", "--list", "done"]).trim(), "");

        // No main branch to measure against.
        repo.set_branch_marks(&BranchMarks { main: Some(Vec::new()), keep: Vec::new() }).unwrap();
        assert_eq!(wip.branch_standing("wip").unwrap().unmerged, None);
        // Marks that can't be read.
        std::fs::write(repo.marks_file(), "{").unwrap();
        assert!(wip.branch_standing("wip").is_err());
    }

    /// What a working tree has checked out, against the main branches: its
    /// branch, a commit alone, and a branch with no commit yet.
    #[test]
    fn counts_the_commits_checked_out_that_are_in_no_main_branch_with_git() {
        let Some((dir, repo)) = repo() else { return eprintln!("git not available; skipping") };
        run(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let other = dir.path().join("app-wip");
        run(&repo, &["worktree", "add", "-q", "-b", "wip", &other.to_string_lossy()]);
        let wip = Repo::discover(&other).unwrap();
        let commits = |repo: &Repo| repo.unmerged().unwrap().map(|u| u.commits);
        assert_eq!(repo.unmerged().unwrap(), Some(Unmerged { commits: 0, mains: vec!["main".into()] }));
        assert_eq!(commits(&wip), Some(0), "nothing of its own yet");

        let before = wip.unmerged_stamp();
        assert_eq!(before, wip.unmerged_stamp(), "the same while nothing moves");
        run(&wip, &["commit", "-q", "--allow-empty", "-m", "wip 1"]);
        run(&wip, &["commit", "-q", "--allow-empty", "-m", "wip 2"]);
        assert_ne!(before, wip.unmerged_stamp(), "a commit moves the stamp");
        assert_eq!(commits(&wip), Some(2));
        assert_eq!(commits(&repo), Some(0), "the main branch itself");

        // A commit alone, with no branch.
        run(&wip, &["switch", "-q", "--detach", "HEAD~1"]);
        assert_eq!(commits(&wip), Some(1));
        run(&wip, &["switch", "-q", "wip"]);

        // Merged into another main branch, once it is marked one.
        run(&repo, &["branch", "testing", "wip"]);
        assert_eq!(commits(&wip), Some(2));
        let before = wip.unmerged_stamp();
        let mains = vec!["main".to_owned(), "testing".to_owned()];
        repo.set_branch_marks(&BranchMarks { main: Some(mains.clone()), keep: Vec::new() }).unwrap();
        assert_ne!(before, wip.unmerged_stamp(), "marking a main branch moves the stamp");
        assert_eq!(wip.unmerged().unwrap(), Some(Unmerged { commits: 0, mains }));

        // Merged into main.
        repo.set_branch_marks(&BranchMarks::default()).unwrap();
        assert_eq!(commits(&wip), Some(2));
        run(&repo, &["merge", "-q", "--ff-only", "wip"]);
        assert_eq!(commits(&wip), Some(0));

        // A branch with no commit yet, and no main branch to measure against.
        run(&wip, &["switch", "-q", "--orphan", "empty"]);
        assert_eq!(wip.unmerged().unwrap(), None);
        run(&wip, &["switch", "-q", "wip"]);
        repo.set_branch_marks(&BranchMarks { main: Some(Vec::new()), keep: Vec::new() }).unwrap();
        assert_eq!(wip.unmerged().unwrap(), None);
        // Marks that can't be read.
        std::fs::write(repo.marks_file(), "{").unwrap();
        assert!(wip.unmerged().is_err());
    }

    /// A commit rebased or cherry-picked into a main branch is in it, though
    /// it has another id there. A merge counts by what it changed itself.
    #[test]
    fn a_change_a_main_branch_made_too_is_in_it_with_git() {
        let Some((dir, repo)) = repo() else { return eprintln!("git not available; skipping") };
        let commit = |repo: &Repo, file: &str, text: &str| {
            write(repo, file, text);
            run(repo, &["add", "-A"]);
            run(repo, &["commit", "-q", "-m", file]);
        };
        commit(&repo, "base.txt", "base\n");
        run(&repo, &["branch", "testing"]);
        let other = dir.path().join("app-fix");
        run(&repo, &["worktree", "add", "-q", "-b", "fix", &other.to_string_lossy()]);
        let fix = Repo::discover(&other).unwrap();
        commit(&fix, "fix.txt", "fix\n");
        commit(&fix, "more.txt", "more\n");
        let mains = vec!["main".to_owned(), "testing".to_owned()];
        repo.set_branch_marks(&BranchMarks { main: Some(mains.clone()), keep: Vec::new() }).unwrap();
        let commits = |repo: &Repo| repo.unmerged().unwrap().map(|u| u.commits);
        let listed = |name: &str| {
            let list = repo.branch_list(Some(&mains)).unwrap();
            let b = list.branches.iter().find(|b| b.branch.name == name).unwrap();
            (b.unmerged, b.merged_into.clone())
        };
        assert_eq!(commits(&fix), Some(2));

        // testing goes on, then makes the first change in a commit of its own.
        run(&repo, &["switch", "-q", "testing"]);
        commit(&repo, "theirs.txt", "theirs\n");
        run(&repo, &["cherry-pick", "fix~1"]);
        assert_eq!(commits(&fix), Some(1), "the other is still in none");
        assert_eq!(fix.branch_standing("fix").unwrap().unmerged, Some(1));
        assert_eq!(listed("fix"), (1, Vec::new()));

        // Then the other: all of it is in testing, none of it behind testing.
        run(&repo, &["cherry-pick", "fix"]);
        assert_eq!(run(&repo, &["rev-list", "--count", "fix", "--not", "main", "testing"]).trim(), "2");
        assert_eq!(commits(&fix), Some(0));
        assert_eq!(fix.branch_standing("fix").unwrap().unmerged, Some(0));
        assert_eq!(listed("fix"), (0, vec!["testing".to_owned()]));
        // main made neither.
        repo.set_branch_marks(&BranchMarks::default()).unwrap();
        assert_eq!(commits(&fix), Some(2));
        repo.set_branch_marks(&BranchMarks { main: Some(mains.clone()), keep: Vec::new() }).unwrap();

        // A merge git made alone changed nothing itself.
        run(&repo, &["switch", "-q", "main"]);
        commit(&repo, "main.txt", "main\n");
        run(&fix, &["merge", "-q", "--no-edit", "main"]);
        assert_eq!(run(&fix, &["rev-list", "--count", "--merges", "HEAD", "--not", "main", "testing"]).trim(), "1");
        assert_eq!(commits(&fix), Some(0));
        // It brought main's commit along, which testing has not: merged, but
        // into no main branch alone.
        assert_eq!(listed("fix"), (0, Vec::new()));

        // One with a conflict settled by hand did.
        commit(&repo, "both.txt", "main\n");
        commit(&fix, "both.txt", "fix\n");
        assert_eq!(commits(&fix), Some(1));
        assert!(git(&fix.worktree, &["merge", "-q", "--no-edit", "main"]).is_err(), "a conflict");
        write(&fix, "both.txt", "both\n");
        run(&fix, &["add", "-A"]);
        run(&fix, &["commit", "-q", "-m", "settled"]);
        assert_eq!(commits(&fix), Some(2), "the commit and the merge");
        assert_eq!(fix.branch_standing("fix").unwrap().unmerged, Some(2));
        assert_eq!(listed("fix"), (2, Vec::new()));
    }

    /// A branch merged only into a fork's main branch is not merged.
    #[test]
    fn a_forks_main_does_not_count_with_git() {
        let Some((dir, repo)) = repo() else { return eprintln!("git not available; skipping") };
        for name in ["origin", "fork"] {
            let path = dir.path().join(format!("{name}.git"));
            run(&repo, &["init", "-q", "--bare", &path.to_string_lossy()]);
            run(&repo, &["remote", "add", name, &path.to_string_lossy()]);
        }
        run(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        run(&repo, &["push", "-q", "-u", "origin", "main"]);
        run(&repo, &["switch", "-q", "-c", "feature"]);
        run(&repo, &["commit", "-q", "--allow-empty", "-m", "feature"]);
        run(&repo, &["push", "-q", "fork", "feature:main"]);
        run(&repo, &["switch", "-q", "main"]);
        run(&repo, &["fetch", "-q", "fork"]);

        let list = repo.branch_list(None).unwrap();
        let feature = list.branches.iter().find(|b| b.branch.name == "feature").unwrap();
        assert_eq!((feature.unmerged, feature.merged_into.len()), (1, 0), "{feature:?}");
    }

    /// Deleting a remote's branches, also one the remote no longer has.
    #[test]
    fn deletes_remote_branches_with_git() {
        let Some((dir, repo)) = repo() else { return eprintln!("git not available; skipping") };
        let remote_dir = dir.path().join("remote.git");
        run(&repo, &["init", "-q", "--bare", &remote_dir.to_string_lossy()]);
        run(&repo, &["remote", "add", "origin", &remote_dir.to_string_lossy()]);
        run(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        run(&repo, &["push", "-q", "origin", "main", "main:feat", "main:gone"]);
        run(&repo, &["push", "-q", "origin", "--delete", "gone"]);
        run(&repo, &["fetch", "-q", "origin"]);
        run(&repo, &["update-ref", "refs/remotes/origin/gone", "HEAD"]);
        let listed = |repo: &Repo| -> Vec<String> {
            repo.branch_list(None).unwrap().branches.iter().map(|b| b.branch.to_string()).collect()
        };
        assert!(listed(&repo).contains(&"origin/gone".to_owned()));
        let first = run(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
        let at = |b: Branch| (b, first.clone());

        repo.delete_branches(&[at(remote("origin", "feat")), at(remote("origin", "gone"))]).unwrap();
        assert_eq!(listed(&repo), ["main", "origin/main"]);
        let heads = run(&repo, &["ls-remote", "--heads", "origin"]);
        assert!(!heads.contains("refs/heads/feat"), "{heads}");

        // Someone pushed to it after the last fetch: kept, with its new commit.
        run(&repo, &["push", "-q", "origin", "main:busy"]);
        run(&repo, &["fetch", "-q", "origin"]);
        run(&repo, &["commit", "-q", "--allow-empty", "-m", "theirs"]);
        run(&repo, &["push", "-q", "origin", "HEAD:busy"]);
        let err = repo.delete_branches(&[at(remote("origin", "busy"))]).unwrap_err();
        assert!(err.contains("origin/busy changed on origin since it was fetched"), "{err}");
        assert!(run(&repo, &["ls-remote", "--heads", "origin"]).contains("refs/heads/busy"));

        // Left from a remote that is gone: only forgotten here.
        run(&repo, &["update-ref", "refs/remotes/old/feature", &first]);
        repo.delete_branches(&[at(remote("old", "feature"))]).unwrap();
        assert!(!listed(&repo).contains(&"old/feature".to_owned()));
    }
}
