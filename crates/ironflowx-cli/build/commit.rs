//! The commit a build is of, and the paths to watch so that Cargo runs the build script again when
//! that commit can have moved, and not at a build with no change. `build.rs` and `tests/commit.rs`
//! load this file.
//!
//! Cargo runs a script again when a path that it watches is not there, or is newer than the
//! script's last run; for a directory, when the directory or anything in it is. This file watches
//! exactly only what it knows git to write for a move: HEAD, and the branches under `refs/heads/`.
//! For anything else it gives no list, and the script watches a path that is never there, so that
//! it runs at each build: a build too many, never an old commit.

use std::path::Path;

/// Runs git with these arguments in the checkout. Its standard output, if it exits 0.
pub type Git<'a> = &'a dyn Fn(&[&str]) -> Option<Vec<u8>>;

/// The variables that tell git which repository to read.
pub const VARIABLES: [&str; 4] = [
    "GIT_DIR",
    "GIT_COMMON_DIR",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
];

/// The commit HEAD names. `None` outside a checkout, and where HEAD names no commit.
pub fn commit(git: Git) -> Option<String> {
    line(git, &["rev-parse", "HEAD"]).ok().flatten()
}

/// The paths to watch, in order: none outside a checkout, and `None` where no list follows each
/// move of the commit, so that the script must run at each build.
pub fn watched(git: Git) -> Option<Vec<String>> {
    list(git).ok()
}

/// A checkout that this file does not watch exactly.
struct EachBuild;

fn list(git: Git) -> Result<Vec<String>, EachBuild> {
    let dir = |arg: &str| line(git, &["rev-parse", "--path-format=absolute", arg]);
    let Some(own) = dir("--absolute-git-dir")? else {
        return Ok(Vec::new()); // Outside a checkout.
    };
    let common = dir("--git-common-dir")?.ok_or(EachBuild)?;
    // HEAD, then each ref that a symbolic ref names, one at a time, to the first that is not
    // symbolic or that comes again. git follows the same refs to the branch at the end: the two
    // must agree. They do not for a cycle, or on a git before 2.39, which does not know
    // `--no-recurse`.
    let mut names = vec!["HEAD".to_owned()];
    loop {
        let last = &names[names.len() - 1];
        match line(git, &["symbolic-ref", "-q", "--no-recurse", last])? {
            Some(next) if !names.contains(&next) => names.push(next),
            _ => break,
        }
    }
    let agree = match line(git, &["symbolic-ref", "-q", "HEAD"])? {
        Some(end) => names.len() > 1 && names[names.len() - 1] == end,
        None => names.len() == 1,
    };
    if !agree
        || !names[1..]
            .iter()
            .all(|name| name.starts_with("refs/heads/"))
    {
        return Err(EachBuild);
    }
    let mut paths = Vec::new();
    // A git before 2.45 does not know `--show-ref-format`, and reads only the files format.
    match line(git, &["rev-parse", "--show-ref-format"])?.as_deref() {
        // Each update of a ref writes the table list of its stack: the worktree's own for HEAD,
        // the shared one for a branch. An update of any other ref, a fetch too, writes one of
        // them, and so runs the script again.
        Some("reftable") => {
            for dir in [&own, &common] {
                let tables = format!("{dir}/reftable/tables.list");
                paths.push(file(&tables)?.ok_or(EachBuild)?);
            }
        }
        Some("files") | None => {
            let heads = std::fs::symlink_metadata(format!("{common}/refs/heads"));
            if !heads.is_ok_and(|meta| meta.is_dir()) {
                return Err(EachBuild);
            }
            // A checkout writes HEAD, and a commit the file of the branch, if it has one. A
            // branch with no file is packed or has no commit yet. Its first update makes the
            // file, in a directory that this then changes; a pack or a deletion changes
            // `packed-refs`. While the branch has no file, an update of another branch in that
            // directory also runs the script again, and so does each build in a repository with
            // no `packed-refs`.
            paths.push(file(&format!("{own}/HEAD"))?.ok_or(EachBuild)?);
            for name in &names[1..] {
                match file(&format!("{common}/{name}"))? {
                    Some(path) => paths.push(path),
                    None => {
                        paths.push(directory(&common, name)?);
                        paths.push(format!("{common}/packed-refs"));
                    }
                }
            }
        }
        Some(_) => return Err(EachBuild),
    }
    let mut unique = Vec::new();
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    Ok(unique)
}

/// `path`, if it is a file that Cargo can name; `None` if nothing is there, or if Cargo cannot
/// name it. A symbolic link, as `core.preferSymlinkRefs` makes, has no list: Cargo dates only its
/// target, which a move can change for an older one.
fn file(path: &str) -> Result<Option<String>, EachBuild> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(cargo_names(path).then(|| path.to_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(EachBuild),
    }
}

/// The deepest directory on the path of branch `name`'s file that is there and that Cargo can
/// name, up to `refs/heads`.
fn directory(common: &str, name: &str) -> Result<String, EachBuild> {
    let heads = Path::new(common).join("refs/heads");
    let mut dir = Path::new(common).join(name);
    while dir.pop() && dir.starts_with(&heads) {
        let path = dir.to_str().ok_or(EachBuild)?;
        if dir.is_dir() && cargo_names(path) {
            return Ok(path.to_owned());
        }
    }
    Err(EachBuild)
}

/// Whether Cargo reads `path` back as it is from a `rerun-if-changed` line. Cargo splits the
/// script's output at each line end, and takes the white space off both ends of each line.
fn cargo_names(path: &str) -> bool {
    path.trim() == path && !path.contains(['\n', '\r'])
}

/// What git prints for `args`, less its line end; `None` if git fails. Output that is not UTF-8
/// can go back to neither git nor Cargo, so this checkout runs the script at each build.
fn line(git: Git, args: &[&str]) -> Result<Option<String>, EachBuild> {
    let Some(out) = git(args) else {
        return Ok(None);
    };
    let out = out.strip_suffix(b"\n").unwrap_or(&out);
    String::from_utf8(out.to_vec())
        .map(Some)
        .map_err(|_| EachBuild)
}
