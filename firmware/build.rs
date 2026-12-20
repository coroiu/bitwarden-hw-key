use std::process::Command;

fn main() {
    let target = build_target::target();

    if target.arch == build_target::Arch::Xtensa {
        // ESP32 build setup
        embuild::espidf::sysenv::output();
    } else {
        // Desktop build - no special setup needed
    }

    emit_build_identity();
}

/// `GIT_HASH`, `BHK_FEATURES` (all enabled cargo features, comma separated)
/// and `BHK_FEATURE_SUFFIX` (`+name` for each opt-in one, so two feature
/// builds of one commit get different build ids).
fn emit_build_identity() {
    // Git state changes without any file of this package changing, so re-run
    // on every build: a path that never exists is always "changed".
    println!("cargo:rerun-if-changed=always-rerun");

    let git_hash = Command::new("git")
        .args(["describe", "--always", "--dirty"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map_or_else(|| "unknown".to_string(), |hash| hash.trim().to_string());

    let mut features: Vec<String> = std::env::vars()
        .filter_map(|(key, _)| key.strip_prefix("CARGO_FEATURE_").map(|name| name.to_lowercase().replace('_', "-")))
        .collect();
    features.sort();

    let mut suffix = String::new();
    for name in features.iter().filter(|name| !matches!(name.as_str(), "default" | "std" | "alloc")) {
        suffix.push('+');
        suffix.push_str(name);
    }

    println!("cargo:rustc-env=GIT_HASH={git_hash}");
    println!("cargo:rustc-env=BHK_FEATURES={}", features.join(","));
    println!("cargo:rustc-env=BHK_FEATURE_SUFFIX={suffix}");
}
