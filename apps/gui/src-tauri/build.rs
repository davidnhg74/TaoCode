use std::process::Command;

/// Stamps the binary with the commit and build date.
///
/// This exists because of a real failure, twice: the user kept running an
/// older `.app` than the one on disk and reported features missing that had
/// shipped — first saved conversations, then everything after them. Nothing in
/// the window said which build it was, so the only way to find out was to ask
/// me and have me inspect the process. A version a user can read is the fix.
fn main() {
    // Short commit, with a `+` when the tree had uncommitted changes. An
    // unmarked dev build that does not match any commit is worse than no
    // version at all.
    let sha = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false);

    println!(
        "cargo:rustc-env=TAO_BUILD_COMMIT={sha}{}",
        if dirty { "+" } else { "" }
    );

    // Date only. A wall-clock time would change on every rebuild and make
    // the build look different when nothing had.
    let date = Command::new("date")
        .args(["+%Y-%m-%d"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=TAO_BUILD_DATE={date}");

    // Without this the stamp is baked once and then never refreshed, which is
    // exactly the kind of quietly-stale value this is meant to prevent.
    println!("cargo:rerun-if-changed=../../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../../.git/index");

    tauri_build::build()
}
