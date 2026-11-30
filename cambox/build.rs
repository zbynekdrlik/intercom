//! Puts the git commit into the binary, so a test build can never be taken for the release.
//! CI sets `INTERCOM_GIT_COMMIT`. A local build asks git, and a changed tree gets `-dirty`.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_string())
}

fn local_commit() -> String {
    let Some(commit) = git(&["rev-parse", "HEAD"]) else {
        return "unknown".to_string();
    };
    match git(&["status", "--porcelain", "--untracked-files=no"]).as_deref() {
        Some("") => commit,
        _ => format!("{commit}-dirty"),
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=INTERCOM_GIT_COMMIT");
    // HEAD's log changes with every commit, checkout and merge.
    println!("cargo:rerun-if-changed=../.git/logs/HEAD");
    // Any change to the tree: the index moves with `git add`, the sources with every edit.
    println!("cargo:rerun-if-changed=../.git/index");
    for dir in ["src", "../audio/src", "../vban/src"] {
        println!("cargo:rerun-if-changed={dir}");
    }
    let commit = std::env::var("INTERCOM_GIT_COMMIT")
        .ok()
        .filter(|commit| !commit.is_empty())
        .unwrap_or_else(local_commit);
    println!("cargo:rustc-env=INTERCOM_GIT_COMMIT={commit}");
}
