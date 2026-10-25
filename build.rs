use std::process::Command;

fn main() {
    // Stamp the TUI's own revision into the binary so `cockatiel_info` can
    // show exactly which build the operator is running. Mirrors the engine's
    // build script; `unknown` keeps the build alive outside a git checkout.
    println!("cargo:rerun-if-changed=build.rs");
    let git = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|hash| !hash.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=COCKATIEL_TUI_GIT_HASH={git}");
}
