//! The commit a build is of, and the files to watch so that Cargo runs the build script again when
//! that commit can have moved, and not at a build with no change. `build.rs` and `tests/commit.rs`
//! load this file.
//!
//! Cargo runs a script again when a file it watches is newer than the script's last run, or is not
//! there. So where this file cannot follow a move, it watches a file that is not there, and the
//! script runs at each build. Outside a checkout, git fails, and there is nothing to watch.

/// Runs git with these arguments in the checkout. Its standard output, if it exits 0.
pub type Git<'a> = &'a dyn Fn(&[&str]) -> Option<Vec<u8>>;

/// The commit HEAD names. `None` outside a checkout, and before the first commit.
pub fn commit(git: Git) -> Option<String> {
    line(git, &["rev-parse", "HEAD"])
}

/// The files to watch, in order. None outside a checkout.
pub fn watched(git: Git) -> Vec<String> {
    let path = |name: &str| {
        line(
            git,
            &["rev-parse", "--path-format=absolute", "--git-path", name],
        )
    };
    if line(git, &["rev-parse", "--show-ref-format"]).as_deref() == Some("reftable") {
        // Each update of a ref writes the table list of its stack: the worktree's own for its
        // HEAD, the shared one for a branch. An update of any other ref of the repository, a fetch
        // too, also writes the shared one, and so runs the script again.
        let dir = line(
            git,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        );
        let shared = dir.map(|dir| format!("{dir}/reftable/tables.list"));
        let mut files: Vec<String> = [path("reftable/tables.list"), shared]
            .into_iter()
            .flatten()
            .collect();
        files.dedup();
        return files;
    }
    // HEAD, then each ref that a symbolic ref names, to the branch, if any, or to the first ref
    // that comes again in a cycle. A checkout writes HEAD, `git symbolic-ref` writes a symbolic
    // ref, and neither is ever packed.
    let mut names = vec!["HEAD".to_owned()];
    loop {
        let last = &names[names.len() - 1];
        match line(git, &["symbolic-ref", "-q", "--no-recurse", last]) {
            Some(next) if !names.contains(&next) => names.push(next),
            _ => break,
        }
    }
    // A git without `--no-recurse` (before 2.39) gives only the branch at the end.
    if let Some(branch) = line(git, &["symbolic-ref", "-q", "HEAD"])
        && !names.contains(&branch)
    {
        names.push(branch);
    }
    // A commit writes the branch's file. A packed branch has none until then, but that commit also
    // adds a line to the branch's reflog, so the reflog stands in for the file. A branch with
    // neither (packed with no reflog, or with no commit yet) runs the script at each build.
    names
        .iter()
        .filter_map(|name| {
            let file = path(name)?;
            if std::path::Path::new(&file).exists() {
                return Some(file);
            }
            Some(path(&format!("logs/{name}")).unwrap_or(file))
        })
        .collect()
}

/// What git prints for `args`, less its line end. A byte that is not UTF-8 becomes U+FFFD, so a
/// name with one names no file, and the script runs at each build.
fn line(git: Git, args: &[&str]) -> Option<String> {
    let out = git(args)?;
    let out = out.strip_suffix(b"\n").unwrap_or(&out);
    Some(String::from_utf8_lossy(out).into_owned())
}
