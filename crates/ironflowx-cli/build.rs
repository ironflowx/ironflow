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
    // The variables that name another repository.
    for name in ["GIT_DIR", "GIT_COMMON_DIR"] {
        println!("cargo::rerun-if-env-changed={name}");
    }
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).output().ok()?;
        out.status.success().then_some(out.stdout)
    };
    for path in commit::watched(&git) {
        println!("cargo::rerun-if-changed={path}");
    }
    let commit = commit::commit(&git).unwrap_or_else(|| "unknown".to_owned());
    println!("cargo::rustc-env=IRONFLOWX_COMMIT={commit}");
}
