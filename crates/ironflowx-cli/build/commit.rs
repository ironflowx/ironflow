//! The commit a build is of, and the paths to watch so that Cargo runs the build script again when
//! that commit can have moved, and not at a build with no change. `build.rs` and `tests/commit.rs`
//! load this file.
//!
//! Cargo runs a script again when a path that it watches is not there, or is newer than the
//! script's last run; for a directory, when the directory or anything in it is. This file watches
//! exactly only what it knows git to write for a move: HEAD, and the branches under `refs/heads/`.
//! For anything else it gives no list, and the script watches a path that is never there, so that
//! it runs at each build: a build too many, never an old commit. Two moves stay out of reach. A
//! checkout with `core.preferSymlinkRefs`, which git means to drop, can put a link to an older file
//! in the place of HEAD, and Cargo dates a link that it watches by its target. An edit of a `.git`
//! file can point the checkout at another repository.

use std::io::ErrorKind;

/// Runs git with these arguments in the checkout, with no `GIT_` variable: its exit code and its
/// standard output. `None` if git did not run, or a signal stopped it.
pub type Git<'a> = &'a dyn Fn(&[&str]) -> Option<(i32, Vec<u8>)>;

/// The commit HEAD names. `None` outside a checkout, and where HEAD names no commit. Where HEAD
/// names no commit, `git rev-parse HEAD` also tries other refs, `refs/tags/HEAD` among them;
/// `git show-ref --verify` reads HEAD alone.
pub fn commit(git: Git) -> Option<String> {
    match git(&["show-ref", "--verify", "--hash", "HEAD"])? {
        (0, out) => text(&out).ok(),
        _ => None,
    }
}

/// The paths to watch, in order: none outside a checkout, and `None` where no list follows each
/// move of the commit, so that the script must run at each build.
pub fn watched(git: Git) -> Option<Vec<String>> {
    list(git).ok()
}

/// A checkout that this file does not watch exactly.
struct EachBuild;

fn list(git: Git) -> Result<Vec<String>, EachBuild> {
    let Some(own) = dir(git, "--absolute-git-dir")? else {
        // Outside a checkout, git gives no commit either. If it gives one, git failed here.
        return match commit(git) {
            None => Ok(Vec::new()),
            Some(_) => Err(EachBuild),
        };
    };
    let common = dir(git, "--git-common-dir")?.ok_or(EachBuild)?;
    // The ref at the end of HEAD's symbolic refs, as git follows them. Exit code 1: HEAD is not
    // symbolic.
    let end = match git(&["symbolic-ref", "-q", "HEAD"]) {
        Some((0, out)) => Some(text(&out)?),
        Some((1, _)) => None,
        _ => return Err(EachBuild),
    };
    let format = match git(&["rev-parse", "--show-ref-format"]) {
        Some((0, out)) => text(&out)?,
        _ => return Err(EachBuild),
    };
    let paths = match format.as_str() {
        // A git before 2.45 prints the option back, and reads only the files format.
        "files" | "--show-ref-format" => files(&own, &common, end)?,
        "reftable" => reftable(git, &own, &common, end)?,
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
    Ok(unique)
}

/// The files format: HEAD and each branch is a file, until `git pack-refs` packs the branch, and
/// `packed-refs` holds no symbolic ref. So the refs from HEAD end at the first ref that is not
/// symbolic, or that has no file.
fn files(own: &str, common: &str, end: Option<String>) -> Result<Vec<String>, EachBuild> {
    let heads = format!("{common}/refs/heads");
    if !std::fs::symlink_metadata(&heads).is_ok_and(|meta| meta.is_dir()) {
        return Err(EachBuild);
    }
    // A checkout writes HEAD, and a commit the file of the branch, if it has one. A branch with no
    // file is packed or has no commit yet: its first update makes the file under `refs/heads`,
    // which this then changes, and a pack or a deletion changes `packed-refs`. `refs/heads` also
    // stands in for a file whose name Cargo cannot read back. While it does, an update of any
    // other branch also runs the script again, and so does each build in a repository with no
    // `packed-refs`.
    let packed = format!("{common}/packed-refs");
    let mut names = vec!["HEAD".to_owned()];
    let mut paths = Vec::new();
    loop {
        let name = &names[names.len() - 1];
        let path = match name.as_str() {
            "HEAD" => format!("{own}/HEAD"),
            _ => format!("{common}/{name}"),
        };
        let next = match std::fs::symlink_metadata(&path) {
            // Not a symbolic link, as `core.preferSymlinkRefs` makes: Cargo dates a link that it
            // watches by its target alone, and a move can point the link at an older target.
            Ok(meta) if meta.is_file() => {
                let next = symbolic(&std::fs::read(&path).map_err(|_| EachBuild)?)?;
                if name == "HEAD" || cargo_names(&path) {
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
    agree(&names, end)?;
    Ok(paths)
}

/// The reftable format, which needs git 2.45 or later. Each update of a ref writes the table list
/// of its stack: the worktree's own for HEAD, the shared one for a branch. An update of any other
/// ref, a fetch too, writes one of them, and so runs the script again.
fn reftable(
    git: Git,
    own: &str,
    common: &str,
    end: Option<String>,
) -> Result<Vec<String>, EachBuild> {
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
    agree(&names, end)?;
    Ok(vec![
        format!("{own}/reftable/tables.list"),
        format!("{common}/reftable/tables.list"),
    ])
}

/// The refs from HEAD must end at the ref that git follows them to, and at HEAD alone if HEAD is
/// not symbolic. They do not for a ref file that git reads in another way than `symbolic` does.
fn agree(names: &[String], end: Option<String>) -> Result<(), EachBuild> {
    if names[1..].last() == end.as_ref() {
        Ok(())
    } else {
        Err(EachBuild)
    }
}

/// The ref that a ref file names, if it is symbolic, as git writes it: `ref: <name>` and a line
/// end. git reads more forms; for those, `agree` fails.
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
