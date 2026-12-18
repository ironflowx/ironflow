//! `build/commit.rs` in repositories that git makes: the commit that `version` names, and the paths
//! that the build script watches. A test moves HEAD's commit as a user can, and checks by Cargo's
//! rule that Cargo runs the script again: a path on the list from before the move is not there, or
//! is dated after the script's run. Between the moves, it checks that each path on the list is
//! there, and that the script's own git commands change none of them, so a build with no change
//! runs no script. Where the file gives no list, the script runs at each build. The tests need
//! git 2.45 or later, which makes reftable repositories.

#[path = "../build/commit.rs"]
mod commit;

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime};

/// The bound on one git command, and on the wait for the file clock. One git command ends in less
/// than a second on a machine with no load.
const BOUND: Duration = Duration::from_secs(60);

/// What a git command gives the script: its exit code and standard output.
type Gave = Option<(i32, Vec<u8>)>;

/// A failure of git for the commands with an argument: what git gives for them.
type Failure<'a> = (&'a Path, &'a str, Option<(i32, &'a [u8])>);

#[test]
fn a_packed_branch_in_a_linked_worktree() {
    // The app's case (#111): a worktree on a branch that `git pack-refs` packed, which also
    // removes the branch's emptied directory.
    let (_dir, root) = root();
    let (repo, wt) = (root.join("r"), root.join("wt"));
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(&repo, &["worktree", "add", "-q", "-b", "t3/side", "../wt"]);
    must(&repo, &["pack-refs", "--all"]);
    let git = repo.join(".git");
    let head = path(&git, "worktrees/wt/HEAD");
    let (heads, packed) = (path(&git, "refs/heads"), path(&git, "packed-refs"));
    assert!(!git.join("refs/heads/t3").exists());
    // A commit makes the branch's file.
    let rest = at_rest(&wt);
    moved(&wt, &rest, |wt| commit(wt, "two"));
    let two = named(&wt).unwrap();
    watching(&rest, &[&head, &heads, &packed]);
    watching(&at_rest(&wt), &[&head, &path(&git, "refs/heads/t3/side")]);
    // A move from the other worktree, after a pack.
    must(&repo, &["pack-refs", "--all"]);
    let rest = at_rest(&wt);
    moved(&wt, &rest, |_| {
        must(&repo, &["update-ref", "refs/heads/t3/side", "main"])
    });
    watching(&rest, &[&head, &heads, &packed]);
    // A move and a pack, both between two builds.
    must(&repo, &["pack-refs", "--all"]);
    let rest = at_rest(&wt);
    moved(&wt, &rest, |_| {
        must(&repo, &["update-ref", "refs/heads/t3/side", &two]);
        must(&repo, &["pack-refs", "--all"])
    });
    watching(&rest, &[&head, &heads, &packed]);
    // A deletion: HEAD then names no commit.
    let rest = at_rest(&wt);
    moved(&wt, &rest, |_| {
        must(&repo, &["update-ref", "-d", "refs/heads/t3/side"])
    });
    watching(&rest, &[&head, &heads, &packed]);
    watching(&at_rest(&wt), &[&head, &heads, &packed]);
}

#[test]
fn a_branch_with_no_commit() {
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    let git = repo.join(".git");
    let head = path(&git, "HEAD");
    let (heads, packed) = (path(&git, "refs/heads"), path(&git, "packed-refs"));
    // A repository with no `packed-refs`: the list names it, so the script runs at each build.
    let watched = read(&repo).watched;
    assert_eq!(
        watched,
        Some(vec![head.clone(), heads.clone(), packed.clone()])
    );
    assert!(!Path::new(&packed).exists());
    assert_eq!(read(&repo).commit, None);
    // A repository with one: a branch made with `--orphan`.
    commit(&repo, "one");
    must(&repo, &["pack-refs", "--all"]);
    must(&repo, &["checkout", "-q", "--orphan", "new"]);
    let rest = at_rest(&repo);
    moved(&repo, &rest, |repo| commit(repo, "two"));
    watching(&rest, &[&head, &heads, &packed]);
}

#[test]
fn a_branch_with_no_commit_beside_a_tag_named_head() {
    // Review round 3's case: where HEAD names no commit, `git rev-parse HEAD` names the tag's.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    let one = commit(&repo, "one");
    let two = commit(&repo, "two");
    must(&repo, &["pack-refs", "--all"]);
    must(&repo, &["checkout", "-q", "--orphan", "blank"]);
    must(&repo, &["update-ref", "refs/tags/HEAD", "main"]);
    assert_eq!(must(&repo, &["rev-parse", "HEAD"]), two);
    let git = repo.join(".git");
    let rest = at_rest(&repo);
    assert_eq!(read(&repo).commit, None);
    must(&repo, &["update-ref", "refs/tags/HEAD", &one]);
    assert_eq!(read(&repo).commit, None);
    // git cannot commit here: it takes the tag for HEAD.
    moved(&repo, &rest, |repo| {
        must(repo, &["update-ref", "refs/heads/blank", &one])
    });
    let (heads, packed) = (path(&git, "refs/heads"), path(&git, "packed-refs"));
    watching(&rest, &[&path(&git, "HEAD"), &heads, &packed]);
}

#[test]
fn a_symbolic_ref_made_on_a_packed_branch() {
    // Review round 2's case: `git symbolic-ref` adds no line to the branch's reflog.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(&repo, &["branch", "probe"]);
    commit(&repo, "two");
    must(&repo, &["pack-refs", "--all"]);
    let git = repo.join(".git");
    let head = path(&git, "HEAD");
    let (heads, packed) = (path(&git, "refs/heads"), path(&git, "packed-refs"));
    // `main` names a branch with no commit, and HEAD then names none.
    let rest = at_rest(&repo);
    moved(&repo, &rest, |repo| {
        must(
            repo,
            &["symbolic-ref", "refs/heads/main", "refs/heads/missing"],
        )
    });
    watching(&rest, &[&head, &heads, &packed]);
    let rest = at_rest(&repo);
    moved(&repo, &rest, |repo| {
        must(repo, &["update-ref", "refs/heads/missing", "probe"])
    });
    let main = path(&git, "refs/heads/main");
    watching(&rest, &[&head, &main, &heads, &packed]);
}

#[test]
fn a_chain_of_symbolic_refs() {
    // Review round 1's case.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(&repo, &["branch", "probe"]);
    commit(&repo, "two");
    must(
        &repo,
        &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
    );
    must(&repo, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
    let git = repo.join(".git");
    let (head, alias) = (path(&git, "HEAD"), path(&git, "refs/heads/alias"));
    // HEAD and the branches stay as they are: only the ref between them moves.
    let rest = at_rest(&repo);
    moved(&repo, &rest, |repo| {
        must(
            repo,
            &["symbolic-ref", "refs/heads/alias", "refs/heads/probe"],
        )
    });
    watching(&rest, &[&head, &alias, &path(&git, "refs/heads/main")]);
    watching(
        &at_rest(&repo),
        &[&head, &alias, &path(&git, "refs/heads/probe")],
    );
}

#[test]
fn a_cycle_of_symbolic_refs_runs_the_script_at_each_build() {
    let (_dir, root) = root();
    for format in ["files", "reftable"] {
        let repo = root.join(format);
        must(
            &root,
            &["init", "-q", &format!("--ref-format={format}"), format],
        );
        commit(&repo, "one");
        must(&repo, &["symbolic-ref", "refs/heads/a", "refs/heads/b"]);
        must(&repo, &["symbolic-ref", "refs/heads/b", "refs/heads/a"]);
        must(&repo, &["symbolic-ref", "HEAD", "refs/heads/a"]);
        each_build(&repo, &runner(&repo));
        assert_eq!(read(&repo).commit, None);
    }
}

#[test]
fn an_old_git() {
    // Review round 3's case: a git before 2.39 fails for `--no-recurse` with exit code 129, and a
    // git before 2.44 prints `--show-ref-format` back and exits 0, as git 2.34 and 2.39 do.
    let (_dir, root) = root();
    let (repo, table) = (root.join("r"), root.join("t"));
    must(&root, &["init", "-q", "r"]);
    must(&root, &["init", "-q", "--ref-format=reftable", "t"]);
    commit(&repo, "one");
    must(&repo, &["branch", "probe"]);
    commit(&repo, "two");
    commit(&table, "one");
    must(
        &repo,
        &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
    );
    must(&repo, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
    let old = |cwd| {
        let real = runner(cwd);
        move |args: &[&str]| {
            if args.contains(&"--no-recurse") {
                Some((129, Vec::new()))
            } else if args.contains(&"--show-ref-format") {
                Some((0, b"--show-ref-format\n".to_vec()))
            } else {
                real(args)
            }
        }
    };
    let git = repo.join(".git");
    let (head, alias) = (path(&git, "HEAD"), path(&git, "refs/heads/alias"));
    let rest = at_rest_by(&repo, &old(&repo));
    moved(&repo, &rest, |repo| {
        must(
            repo,
            &["symbolic-ref", "refs/heads/alias", "refs/heads/probe"],
        )
    });
    watching(&rest, &[&head, &alias, &path(&git, "refs/heads/main")]);
    // Such a git cannot read a reftable repository: it fails for each command with exit code 128,
    // as git 2.39 does (review round 4). The `.git` there is a checkout's, so the script runs at
    // each build.
    let refused = |_: &[&str]| -> Gave { Some((128, Vec::new())) };
    assert_eq!(each_build(&table, &refused), None);
}

#[test]
fn a_branch_whose_name_ends_in_a_space_that_is_not_ascii() {
    // Review round 2's case: Cargo takes the space off the line that names the branch's file.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(&repo, &["checkout", "-q", "-b", "main\u{a0}"]);
    must(&repo, &["pack-refs", "--all"]);
    let git = repo.join(".git");
    let head = path(&git, "HEAD");
    let (heads, packed) = (path(&git, "refs/heads"), path(&git, "packed-refs"));
    let rest = at_rest(&repo);
    moved(&repo, &rest, |repo| commit(repo, "two"));
    watching(&rest, &[&head, &heads, &packed]);
    // The file is there now, and `refs/heads` stands in for it.
    assert!(git.join("refs/heads/main\u{a0}").exists());
    let rest = at_rest(&repo);
    moved(&repo, &rest, |repo| commit(repo, "three"));
    watching(&rest, &[&head, &heads, &packed]);
}

#[test]
fn a_branch_whose_name_is_not_utf8_runs_the_script_at_each_build() {
    // Packed, as git packs it: macOS's file system refuses a file name that is not UTF-8. Beside it
    // is the branch whose name a lossy read of that name gives (review round 2's case).
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    let commit = commit(&repo, "one");
    must(&repo, &["branch", "main\u{fffd}"]);
    must(&repo, &["pack-refs", "--all"]);
    let git = repo.join(".git");
    let mut packed = std::fs::OpenOptions::new()
        .append(true)
        .open(git.join("packed-refs"))
        .unwrap();
    let line = [format!("{commit} refs/heads/main").as_bytes(), b"\xff\n"].concat();
    packed.write_all(&line).unwrap();
    std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\xff\n").unwrap();
    let head = run(&repo, &[OsStr::new("symbolic-ref"), OsStr::new("HEAD")]);
    assert_eq!(head.out, b"refs/heads/main\xff\n");
    each_build(&repo, &runner(&repo));
    assert_eq!(read(&repo).commit, Some(commit.clone()));
    // In a reftable repository, git can write the name as it is.
    let table = root.join("t");
    must(&root, &["init", "-q", "--ref-format=reftable", "t"]);
    let commit = self::commit(&table, "one");
    let name = OsStr::from_bytes(b"refs/heads/main\xff");
    let made = run(
        &table,
        &[OsStr::new("update-ref"), name, OsStr::new("HEAD")],
    );
    assert!(made.status.success());
    let head = run(
        &table,
        &[OsStr::new("symbolic-ref"), OsStr::new("HEAD"), name],
    );
    assert!(head.status.success());
    each_build(&table, &runner(&table));
    assert_eq!(read(&table).commit, Some(commit));
}

#[test]
fn a_checkout_whose_path_has_a_line_end_runs_the_script_at_each_build() {
    // Cargo would read the line that names a path in it as two.
    let (_dir, root) = root();
    for format in ["files", "reftable"] {
        let repo = root.join(format!("{format}\nx"));
        must(
            &root,
            &[
                "init",
                "-q",
                &format!("--ref-format={format}"),
                &format!("{format}\nx"),
            ],
        );
        commit(&repo, "one");
        each_build(&repo, &runner(&repo));
    }
}

#[test]
fn a_head_that_is_a_symbolic_link_runs_the_script_at_each_build() {
    // Review round 2's case: `core.preferSymlinkRefs`, which git means to drop.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(
        &repo,
        &[
            "-c",
            "core.preferSymlinkRefs=true",
            "checkout",
            "-q",
            "-b",
            "two",
        ],
    );
    let meta = std::fs::symlink_metadata(repo.join(".git/HEAD")).unwrap();
    assert!(meta.is_symlink());
    each_build(&repo, &runner(&repo));
    // A link to a symbolic ref, which a read through the link takes for HEAD's own contents.
    must(
        &repo,
        &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
    );
    must(
        &repo,
        &[
            "-c",
            "core.preferSymlinkRefs=true",
            "symbolic-ref",
            "HEAD",
            "refs/heads/alias",
        ],
    );
    let meta = std::fs::symlink_metadata(repo.join(".git/HEAD")).unwrap();
    assert!(meta.is_symlink());
    each_build(&repo, &runner(&repo));
}

#[test]
fn a_head_that_names_a_branch_under_a_branch_runs_the_script_at_each_build() {
    // `refs/heads/main` is a file, so the file system gives an error for the path of `main/x`,
    // not "not there".
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(&repo, &["symbolic-ref", "HEAD", "refs/heads/main/x"]);
    each_build(&repo, &runner(&repo));
}

#[test]
fn a_symbolic_ref_written_by_hand_runs_the_script_at_each_build() {
    // git reads a symbolic ref with no space after `ref:`, or with no line end, as `symbolic` does
    // not.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    let one = commit(&repo, "one");
    for head in ["ref:refs/heads/main\n", "ref: refs/heads/main"] {
        std::fs::write(repo.join(".git/HEAD"), head).unwrap();
        assert_eq!(must(&repo, &["symbolic-ref", "HEAD"]), "refs/heads/main");
        each_build(&repo, &runner(&repo));
        assert_eq!(read(&repo).commit, Some(one.clone()));
    }
}

#[test]
fn a_symbolic_ref_out_of_refs_heads_runs_the_script_at_each_build() {
    // Review round 2's case: HEAD names a ref in another worktree's own stack.
    let (_dir, root) = root();
    let (repo, extra, files) = (root.join("r"), root.join("extra"), root.join("f"));
    must(&root, &["init", "-q", "--ref-format=reftable", "r"]);
    commit(&repo, "one");
    must(&repo, &["worktree", "add", "-q", "-b", "extra", "../extra"]);
    must(&extra, &["update-ref", "refs/worktree/foo", "HEAD"]);
    let foo = "worktrees/extra/refs/worktree/foo";
    must(&repo, &["symbolic-ref", "refs/heads/alias", foo]);
    must(&repo, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
    each_build(&repo, &runner(&repo));
    // A tag, in the files format.
    must(&root, &["init", "-q", "f"]);
    commit(&files, "one");
    must(&files, &["tag", "v1"]);
    must(
        &files,
        &["symbolic-ref", "refs/heads/alias", "refs/tags/v1"],
    );
    must(&files, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
    each_build(&files, &runner(&files));
}

#[test]
fn a_detached_head() {
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(&repo, &["checkout", "-q", "--detach"]);
    let git = repo.join(".git");
    let head = path(&git, "HEAD");
    let rest = at_rest(&repo);
    moved(&repo, &rest, |repo| commit(repo, "two"));
    watching(&rest, &[&head]);
    let rest = at_rest(&repo);
    moved(&repo, &rest, |repo| must(repo, &["checkout", "-q", "main"]));
    watching(&rest, &[&head]);
    watching(&at_rest(&repo), &[&head, &path(&git, "refs/heads/main")]);
}

#[test]
fn reftable_in_a_linked_worktree() {
    let (_dir, root) = root();
    let (repo, wt) = (root.join("r"), root.join("wt"));
    must(&root, &["init", "-q", "--ref-format=reftable", "r"]);
    commit(&repo, "one");
    let git = repo.join(".git");
    let shared = path(&git, "reftable/tables.list");
    // In the main worktree, its own stack is the shared one.
    let rest = at_rest(&repo);
    moved(&repo, &rest, |repo| commit(repo, "two"));
    watching(&rest, &[&shared]);
    must(&repo, &["worktree", "add", "-q", "-b", "side", "../wt"]);
    let own = path(&git, "worktrees/wt/reftable/tables.list");
    // First a move from the main worktree, which writes the shared stack only.
    let moves: [&dyn Fn(&Path) -> String; 5] = [
        &|_| must(&repo, &["update-ref", "refs/heads/side", "main~1"]),
        &|wt| commit(wt, "three"),
        &|wt| must(wt, &["checkout", "-q", "--detach", "HEAD~1"]),
        &|wt| commit(wt, "four"),
        &|wt| must(wt, &["checkout", "-q", "side"]),
    ];
    for step in moves {
        let rest = at_rest(&wt);
        moved(&wt, &rest, step);
        watching(&rest, &[&own, &shared]);
    }
}

#[test]
fn a_git_that_fails_in_a_checkout_runs_the_script_at_each_build() {
    // Review round 3's case: no failure of git drops a path. Exit code 128 is git's for an error,
    // and `None` is a git that did not run. Review round 4's: a failure of `show-ref`, and of
    // `--absolute-git-dir` in a checkout, in which a `.git` is there, here or above. A failed
    // `show-ref` also on a packed branch, where no check of a loose ref's commit stands in for it.
    let (_dir, root) = root();
    let (repo, table, detached) = (root.join("r"), root.join("t"), root.join("d"));
    let packed = root.join("p");
    must(&root, &["init", "-q", "r"]);
    must(&root, &["init", "-q", "--ref-format=reftable", "t"]);
    must(&root, &["init", "-q", "d"]);
    must(&root, &["init", "-q", "p"]);
    commit(&repo, "one");
    commit(&table, "one");
    commit(&detached, "one");
    commit(&packed, "one");
    must(&detached, &["checkout", "-q", "--detach"]);
    must(&packed, &["pack-refs", "--all"]);
    let below = repo.join("crates");
    std::fs::create_dir(&below).unwrap();
    let error: Option<(i32, &[u8])> = Some((128, b""));
    let failures: [Failure; 14] = [
        (&repo, "--absolute-git-dir", error),
        (&below, "--absolute-git-dir", error),
        (&repo, "--git-common-dir", error),
        (&repo, "--git-common-dir", None),
        (&repo, "symbolic-ref", error),
        (&detached, "symbolic-ref", error),
        (&repo, "--show-ref-format", error),
        (&repo, "--show-ref-format", Some((0, b"other\n"))),
        (&table, "--no-recurse", error),
        (&repo, "--hash", error),
        (&repo, "show-ref", error),
        (&packed, "--hash", error),
        (&packed, "show-ref", error),
        // git names no commit for the loose ref that the file has just read.
        (&repo, "show-ref", Some((1, b""))),
    ];
    for (cwd, arg, gives) in failures {
        let real = runner(cwd);
        each_build(cwd, &|args: &[&str]| -> Gave {
            if args.contains(&arg) {
                gives.map(|(code, out)| (code, out.to_vec()))
            } else {
                real(args)
            }
        });
    }
}

#[test]
fn outside_a_checkout() {
    // Not in the system's temporary directory, which can be in a checkout (review of round 4's
    // change): no directory from here up may hold a `.git`.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let outside = commit::Read {
        commit: None,
        watched: Some(Vec::new()),
    };
    assert_eq!(read(&root), outside);
}

#[test]
fn a_ref_that_git_holds_locked_runs_the_script_at_each_build() {
    // Review round 4's case. git writes a ref to `<ref>.lock`, and then renames that to the ref,
    // which keeps the time of the lock. `git update-ref --stdin` holds the lock from `prepare` to
    // `commit`: a run between the two reads the old commit, and the ref is then dated before the
    // run.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    let one = commit(&repo, "one");
    let two = commit(&repo, "two");
    let git = repo.join(".git");
    for name in ["HEAD", "refs/heads/main"] {
        let lock = git.join(format!("{name}.lock"));
        std::fs::write(&lock, format!("{one}\n")).unwrap();
        assert_eq!(each_build(&repo, &runner(&repo)), Some(two.clone()));
        std::fs::remove_file(&lock).unwrap();
    }
    let (head, main) = (path(&git, "HEAD"), path(&git, "refs/heads/main"));
    watching(&at_rest(&repo), &[&head, &main]);
}

#[test]
fn a_link_on_the_way_to_a_branch_runs_the_script_at_each_build() {
    // Review of round 4's change: Cargo dates a path through a link by what the link names now, so
    // a link that moves to an older directory changes no time that Cargo reads.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    let one = commit(&repo, "one");
    must(&repo, &["checkout", "-q", "-b", "t3/side"]);
    let git = repo.join(".git");
    for dir in ["refs/heads/t3", "refs/heads", "refs"] {
        let (real, moved) = (git.join(dir), git.join(format!("{dir}-moved")));
        std::fs::rename(&real, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &real).unwrap();
        assert_eq!(each_build(&repo, &runner(&repo)), Some(one.clone()));
        std::fs::remove_file(&real).unwrap();
        std::fs::rename(&moved, &real).unwrap();
    }
    let (head, side) = (path(&git, "HEAD"), path(&git, "refs/heads/t3/side"));
    watching(&at_rest(&repo), &[&head, &side]);
}

#[test]
fn a_git_variable_of_the_build_changes_no_commit() {
    // Review round 4's case: the build script runs git with no `GIT_` variable of the build, so
    // git reads the checkout that holds the crate.
    let (_dir, root) = root();
    let (repo, other) = (root.join("r"), root.join("o"));
    must(&root, &["init", "-q", "r"]);
    must(&root, &["init", "-q", "o"]);
    let one = commit(&repo, "one");
    commit(&other, "other");
    let dir = other.join(".git");
    let read = commit::read(&runner_with(&repo, &[("GIT_DIR", &dir)]), &repo);
    assert_eq!(read.commit, Some(one));
    let git = repo.join(".git");
    let paths = vec![path(&git, "HEAD"), path(&git, "refs/heads/main")];
    assert_eq!(read.watched, Some(paths));
}

/// For each path, in order, what it holds now: for a file, its bytes and time of change; for a
/// directory, the same of each path in it, itself included. `None` for a path that is not there.
type Dated = Vec<(String, Option<Vec<Entry>>)>;

/// A path, its bytes if it is a file, and its time of change.
type Entry = (PathBuf, Option<Vec<u8>>, SystemTime);

fn dated(paths: &[String]) -> Dated {
    paths
        .iter()
        .map(|path| (path.clone(), entries(Path::new(path))))
        .collect()
}

fn entries(path: &Path) -> Option<Vec<Entry>> {
    let meta = std::fs::metadata(path).ok()?;
    let bytes = if meta.is_file() {
        Some(std::fs::read(path).ok()?)
    } else {
        None
    };
    let mut all = vec![(path.to_owned(), bytes, meta.modified().unwrap())];
    if meta.is_dir() {
        let mut inside: Vec<PathBuf> = std::fs::read_dir(path)
            .ok()?
            .map(|entry| entry.unwrap().path())
            .collect();
        inside.sort();
        for path in inside {
            all.extend(entries(&path)?);
        }
    }
    Some(all)
}

/// The paths that the script watches, as `at_rest` found them, and the time of the script's run.
struct Rest {
    dated: Dated,
    ran: SystemTime,
}

fn at_rest(cwd: &Path) -> Rest {
    at_rest_by(cwd, &runner(cwd))
}

/// The paths that the script watches in `cwd`, with `git`, and the time of its run, which Cargo
/// takes from a file that it writes before the run. Checks that Cargo reads each path back from
/// its line, and that a build with no change runs no script: each path is there, the script's git
/// commands, as a build runs them, change none of them, and Cargo dates none after the run.
fn at_rest_by(cwd: &Path, git: commit::Git) -> Rest {
    let ran = stamp();
    let read = commit::read(git, cwd);
    let watched = read.watched.clone().expect("a list");
    for path in &watched {
        assert_eq!(cargo_reads(path), *path, "Cargo reads another path");
    }
    let before = dated(&watched);
    let missing: Vec<_> = before.iter().filter(|(_, path)| path.is_none()).collect();
    assert!(missing.is_empty(), "not there: {missing:?}");
    assert_eq!(commit::read(git, cwd), read);
    assert_eq!(read.commit, named(cwd));
    let changed = dated(&watched) != before;
    assert!(!changed, "the script's git commands changed {watched:?}");
    let newer: Vec<_> = watched
        .iter()
        .filter(|path| cargo_dates(Path::new(path)).is_none_or(|time| time > ran))
        .collect();
    assert!(newer.is_empty(), "Cargo dates {newer:?} after the run");
    Rest { dated: before, ran }
}

/// What the script names and watches in `cwd`.
fn read(cwd: &Path) -> commit::Read {
    commit::read(&runner(cwd), cwd)
}

/// Checks that the script runs at each build in `cwd`, with `git`, and gives the commit that it
/// names.
fn each_build(cwd: &Path, git: commit::Git) -> Option<String> {
    let read = commit::read(git, cwd);
    assert_eq!(read.watched, None);
    read.commit
}

/// Checks that the paths of `rest` are `expected`, in order.
fn watching(rest: &Rest, expected: &[&str]) {
    let paths: Vec<&str> = rest.dated.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, expected);
}

/// Moves HEAD's commit with `step`, and checks that `commit` names the commit that git names, and
/// that Cargo runs the script again after `rest`: a path on the list is not there now, or Cargo
/// dates it after the script's run.
fn moved(cwd: &Path, rest: &Rest, step: impl Fn(&Path) -> String) {
    after(rest.ran);
    let was = named(cwd);
    step(cwd);
    let now = named(cwd);
    assert_ne!(now, was, "the step did not move HEAD");
    assert_eq!(read(cwd).commit, now);
    let paths: Vec<&str> = rest.dated.iter().map(|(path, _)| path.as_str()).collect();
    let newer = paths
        .iter()
        .any(|path| cargo_dates(Path::new(path)).is_none_or(|time| time > rest.ran));
    assert!(newer, "Cargo dates no path of {paths:?} after the run");
}

/// The time of change of a new file: the time that Cargo gives a build script's run, from the file
/// that it writes before the run (`invoked.timestamp`).
fn stamp() -> SystemTime {
    let file = tempfile::tempfile().unwrap();
    file.metadata().unwrap().modified().unwrap()
}

/// Waits until a new file is dated after `ran`, so that Cargo dates each change after it. A file
/// system can date by a clock that is coarser than a step, as Linux's is.
fn after(ran: SystemTime) {
    let started = Instant::now();
    while stamp() <= ran {
        assert!(
            started.elapsed() < BOUND,
            "no new file is dated after {ran:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// When Cargo dates `path` (cargo-util 1.100, `mtime_recursive`): a file by its time of change,
/// through a link; a directory by the latest time of change in it, itself included, and a link in
/// it by the later of the link and its target. `None` if it is not there.
fn cargo_dates(path: &Path) -> Option<SystemTime> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.is_dir() {
        Some(latest(path))
    } else {
        meta.modified().ok()
    }
}

fn latest(dir: &Path) -> SystemTime {
    let mut latest = std::fs::metadata(dir).unwrap().modified().unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let link = std::fs::symlink_metadata(&path).unwrap();
        latest = latest.max(link.modified().unwrap());
        if let Ok(target) = std::fs::metadata(&path) {
            latest = latest.max(target.modified().unwrap());
            if target.is_dir() {
                latest = latest.max(self::latest(&path));
            }
        }
    }
    latest
}

/// The path that Cargo 1.100 reads from a `rerun-if-changed` line for `path`: it splits the
/// script's output at each line feed, and takes the white space off both ends of each line and off
/// the end of the value (`custom_build.rs`, `parse`).
fn cargo_reads(path: &str) -> String {
    let out = format!("cargo::rerun-if-changed={path}\n");
    let line = out.split('\n').next().unwrap().trim();
    let value = line.strip_prefix("cargo::rerun-if-changed=").unwrap_or("");
    value.trim_end().to_owned()
}

/// The commit that HEAD names in `cwd`, if any, in full. `git show-ref --verify` reads HEAD alone.
fn named(cwd: &Path) -> Option<String> {
    let ran = run(
        cwd,
        &[
            OsStr::new("show-ref"),
            OsStr::new("--verify"),
            OsStr::new("--hash"),
            OsStr::new("HEAD"),
        ],
    );
    ran.status
        .success()
        .then(|| String::from_utf8(ran.out).unwrap().trim_end().to_owned())
}

/// A temporary directory, and its path with no symbolic link in it, as git prints paths.
fn root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

/// The path that git prints for `name` in the repository whose git directory is `git`.
fn path(git: &Path, name: &str) -> String {
    git.join(name).into_os_string().into_string().unwrap()
}

/// The build script's runner, in `cwd`.
fn runner(cwd: &Path) -> impl Fn(&[&str]) -> Gave + '_ {
    runner_with(cwd, &[])
}

/// The build script's runner, in `cwd`, in a build whose environment also has `vars`.
fn runner_with<'a>(cwd: &'a Path, vars: &'a [(&str, &Path)]) -> impl Fn(&[&str]) -> Gave + 'a {
    move |args| {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let ran = run_with(cwd, &args, vars);
        Some((ran.status.code()?, ran.out))
    }
}

/// Makes a commit with no change in `cwd`, and names it.
fn commit(cwd: &Path, message: &str) -> String {
    must(cwd, &["commit", "-q", "--allow-empty", "-m", message]);
    must(cwd, &["rev-parse", "HEAD"])
}

/// Runs git in `cwd`, which must exit 0. Its standard output, less the line end.
fn must(cwd: &Path, args: &[&str]) -> String {
    let os: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let ran = run(cwd, &os);
    let err = String::from_utf8_lossy(&ran.err);
    assert!(
        ran.status.success(),
        "git {args:?} in {cwd:?}: {}: {err}",
        ran.status
    );
    String::from_utf8(ran.out)
        .unwrap()
        .trim_end_matches('\n')
        .to_owned()
}

/// What a git command did.
struct Ran {
    status: ExitStatus,
    out: Vec<u8>,
    err: Vec<u8>,
}

fn run(cwd: &Path, args: &[&OsStr]) -> Ran {
    run_with(cwd, args, &[])
}

/// Runs git in `cwd` with no configuration but this test's, and, as the build script does, with no
/// `GIT_` variable of the test's environment, such as the `GIT_DIR` that a hook sets, or of
/// `vars`, the build's own. Git does not look for a repository above the system's temporary
/// directory. Its output goes to files: a pipe that another test starts a child while this test
/// opens stays open in that child (#72), and the read of it waits.
fn run_with(cwd: &Path, args: &[&OsStr], vars: &[(&str, &Path)]) -> Ran {
    let mut command = Command::new("git");
    command.envs(vars.iter().copied());
    let names = std::env::vars_os().map(|(name, _)| name);
    let own = vars.iter().map(|(name, _)| OsString::from(name));
    commit::strip(&mut command, names.chain(own));
    let ceiling = std::env::temp_dir().canonicalize().unwrap();
    let config = [
        "gc.auto=0",
        "maintenance.auto=false",
        "core.fsmonitor=false",
        "init.defaultBranch=main",
        "user.name=test",
        "user.email=test@example.com",
    ];
    for setting in config {
        command.args(["-c", setting]);
    }
    let (mut out, mut err) = (tempfile::tempfile().unwrap(), tempfile::tempfile().unwrap());
    command
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CEILING_DIRECTORIES", ceiling)
        .stdin(Stdio::null())
        .stdout(out.try_clone().unwrap())
        .stderr(err.try_clone().unwrap());
    let mut group = Group::new();
    let child = group.start(&mut command);
    // At the bound, the group kills git, and reaps it with a bound of its own.
    let status = quietly_ended(child, BOUND);
    drop(group);
    let status = status.unwrap_or_else(|| panic!("git {args:?} did not end in {BOUND:?}"));
    Ran {
        status,
        out: contents(&mut out),
        err: contents(&mut err),
    }
}

fn contents(file: &mut File) -> Vec<u8> {
    let mut bytes = Vec::new();
    file.rewind().unwrap();
    file.read_to_end(&mut bytes).unwrap();
    bytes
}

/// A process group that this test owns, for one git command: git, and each process that git
/// starts, are in the group. Its leader is a `sleep` of 90 s that this test starts first and reaps
/// last: while the leader is not reaped, no other group can have its ID, so a kill by that ID gets
/// only this group. When it is dropped, also in a panic, it kills each process in the group, and
/// then reaps git and the leader. As foundation's `ironflowx-operations` `tests/secrets.rs` does.
struct Group {
    leader: Child,
    child: Option<Child>,
}

impl Group {
    fn new() -> Self {
        let leader = Command::new("/bin/sleep")
            .arg("90")
            .process_group(0)
            .spawn();
        Group {
            leader: leader.unwrap(),
            child: None,
        }
    }

    /// Starts `command` in the group, as its child.
    fn start(&mut self, command: &mut Command) -> &mut Child {
        let id = i32::try_from(self.leader.id()).unwrap();
        self.child
            .insert(command.process_group(id).spawn().unwrap())
    }
}

impl Drop for Group {
    /// It does not panic, and each of its waits has an end: a panic in a drop during a panic would
    /// stop the whole test binary. When a kill fails, it writes that to stderr.
    fn drop(&mut self) {
        let group = format!("-{}", self.leader.id());
        let kill = Command::new("/bin/kill")
            .args(["-KILL", "--", &group])
            .spawn();
        // The leader is in the group, so a kill that works exits 0.
        let killed = kill.map(|mut kill| quietly_ended(&mut kill, Duration::from_secs(10)));
        if !matches!(killed, Ok(Some(status)) if status.success()) {
            let _ = writeln!(std::io::stderr(), "the kill of group {group}: {killed:?}");
        }
        for child in self.child.iter_mut().chain([&mut self.leader]) {
            let _ = child.kill();
            if quietly_ended(child, Duration::from_secs(10)).is_none() {
                let _ = writeln!(std::io::stderr(), "{} did not end", child.id());
            }
        }
    }
}

/// `child`'s status, once it ends within `bound`; at `bound`, it is killed and not waited for. It
/// does not panic: on an error, it does as for a `child` that does not end.
fn quietly_ended(child: &mut Child, bound: Duration) -> Option<ExitStatus> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if started.elapsed() < bound => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                return None;
            }
        }
    }
}
