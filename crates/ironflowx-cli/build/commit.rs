//! The commit a build is of, and the paths to watch so that Cargo runs the build script again when
//! that commit can have moved, and not at a build with no change. `build.rs` and `tests/commit.rs`
//! load this file.
//!
//! Cargo runs a script again when a path that it watches is not there, or is newer than the
//! script's last run; for a directory, when the directory or anything in it is. This file watches
//! exactly only what it knows git to write for a move: HEAD, and the branches under `refs/heads/`.
//! For anything else it gives no list, and the script watches a path that is never there, so that
//! it runs at each build: a build too many, never an old commit. Some moves stay out of reach. A
//! checkout with `core.preferSymlinkRefs`, which git means to drop, can put a link to an older file
//! in the place of HEAD, and Cargo dates a link that it watches by its target. An edit of a `.git`
//! file, or a move of a `.git` link, can point the checkout at another repository. A change by hand
//! under `.git`, as a link in the place of a directory that the script watches, can show Cargo
//! older files.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

/// Runs git with these arguments in the checkout, with no `GIT_` variable: its exit code and its
/// standard output. `None` if git did not run, or a signal stopped it.
pub type Git<'a> = &'a dyn Fn(&[&str]) -> Option<(i32, Vec<u8>)>;

/// Removes each `GIT_` variable of `names` from the environment of `git`. With none, git reads
/// the checkout that holds the directory in which it runs, whatever the build's variables name.
pub fn strip(git: &mut Command, names: impl IntoIterator<Item = OsString>) {
    for name in names {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            git.env_remove(name);
        }
    }
}

/// What the script names, and what it watches.
#[derive(Debug, PartialEq)]
pub struct Read {
    /// The commit HEAD names: `None` outside a checkout, and where HEAD names no commit.
    pub commit: Option<String>,
    /// The paths to watch, in order: none outside a checkout, and `None` where no list follows
    /// each move of the commit, so that the script must run at each build.
    pub watched: Option<Vec<String>>,
}

/// The commit and the paths to watch, with git that runs in `here`.
pub fn read(git: Git, here: &Path) -> Read {
    let listed = match dir(git, "--absolute-git-dir") {
        Ok(Some(own)) => list(git, &own),
        // Outside a checkout, no directory from `here` up holds a `.git`. Where one does, git
        // failed in a checkout, or cannot read it: a reftable repository with a git before 2.45, a
        // checkout of another user (`safe.directory`), or a `.git` on another file system.
        Ok(None) if !under_git(here) => {
            return Read {
                commit: None,
                watched: Some(Vec::new()),
            };
        }
        _ => Err(EachBuild),
    };
    match listed {
        Ok((paths, commit)) => Read {
            commit,
            watched: Some(paths),
        },
        Err(EachBuild) => Read {
            commit: head(git).ok().flatten(),
            watched: None,
        },
    }
}

/// A checkout that this file does not watch exactly.
struct EachBuild;

/// The commit HEAD names; `None` where HEAD names no commit. Where HEAD names no commit,
/// `git rev-parse HEAD` also tries other refs, `refs/tags/HEAD` among them; `git show-ref --verify`
/// reads HEAD alone. With `-q`, it exits 1 where HEAD names no commit. Any other failure of git
/// gives no answer, so that the script runs again.
fn head(git: Git) -> Result<Option<String>, EachBuild> {
    match git(&["show-ref", "--verify", "--hash", "HEAD"]) {
        Some((0, out)) => text(&out).map(Some),
        _ => match git(&["show-ref", "--verify", "-q", "HEAD"]) {
            Some((1, _)) => Ok(None),
            _ => Err(EachBuild),
        },
    }
}

/// Whether `here`, or a directory above it, holds a `.git`, as a checkout does. An error other
/// than "not there" counts as one.
fn under_git(here: &Path) -> bool {
    here.ancestors().any(|dir| {
        !matches!(std::fs::symlink_metadata(dir.join(".git")),
            Err(e) if e.kind() == ErrorKind::NotFound)
    })
}

/// The paths to watch, and then the commit.
fn list(git: Git, own: &str) -> Result<(Vec<String>, Option<String>), EachBuild> {
    let common = dir(git, "--git-common-dir")?.ok_or(EachBuild)?;
    let format = match git(&["rev-parse", "--show-ref-format"]) {
        Some((0, out)) => text(&out)?,
        _ => return Err(EachBuild),
    };
    let (paths, loose) = match format.as_str() {
        // A git before 2.44 prints the option back, and reads only the files format.
        "files" | "--show-ref-format" => files(git, own, &common)?,
        "reftable" => (reftable(git, own, &common)?, false),
        _ => return Err(EachBuild),
    };
    if !paths.iter().all(|path| cargo_names(path)) {
        return Err(EachBuild);
    }
    let mut unique = Vec::new();
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    // The commit comes after the paths, for `unlocked`. A loose ref at the end of the refs from
    // HEAD names a commit: if git names none, it failed to read the ref.
    let commit = head(git)?;
    if loose && commit.is_none() {
        return Err(EachBuild);
    }
    Ok((unique, commit))
}

/// The files format: HEAD and each branch is a file, until `git pack-refs` packs the branch, and
/// `packed-refs` holds no symbolic ref. So the refs from HEAD end at the first ref that is not
/// symbolic, or that has no file. Also whether they end at a file: a loose ref.
fn files(git: Git, own: &str, common: &str) -> Result<(Vec<String>, bool), EachBuild> {
    let heads = format!("{common}/refs/heads");
    // A checkout writes HEAD, and a commit the file of the branch, if it has one. A branch with no
    // file is packed or has no commit yet: its first update makes the file under `refs/heads`,
    // which this then changes, and a pack or a deletion changes `packed-refs`. `refs/heads` also
    // stands in for a file whose name Cargo cannot read back. While it does, an update of any
    // other branch also runs the script again, and so does each build in a repository with no
    // `packed-refs`.
    let packed = format!("{common}/packed-refs");
    let mut names = vec!["HEAD".to_owned()];
    let mut paths = Vec::new();
    let mut loose = false;
    loop {
        let name = &names[names.len() - 1];
        let path = match name.as_str() {
            "HEAD" => format!("{own}/HEAD"),
            _ => {
                no_link(common, name)?;
                format!("{common}/{name}")
            }
        };
        unlocked(&path)?;
        let next = match std::fs::symlink_metadata(&path) {
            // Not a symbolic link, as `core.preferSymlinkRefs` makes: Cargo dates a link that it
            // watches by its target alone, and a move can point the link at an older target.
            Ok(meta) if meta.is_file() => {
                let next = symbolic(&std::fs::read(&path).map_err(|_| EachBuild)?)?;
                loose = next.is_none();
                if cargo_names(&path) {
                    paths.push(path);
                } else {
                    paths.extend([heads.clone(), packed.clone()]);
                }
                next
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                paths.extend([heads.clone(), packed.clone()]);
                None
            }
            _ => return Err(EachBuild),
        };
        match next {
            Some(next) if next.starts_with("refs/heads/") && !names.contains(&next) => {
                names.push(next);
            }
            Some(_) => return Err(EachBuild),
            None => break,
        }
    }
    // git follows the same refs to the ref at their end, or reads HEAD as not symbolic (exit code
    // 1). The two must agree; they do not for a ref file that git reads in another way than
    // `symbolic` does.
    let end = match git(&["symbolic-ref", "-q", "HEAD"]) {
        Some((0, out)) => Some(text(&out)?),
        Some((1, _)) => None,
        _ => return Err(EachBuild),
    };
    if names[1..].last() != end.as_ref() {
        return Err(EachBuild);
    }
    Ok((paths, loose))
}

/// Checks that each directory from `common` down to the file of the ref `name` is a directory,
/// and not a symbolic link: Cargo dates a path by what it names now, so a link that moves to an
/// older directory changes no time that Cargo reads. A directory that is not there holds nothing.
fn no_link(common: &str, name: &str) -> Result<(), EachBuild> {
    let Some((dirs, _)) = name.rsplit_once('/') else {
        return Ok(());
    };
    let mut dir = common.to_owned();
    for part in dirs.split('/') {
        dir = format!("{dir}/{part}");
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            _ => return Err(EachBuild),
        }
    }
    Ok(())
}

/// git writes a ref file as `<file>.lock` first, and then renames that to the file, which keeps
/// the time of the lock. `git update-ref --stdin` holds the lock from `prepare` to `commit`. A run
/// between the two reads the old commit, and the file is then dated before the run. So where the
/// lock is there, the script runs at each build. The read of the commit comes after this check: a
/// lock that is not there then, but that git renames after the read, was made after the run
/// started. `packed-refs` needs no check: git changes it with a lock of the branch under
/// `refs/heads`, and the end of that lock changes `refs/heads`.
fn unlocked(path: &str) -> Result<(), EachBuild> {
    match std::fs::symlink_metadata(format!("{path}.lock")) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        _ => Err(EachBuild),
    }
}

/// The reftable format, which needs git 2.45 or later. Each update of a ref writes the table list
/// of its stack: the worktree's own for HEAD, the shared one for a branch. An update of any other
/// ref, a fetch too, writes one of them, and so runs the script again. git writes the list at
/// `commit`, not at `prepare`, so it is dated after a run between the two.
fn reftable(git: Git, own: &str, common: &str) -> Result<Vec<String>, EachBuild> {
    let mut names = vec!["HEAD".to_owned()];
    loop {
        let last = &names[names.len() - 1];
        // `--no-recurse` (git 2.39) follows one symbolic ref. Exit code 1: the ref is not symbolic.
        let next = match git(&["symbolic-ref", "-q", "--no-recurse", last]) {
            Some((0, out)) => text(&out)?,
            Some((1, _)) => break,
            _ => return Err(EachBuild),
        };
        if !next.starts_with("refs/heads/") || names.contains(&next) {
            return Err(EachBuild);
        }
        names.push(next);
    }
    Ok(vec![
        format!("{own}/reftable/tables.list"),
        format!("{common}/reftable/tables.list"),
    ])
}

/// The ref that a ref file names, if it is symbolic, as git writes it: `ref: <name>` and a line
/// end. git reads more forms; for those, the refs and git's do not agree.
fn symbolic(bytes: &[u8]) -> Result<Option<String>, EachBuild> {
    let Some(rest) = bytes.strip_prefix(b"ref: ") else {
        return Ok(None);
    };
    let name = rest.strip_suffix(b"\n").ok_or(EachBuild)?;
    String::from_utf8(name.to_vec())
        .map(Some)
        .map_err(|_| EachBuild)
}

/// Whether Cargo reads `path` back as it is from a `rerun-if-changed` line. Cargo splits the
/// script's output at each line feed, and takes the white space off both ends of each line.
fn cargo_names(path: &str) -> bool {
    path.trim() == path && !path.contains('\n')
}

/// The directory that `git rev-parse --path-format=absolute <arg>` prints; `None` if git fails.
fn dir(git: Git, arg: &str) -> Result<Option<String>, EachBuild> {
    match git(&["rev-parse", "--path-format=absolute", arg]) {
        Some((0, out)) => text(&out).map(Some),
        _ => Ok(None),
    }
}

/// What git printed, less its line end. Output that is not UTF-8 can go back to neither git nor
/// Cargo, so the checkout runs the script at each build.
fn text(out: &[u8]) -> Result<String, EachBuild> {
    let out = out.strip_suffix(b"\n").unwrap_or(out);
    String::from_utf8(out.to_vec()).map_err(|_| EachBuild)
}
