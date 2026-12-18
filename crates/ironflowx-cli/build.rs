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
    // Cargo runs the script in the directory of this crate.
    let here = std::env::current_dir().expect("a current directory");
    let git = |args: &[&str]| {
        let mut git = Command::new("git");
        commit::strip(&mut git, std::env::vars_os().map(|(name, _)| name));
        let out = git.args(args).current_dir(&here).output().ok()?;
        Some((out.status.code()?, out.stdout))
    };
    let read = commit::read(&git, &here);
    match read.watched {
        Some(paths) => {
            for path in paths {
                println!("cargo::rerun-if-changed={path}");
            }
        }
        // A path that this script never writes, so that Cargo runs it at each build.
        None => println!("cargo::rerun-if-changed={}", out.join("never").display()),
    }
    let commit = read.commit.unwrap_or_else(|| "unknown".to_owned());
    println!("cargo::rustc-env=IRONFLOWX_COMMIT={commit}");
}
