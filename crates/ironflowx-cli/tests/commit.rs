//! `build/commit.rs` in repositories that git makes: the commit that `version` names, and the files
//! that the build script watches. Each test moves HEAD's commit as a user can, and checks that a
//! file on the list from before the move changed, so Cargo runs the script again. Between the
//! moves, it checks that each file on the list is there, and that the script's own git commands
//! change none of them, so a build with no change runs no script.

#[path = "../build/commit.rs"]
mod commit;

use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime};

/// The bound on one git command. One ends in less than a second on a machine with no load.
const BOUND: Duration = Duration::from_secs(60);

#[test]
fn a_packed_branch_in_a_linked_worktree() {
    // The app's case (#111): a worktree on a branch that `git pack-refs` packed.
    let (_dir, root) = root();
    let (repo, wt) = (root.join("r"), root.join("wt"));
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(&repo, &["worktree", "add", "-q", "-b", "side", "../wt"]);
    must(&repo, &["pack-refs", "--all"]);
    let git = repo.join(".git");
    let head = path(&git, "worktrees/wt/HEAD");
    assert!(!git.join("refs/heads/side").exists());
    // A commit on the branch.
    let files = at_rest(&wt);
    moved(&wt, &files, |wt| commit(wt, "two"));
    watching(&files, &[&head, &path(&git, "logs/refs/heads/side")]);
    watching(&at_rest(&wt), &[&head, &path(&git, "refs/heads/side")]);
    // A move from the other worktree, after the next pack.
    must(&repo, &["pack-refs", "--all"]);
    let files = at_rest(&wt);
    moved(&wt, &files, |_| {
        must(&repo, &["update-ref", "refs/heads/side", "main"])
    });
    watching(&files, &[&head, &path(&git, "logs/refs/heads/side")]);
}

#[test]
fn a_branch_with_no_file_and_no_reflog_runs_the_script_at_each_build() {
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    let git = repo.join(".git");
    let watched = [path(&git, "HEAD"), path(&git, "logs/refs/heads/main")];
    // No commit yet: the branch has neither.
    assert_eq!(commit::commit(&runner(&repo)), None);
    assert_eq!(commit::watched(&runner(&repo)), watched);
    assert!(!Path::new(&watched[1]).exists());
    // Packed, with its reflog removed.
    commit(&repo, "one");
    must(&repo, &["pack-refs", "--all"]);
    std::fs::remove_file(&watched[1]).unwrap();
    assert!(commit::commit(&runner(&repo)).is_some());
    assert_eq!(commit::watched(&runner(&repo)), watched);
    assert!(!Path::new(&watched[1]).exists());
}

#[test]
fn a_loose_branch_with_no_reflog() {
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    let git = repo.join(".git");
    std::fs::remove_file(git.join("logs/refs/heads/main")).unwrap();
    let files = at_rest(&repo);
    let no_reflog = ["-c", "core.logAllRefUpdates=false"];
    moved(&repo, &files, |repo| {
        must(
            repo,
            &[
                &no_reflog[..],
                &["commit", "-q", "--allow-empty", "-m", "two"],
            ]
            .concat(),
        )
    });
    watching(
        &files,
        &[&path(&git, "HEAD"), &path(&git, "refs/heads/main")],
    );
}

#[test]
fn a_chain_of_symbolic_refs() {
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
    let files = at_rest(&repo);
    moved(&repo, &files, |repo| {
        must(
            repo,
            &["symbolic-ref", "refs/heads/alias", "refs/heads/probe"],
        )
    });
    watching(&files, &[&head, &alias, &path(&git, "refs/heads/main")]);
    watching(
        &at_rest(&repo),
        &[&head, &alias, &path(&git, "refs/heads/probe")],
    );
}

#[test]
fn a_cycle_of_symbolic_refs() {
    // HEAD then names no commit, and `version` names none.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(&repo, &["symbolic-ref", "refs/heads/a", "refs/heads/b"]);
    must(&repo, &["symbolic-ref", "refs/heads/b", "refs/heads/a"]);
    must(&repo, &["symbolic-ref", "HEAD", "refs/heads/a"]);
    let git = repo.join(".git");
    let head = path(&git, "HEAD");
    let (a, b) = (path(&git, "refs/heads/a"), path(&git, "refs/heads/b"));
    assert_eq!(commit::commit(&runner(&repo)), None);
    // Out of the cycle, to the branch.
    let files = at_rest(&repo);
    moved(&repo, &files, |repo| {
        must(repo, &["symbolic-ref", "refs/heads/b", "refs/heads/main"])
    });
    watching(&files, &[&head, &a, &b]);
    watching(
        &at_rest(&repo),
        &[&head, &a, &b, &path(&git, "refs/heads/main")],
    );
}

#[test]
fn a_git_without_no_recurse() {
    // As a git before 2.39 does, which does not know the option.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    let git = repo.join(".git");
    let real = runner(&repo);
    let old = |args: &[&str]| {
        if args.contains(&"--no-recurse") {
            None
        } else {
            real(args)
        }
    };
    let watched = [path(&git, "HEAD"), path(&git, "refs/heads/main")];
    assert_eq!(commit::watched(&old), watched);
}

#[test]
fn a_branch_whose_name_ends_in_a_space_that_is_not_ascii() {
    // A trim of the name would give `main`, whose reflog does not move.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(&repo, &["checkout", "-q", "-b", "main\u{a0}"]);
    must(&repo, &["pack-refs", "--all"]);
    let git = repo.join(".git");
    let files = at_rest(&repo);
    moved(&repo, &files, |repo| commit(repo, "two"));
    let reflog = path(&git, "logs/refs/heads/main\u{a0}");
    watching(&files, &[&path(&git, "HEAD"), &reflog]);
}

#[test]
fn a_branch_whose_name_is_not_utf8_runs_the_script_at_each_build() {
    // Packed, as git packs it: macOS's file system refuses a file name that is not UTF-8.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    let commit = commit(&repo, "one");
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
    let watched = [
        path(&git, "HEAD"),
        path(&git, "logs/refs/heads/main\u{fffd}"),
    ];
    assert_eq!(commit::watched(&runner(&repo)), watched);
    assert!(!Path::new(&watched[1]).exists());
    assert_eq!(commit::commit(&runner(&repo)), Some(commit));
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
    let files = at_rest(&repo);
    moved(&repo, &files, |repo| commit(repo, "two"));
    watching(&files, &[&head]);
    let files = at_rest(&repo);
    moved(&repo, &files, |repo| {
        must(repo, &["checkout", "-q", "main"])
    });
    watching(&files, &[&head]);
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
    let files = at_rest(&repo);
    moved(&repo, &files, |repo| commit(repo, "two"));
    watching(&files, &[&shared]);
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
        let files = at_rest(&wt);
        moved(&wt, &files, step);
        watching(&files, &[&own, &shared]);
    }
}

#[test]
fn a_git_that_fails_for_a_reflog_path() {
    // The branch's file is then watched, though it is not there.
    let (_dir, root) = root();
    let repo = root.join("r");
    must(&root, &["init", "-q", "r"]);
    commit(&repo, "one");
    must(&repo, &["pack-refs", "--all"]);
    let git = repo.join(".git");
    let real = runner(&repo);
    let failing = |args: &[&str]| {
        if args.iter().any(|arg| arg.starts_with("logs/")) {
            None
        } else {
            real(args)
        }
    };
    let watched = [path(&git, "HEAD"), path(&git, "refs/heads/main")];
    assert_eq!(commit::watched(&failing), watched);
    assert!(!Path::new(&watched[1]).exists());
}

#[test]
fn outside_a_checkout() {
    let (_dir, root) = root();
    assert_eq!(commit::watched(&runner(&root)), Vec::<String>::new());
    assert_eq!(commit::commit(&runner(&root)), None);
}

/// Each file's bytes and time of change, in order; `None` for a file that is not there.
type Files = Vec<(String, Option<(Vec<u8>, SystemTime)>)>;

fn files(paths: &[String]) -> Files {
    let read = |path: &String| {
        let bytes = std::fs::read(path).ok()?;
        let time = std::fs::metadata(path).ok()?.modified().unwrap();
        Some((bytes, time))
    };
    paths
        .iter()
        .map(|path| (path.clone(), read(path)))
        .collect()
}

/// The files that the script watches in `cwd`, as they are now. Checks that a build with no change
/// runs no script: each file is there, and the script's git commands, as a build runs them, change
/// none of them.
fn at_rest(cwd: &Path) -> Files {
    let git = runner(cwd);
    let watched = commit::watched(&git);
    let before = files(&watched);
    let missing: Vec<_> = before.iter().filter(|(_, file)| file.is_none()).collect();
    assert!(missing.is_empty(), "not there: {missing:?}");
    assert_eq!(commit::watched(&git), watched);
    commit::commit(&git);
    let changed = files(&watched) != before;
    assert!(!changed, "the script's git commands changed {watched:?}");
    before
}

/// Checks that `files` are of the paths `expected`, in order.
fn watching(files: &Files, expected: &[&str]) {
    let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, expected);
}

/// Moves HEAD's commit with `step`, and checks that Cargo runs the script again after `before`: a
/// file on the list is not there now, or its bytes changed. A HEAD that names no commit moves when
/// it names one.
fn moved(cwd: &Path, before: &Files, step: impl Fn(&Path) -> String) {
    let commit = commit::commit(&runner(cwd));
    step(cwd);
    let now = commit::commit(&runner(cwd));
    assert!(now.is_some() && now != commit, "the step did not move HEAD");
    let paths: Vec<String> = before.iter().map(|(path, _)| path.clone()).collect();
    let now = files(&paths);
    let changed = before
        .iter()
        .zip(&now)
        .any(|((_, old), (_, new))| match (old, new) {
            (Some((old, _)), Some((new, _))) => old != new,
            _ => true,
        });
    assert!(changed, "no file of {paths:?} changed");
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
fn runner(cwd: &Path) -> impl Fn(&[&str]) -> Option<Vec<u8>> + '_ {
    move |args| {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let ran = run(cwd, &args);
        ran.status.success().then_some(ran.out)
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

/// Runs git in `cwd` with no configuration but this test's, and with no `GIT_` variable of the
/// test's environment, such as the `GIT_DIR` that a hook sets. Git does not look for a repository
/// above the system's temporary directory. Its output goes to files: a pipe that another test
/// starts a child while this test opens stays open in that child (#72), and the read of it waits.
fn run(cwd: &Path, args: &[&OsStr]) -> Ran {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }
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
    let status = ended(child, BOUND);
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

/// `child`'s status, once it ends within `bound`; at `bound`, it is killed and reaped.
fn ended(child: &mut Child, bound: Duration) -> Option<ExitStatus> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if started.elapsed() >= bound {
            child.kill().unwrap();
            child.wait().unwrap();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
