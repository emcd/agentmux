//! CLI coverage for `agentmux check configuration` selection provenance:
//! effective color scheme and binding presets with their sources,
//! including remembered pins shadowing configured values.

use std::{fs, process::Command};

use tempfile::TempDir;

use super::helpers::*;

fn config_and_state(
    temporary: &TempDir,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let config_root = temporary.path().join("config");
    let state_root = temporary.path().join("state");
    fs::create_dir_all(&config_root).expect("create config root");
    fs::create_dir_all(&state_root).expect("create state root");
    (config_root, state_root)
}

fn run_check(
    config_root: &std::path::Path,
    state_root: &std::path::Path,
) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_agentmux"))
        .args([
            "check",
            "configuration",
            "alpha",
            "--configuration-directory",
            config_root.to_str().expect("config root utf8"),
            "--state-directory",
            state_root.to_str().expect("state root utf8"),
        ])
        .output()
        .expect("run agentmux check configuration");
    assert!(
        output.status.success(),
        "check should succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn check_reports_remembered_scheme_shadowing_configured() {
    let temporary = TempDir::new().expect("temporary");
    let (config_root, state_root) = config_and_state(&temporary);
    write_bundle_configuration(&config_root, "alpha", None, &["a"]);
    fs::write(config_root.join("ui.toml"), "color-scheme = \"contrast\"\n")
        .expect("write ui.toml");
    fs::write(
        state_root.join("ui-preferences.toml"),
        "version = 1\ncolor-scheme = \"solarized-dark\"\n",
    )
    .expect("write remembered preferences");

    let stdout = run_check(&config_root, &state_root);

    assert!(
        stdout.contains("color-scheme: solarized-dark (remembered:"),
        "remembered scheme reported effective: {stdout}"
    );
    assert!(
        stdout.contains("configured: contrast in"),
        "shadowed configured scheme named: {stdout}"
    );
    assert!(
        stdout.contains("binding-presets: [] (built-in default)"),
        "unpinned presets report the built-in baseline: {stdout}"
    );
}

#[test]
fn check_reports_configured_scheme_without_a_pin() {
    let temporary = TempDir::new().expect("temporary");
    let (config_root, state_root) = config_and_state(&temporary);
    write_bundle_configuration(&config_root, "alpha", None, &["a"]);
    fs::write(config_root.join("ui.toml"), "color-scheme = \"contrast\"\n")
        .expect("write ui.toml");

    let stdout = run_check(&config_root, &state_root);

    assert!(
        stdout.contains("color-scheme: contrast (configured:"),
        "configured scheme reported with its path: {stdout}"
    );
}

#[test]
fn check_reports_corrupt_remembered_file_and_still_succeeds() {
    let temporary = TempDir::new().expect("temporary");
    let (config_root, state_root) = config_and_state(&temporary);
    write_bundle_configuration(&config_root, "alpha", None, &["a"]);
    fs::write(config_root.join("ui.toml"), "color-scheme = \"contrast\"\n")
        .expect("write ui.toml");
    fs::write(
        state_root.join("ui-preferences.toml"),
        "version = 99\ncolor-scheme = \"solarized-dark\"\n",
    )
    .expect("write unsupported remembered preferences");

    let stdout = run_check(&config_root, &state_root);

    assert!(
        stdout.contains("remembered preferences:"),
        "the ignored pin fault is reported: {stdout}"
    );
    assert!(
        stdout.contains("color-scheme: contrast (configured:"),
        "configured scheme wins after the corrupt pin is dropped: {stdout}"
    );
}
