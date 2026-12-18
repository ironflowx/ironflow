//! Generates the commands from the proto (D52), and names the commit for `version`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let set = ironflowx_proto::wire::FILE_DESCRIPTOR_SET;
    if let Err(e) = ironflowx_codegen::generate(set, &out) {
        println!("cargo::error={e}");
    }
    println!("cargo::rerun-if-changed=build.rs");
    // A checkout writes HEAD, and a commit the branch it names, if any. A packed branch has no
    // file until a commit writes one, and that commit also adds a line to the branch's reflog, so
    // the reflog stands in for the file. Cargo takes a file that is not there for a changed one,
    // so a packed branch with no reflog runs this script again at each build.
    let mut watched = vec![git_path("HEAD")];
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watched.push(match git_path(&branch) {
            Some(file) if !Path::new(&file).exists() => {
                git_path(&format!("logs/{branch}")).or(Some(file))
            }
            file => file,
        });
    }
    for path in watched.into_iter().flatten() {
        println!("cargo::rerun-if-changed={path}");
    }
    let commit = git(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    println!("cargo::rustc-env=IRONFLOWX_COMMIT={commit}");
}

/// The path of `name` in the repository, a worktree's own or shared; `None` outside a checkout.
fn git_path(name: &str) -> Option<String> {
    git(&["rev-parse", "--path-format=absolute", "--git-path", name])
}

/// The line git prints; `None` outside a checkout.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let line = String::from_utf8(out.stdout).ok()?;
    out.status.success().then(|| line.trim().to_owned())
}
