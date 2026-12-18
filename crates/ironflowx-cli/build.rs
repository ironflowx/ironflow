//! Generates the commands from the proto (D52), and names the commit for `version`.

use std::path::PathBuf;
use std::process::Command;

#[path = "build/commit.rs"]
mod commit;

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let set = ironflowx_proto::wire::FILE_DESCRIPTOR_SET;
    if let Err(e) = ironflowx_codegen::generate(set, &out) {
        println!("cargo::error={e}");
    }
    println!("cargo::rerun-if-changed=build.rs");
    // With no `GIT_` variable, git reads the checkout that holds this crate, whatever the
    // variables name, so a change of them changes no commit.
    let git = |args: &[&str]| {
        let mut git = Command::new("git");
        for (name, _) in std::env::vars_os() {
            if name.as_encoded_bytes().starts_with(b"GIT_") {
                git.env_remove(name);
            }
        }
        let out = git.args(args).output().ok()?;
        Some((out.status.code()?, out.stdout))
    };
    match commit::watched(&git) {
        Some(paths) => {
            for path in paths {
                println!("cargo::rerun-if-changed={path}");
            }
        }
        // A path that this script never writes, so that Cargo runs it at each build.
        None => println!("cargo::rerun-if-changed={}", out.join("never").display()),
    }
    let commit = commit::commit(&git).unwrap_or_else(|| "unknown".to_owned());
    println!("cargo::rustc-env=IRONFLOWX_COMMIT={commit}");
}
