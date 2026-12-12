fn git_output(args: &[&str]) -> Option<String> {
    std::process::Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|text| !text.is_empty())
}

/// The build commit embedded in the app-version payload: the full HEAD hash
/// of the tree being compiled. Tracked modifications at build time append
/// "-dirty" (untracked build output does not count), so a clean-checkout
/// build reports the plain hash; git unavailable or unexpected output is
/// "unknown", never blank.
fn build_commit() -> String {
    let Some(hash) = git_output(&["rev-parse", "HEAD"]) else {
        return "unknown".to_string();
    };
    if hash.len() != 40 || !hash.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return "unknown".to_string();
    }
    let dirty = git_output(&["status", "--porcelain", "--untracked-files=no"])
        .map(|text| !text.is_empty())
        .unwrap_or(false);
    if dirty { format!("{hash}-dirty") } else { hash }
}

fn git_head_path() -> Option<String> {
    git_output(&["rev-parse", "--path-format=absolute", "--git-path", "HEAD"])
}

fn main() {
    println!("cargo:rerun-if-changed=windows-test-manifest.xml");
    // `generate_context!` embeds the built renderer at compile time. Without
    // this dependency a renderer-only change leaves the old frontend in the
    // binary and produces a distributable that looks new but is not.
    println!("cargo:rerun-if-changed=../tauri-dist/frontend");
    // About-row build commit: compiled in from git at build time (see
    // build_commit above); rerun when HEAD moves so the hash never camps
    // on a previous checkout.
    println!("cargo:rustc-env=ARC_POWER_BUILD_COMMIT={}", build_commit());
    if let Some(head) = git_head_path() {
        println!("cargo:rerun-if-changed={head}");
    }
    // The transitional distribution retains the existing application's admin
    // model. Debug mock development stays unelevated; production privilege
    // separation remains a separate migration gate.
    let attributes = if std::env::var("PROFILE").as_deref() == Ok("release") {
        tauri_build::Attributes::new().windows_attributes(
            tauri_build::WindowsAttributes::new().app_manifest(include_str!("windows-test-manifest.xml")))
    } else { tauri_build::Attributes::new() };
    tauri_build::try_build(attributes).expect("Arc Power native resource build failed");
}
