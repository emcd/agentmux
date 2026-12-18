//! Execution-profile + adapter-registry loading and preflight.

use std::fs;

use agentmux::configuration::{ConfigurationRoots, load_bundle_configuration};
use tempfile::TempDir;

/// Writes a single-layer root from (relative path, contents) pairs
/// plus the bundle file, returning the roots.
fn write_root(
    temporary: &TempDir,
    bundle_toml: &str,
    files: &[(&str, String)],
) -> ConfigurationRoots {
    let root = temporary.path().join("config");
    fs::create_dir_all(root.join("bundles")).expect("create bundles");
    fs::write(root.join("bundles").join("alpha.toml"), bundle_toml)
        .expect("write bundle");
    for (relative, contents) in files {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&path, contents).expect("write file");
    }
    ConfigurationRoots::single(root)
}

fn bundle_referencing(temporary: &TempDir, reference: &str) -> String {
    format!(
        r#"
format-version = 1

[[sessions]]
id = "a"
directory = "{dir}"
{reference}
"#,
        dir = temporary.path().display()
    )
}

/// An executable stand-in the registry can name; the load check
/// requires an existing executable file.
fn fake_adapter(temporary: &TempDir) -> String {
    let path = temporary.path().join("fake-adapter");
    fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write fake adapter");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("chmod fake adapter");
    }
    path.to_string_lossy().into_owned()
}

fn registry_toml(executable: &str) -> String {
    format!(
        r#"
format-version = 1

[[adapters]]
name = "test-adapter"
executable = "{executable}"
protocol-major = 2
argument-keys = ["initial-command"]
required-argument-keys = ["initial-command"]
"#
    )
}

fn profile_toml() -> &'static str {
    r#"
format-version = 1
adapter = "test-adapter"

[pty]
initial-command = "sleep 30"
resume-command = "sleep 30"

[arguments]
initial-command = "sleep 30"
"#
}

#[test]
fn profile_with_registration_resolves_launch_record() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[
            ("adapters.toml", registry_toml(&executable)),
            ("profiles/alpha.toml", profile_toml().to_string()),
        ],
    );

    let loaded =
        load_bundle_configuration(&root, "alpha").expect("load succeeds");
    let adapter = loaded.members[0]
        .adapter
        .as_ref()
        .expect("supervised member carries a launch record");
    assert_eq!(adapter.registration, "test-adapter");
    assert_eq!(
        adapter.executable.to_string_lossy(),
        executable,
        "launch record carries the trusted resolved path"
    );
    assert_eq!(adapter.arguments.len(), 1);
    assert_eq!(adapter.arguments[0].name, "initial-command");
    assert_eq!(adapter.arguments[0].value, "sleep 30");
    assert!(
        loaded.members[0].target.session_type()
            == agentmux::configuration::SessionType::Pty,
        "profile transport subtable still selects the transport"
    );
}

#[test]
fn unknown_registration_refuses_naming_it() {
    let temporary = TempDir::new().expect("temporary");
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[("profiles/alpha.toml", profile_toml().to_string())],
    );

    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("unknown registration must refuse at load");
    assert!(
        err.to_string().contains("test-adapter"),
        "error names the missing registration: {err}"
    );
}

#[test]
fn reserved_argument_key_refuses() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let profile = profile_toml().replace(
        r#"initial-command = "sleep 30""#,
        "executable = \"/bin/true\"\ninitial-command = \"sleep 30\"",
    );
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[
            ("adapters.toml", registry_toml(&executable)),
            ("profiles/alpha.toml", profile),
        ],
    );

    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("reserved key must refuse at preflight");
    assert!(
        err.to_string().contains("executable"),
        "error names the reserved key: {err}"
    );
}

#[test]
fn undeclared_argument_key_refuses() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let profile = profile_toml()
        .replace(r#"initial-command = "sleep 30""#, "bogus-key = \"x\"");
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[
            ("adapters.toml", registry_toml(&executable)),
            ("profiles/alpha.toml", profile),
        ],
    );

    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("undeclared key must refuse at preflight");
    assert!(
        err.to_string().contains("bogus-key"),
        "error names the undeclared key: {err}"
    );
}

#[test]
fn missing_required_argument_refuses() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let profile = profile_toml().replace(
        "[arguments]\ninitial-command = \"sleep 30\"\n",
        "[arguments]\n",
    );
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[
            ("adapters.toml", registry_toml(&executable)),
            ("profiles/alpha.toml", profile),
        ],
    );

    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("missing required key must refuse at preflight");
    assert!(
        err.to_string().contains("initial-command"),
        "error names the missing required key: {err}"
    );
}

#[test]
fn arguments_without_adapter_refuse() {
    let temporary = TempDir::new().expect("temporary");
    let profile = profile_toml().replace("adapter = \"test-adapter\"\n", "");
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[("profiles/alpha.toml", profile)],
    );

    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("arguments without a registration must refuse");
    assert!(
        err.to_string().contains("[arguments]"),
        "error names the orphaned arguments: {err}"
    );
}

#[test]
fn dual_definition_refuses() {
    let temporary = TempDir::new().expect("temporary");
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"coder = "alpha""#),
        &[
            (
                "coders.toml",
                r#"
format-version = 1

[[coders]]
id = "alpha"

[coders.pty]
initial-command = "sleep 30"
resume-command = "sleep 30"
"#
                .to_string(),
            ),
            ("profiles/alpha.toml", profile_toml().to_string()),
        ],
    );

    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("dual definition must refuse as ambiguous");
    assert!(
        err.to_string().contains("alpha") && err.to_string().contains("both"),
        "error names the ambiguous id: {err}"
    );
}

#[test]
fn legacy_coder_loads_adapter_less() {
    let temporary = TempDir::new().expect("temporary");
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"coder = "alpha""#),
        &[(
            "coders.toml",
            r#"
format-version = 1

[[coders]]
id = "alpha"

[coders.pty]
initial-command = "sleep 30"
resume-command = "sleep 30"
"#
            .to_string(),
        )],
    );

    let loaded =
        load_bundle_configuration(&root, "alpha").expect("load succeeds");
    assert!(
        loaded.members[0].adapter.is_none(),
        "legacy coders normalize to adapter-less profiles"
    );
}

#[test]
fn both_launches_sources_refuse() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let registry = format!(
        r#"
format-version = 1

[[adapters]]
name = "test-adapter"
executable = "{executable}"
builtin = "agentmux-adapter"
protocol-major = 2
"#
    );
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[
            ("adapters.toml", registry),
            ("profiles/alpha.toml", profile_toml().to_string()),
        ],
    );

    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("xor violation must refuse at load");
    assert!(
        err.to_string().contains("exactly one"),
        "error names the xor rule: {err}"
    );
}

#[test]
fn protocol_major_skew_refuses() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let registry = registry_toml(&executable)
        .replace("protocol-major = 2", "protocol-major = 9");
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[
            ("adapters.toml", registry),
            ("profiles/alpha.toml", profile_toml().to_string()),
        ],
    );

    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("protocol-major skew must refuse at load");
    assert!(
        err.to_string().contains("protocol-major"),
        "error names the skew: {err}"
    );
}

#[test]
fn missing_builtin_sibling_refuses_naming_path() {
    let temporary = TempDir::new().expect("temporary");
    let registry = r#"
format-version = 1

[[adapters]]
name = "test-adapter"
builtin = "agentmux-adapter-nonexistent-xyz"
protocol-major = 2
argument-keys = ["initial-command"]
required-argument-keys = ["initial-command"]
"#
    .to_string();
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[
            ("adapters.toml", registry),
            ("profiles/alpha.toml", profile_toml().to_string()),
        ],
    );

    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("unresolvable builtin must refuse at load");
    assert!(
        err.to_string().contains("agentmux-adapter-nonexistent-xyz"),
        "error names the unresolved sibling: {err}"
    );
}

#[test]
fn session_with_both_references_refuses() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let root = write_root(
        &temporary,
        &bundle_referencing(
            &temporary,
            "coder = \"alpha\"\nprofile = \"alpha\"",
        ),
        &[
            (
                "coders.toml",
                r#"
format-version = 1

[[coders]]
id = "beta"

[coders.pty]
initial-command = "sleep 30"
resume-command = "sleep 30"
"#
                .to_string(),
            ),
            ("adapters.toml", registry_toml(&executable)),
            ("profiles/alpha.toml", profile_toml().to_string()),
        ],
    );

    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("coder+profile together must refuse");
    assert!(
        err.to_string().contains("both coder and profile"),
        "error names the dual reference: {err}"
    );
}
