//! Bakes the git tag the binary was built from into `VM_VERSION`.

use std::process::Command;

fn git(args: &[&str]) -> String {
    let output = Command::new("git").args(args).output().expect("failed to run git");
    assert!(output.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).expect("git output is UTF-8").trim().to_owned()
}

fn main() {
    // A new commit, checkout or tag changes these.
    let git_dir = git(&["rev-parse", "--absolute-git-dir"]);
    let common_dir = git(&["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    println!("cargo:rerun-if-changed={git_dir}/HEAD");
    println!("cargo:rerun-if-changed={common_dir}/refs");
    println!("cargo:rerun-if-changed={common_dir}/packed-refs");
    println!("cargo:rerun-if-changed=build.rs");
    // The error report endpoint is baked in by the build, when it has one.
    println!("cargo:rerun-if-env-changed=VM_ERROR_REPORT_URL");
    println!("cargo:rerun-if-env-changed=VM_ERROR_REPORT_TOKEN");
    println!("cargo:rustc-env=VM_VERSION={}", git(&["describe", "--tags", "--always"]));
}
