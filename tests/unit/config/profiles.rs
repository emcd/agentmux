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
payload-format = "paste-text"
"#
    )
}

fn profile_toml() -> &'static str {
    r#"
format-version = 2
adapter = "test-adapter"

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
            == agentmux::configuration::SessionType::Adapter,
        "profile members carry the generic adapter target"
    );
    assert_eq!(
        loaded.members[0]
            .adapter
            .as_ref()
            .expect("record")
            .payload_format,
        agentmux::configuration::PayloadFormat::PasteText,
        "the registration payload-format contract rides the record"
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
        err.to_string().contains("must name an adapter"),
        "error names the missing registration: {err}"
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
payload-format = "paste-text"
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

/// Template render pins (corrected-schema acceptance): arguments
/// render once per member at resolution — scalar raw within one
/// argv value, command placement/quoting, literal opaque — with
/// fresh/resume conditional selection by the native session
/// handle BEFORE expansion. Two sessions sharing one profile
/// compile different records; launch argv carries the expanded
/// pairs. A literal-kind value carrying brace text stays
/// byte-for-byte (the bypass-render falsification shape: if
/// rendering were skipped entirely, the scalar/command values
/// below would appear with literal `{{...}}` and fail).
#[test]
fn template_arguments_render_per_member_with_fresh_resume_selection() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let registry = format!(
        r#"
format-version = 1

[[adapters]]
name = "test-adapter"
executable = "{executable}"
protocol-major = 2
argument-keys = ["initial-command", "resume-command", "directory", "pattern"]
required-argument-keys = ["initial-command"]
payload-format = "paste-text"

[adapters.argument-templates]
initial-command = "command"
resume-command = "command"
directory = "scalar"

[[adapters.conditional-arguments]]
destination = "initial-command"
fresh = "initial-command"
resume = "resume-command"
"#
    );
    let profile = r#"
format-version = 2
adapter = "test-adapter"

[arguments]
initial-command = "run {{session-directory}} {{project-name}}"
resume-command = "resume {{coder-session-id}}"
directory = "{{session-directory}}"
pattern = "{{session-directory}}"
"#;
    let alpha_dir = temporary.path().join("alpha-dir");
    let beta_dir = temporary.path().join("beta dir");
    let bundle = format!(
        r#"
format-version = 1

[[sessions]]
id = "a"
directory = "{alpha}"
profile = "alpha-prof"

[[sessions]]
id = "b"
directory = "{beta}"
profile = "alpha-prof"
coder-session-id = "sess-b"
"#,
        alpha = alpha_dir.display(),
        beta = beta_dir.display()
    );
    let root = write_root(
        &temporary,
        &bundle,
        &[
            ("adapters.toml", registry),
            ("profiles/alpha-prof.toml", profile.to_string()),
        ],
    );
    let loaded =
        load_bundle_configuration(&root, "alpha").expect("load succeeds");
    let member_a = &loaded.members[0];
    let member_b = &loaded.members[1];
    let arg = |member: &agentmux::configuration::BundleMember, key: &str| {
        member
            .adapter
            .as_ref()
            .expect("supervised record")
            .arguments
            .iter()
            .find(|entry| entry.name == key)
            .map(|entry| entry.value.clone())
    };
    // Fresh member: command template rendered with shell-quoted
    // directory and derived project name; scalar directory raw.
    assert_eq!(
        arg(member_a, "directory").as_deref(),
        Some(alpha_dir.to_string_lossy().as_ref()),
        "scalar substitution is raw within one argv value"
    );
    let fresh_command = arg(member_a, "initial-command").expect("fresh pair");
    assert!(
        fresh_command.contains(&format!("'{}'", alpha_dir.display()))
            && fresh_command.contains("alpha-dir")
            && !fresh_command.contains("{{"),
        "command template expanded with quoting: {fresh_command}"
    );
    assert_eq!(
        arg(member_a, "resume-command"),
        None,
        "conditional sources collapse into the destination pair"
    );
    assert_eq!(
        arg(member_a, "pattern").as_deref(),
        Some("{{session-directory}}"),
        "literal-kind values are opaque, braces included"
    );
    // Resume member: the resume source selected before expansion;
    // its template never touches the (space-bearing) fresh path.
    assert_eq!(
        arg(member_b, "initial-command").as_deref(),
        Some("resume sess-b"),
        "conditional destination carries the resume rendering"
    );
    assert_eq!(
        arg(member_b, "directory").as_deref(),
        Some(beta_dir.to_string_lossy().as_ref()),
        "scalar directory with a space stays one raw argv value"
    );

    // Launch argv carries the expanded pairs (chain to the spawn
    // boundary the directive's acceptance names).
    let config = agentmux::transports::build_supervisor_config(member_a)
        .expect("supervisor config builds");
    assert!(
        config.args.iter().any(|arg| arg.contains("{{")),
        "no literal placeholder reaches adapter argv: {:?}",
        config.args
    );
    assert!(
        config.args.windows(2).any(|pair| pair[0] == "--directory"
            && pair[1] == alpha_dir.to_string_lossy()),
        "argv carries the expanded scalar pair: {:?}",
        config.args
    );
}

/// The retired transport subtable refuses at load with a
/// migration message naming the corrected schema.
#[test]
fn old_transport_subtable_refuses_with_migration_message() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[
            ("adapters.toml", registry_toml(&executable)),
            (
                "profiles/alpha.toml",
                r#"
format-version = 2
adapter = "test-adapter"

[tmux]
initial-command = "sleep 30"
resume-command = "sleep 30"

[arguments]
initial-command = "sleep 30"
"#
                .to_string(),
            ),
        ],
    );
    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("retired subtable must refuse");
    let message = err.to_string();
    assert!(
        message.contains("retired transport subtable [tmux]")
            && message.contains("[arguments]"),
        "error names the retired shape and the migration: {err}"
    );
}

/// An unknown placeholder in a scalar argument refuses load,
/// attributed to the session and argument key.
#[test]
fn unknown_scalar_placeholder_refuses_naming_argument() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let registry = format!(
        r#"
format-version = 1

[[adapters]]
name = "test-adapter"
executable = "{executable}"
protocol-major = 2
argument-keys = ["directory"]
payload-format = "paste-text"

[adapters.argument-templates]
directory = "scalar"
"#
    );
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[
            ("adapters.toml", registry),
            (
                "profiles/alpha.toml",
                r#"
format-version = 2
adapter = "test-adapter"

[arguments]
directory = "{{bogus-var}}"
"#
                .to_string(),
            ),
        ],
    );
    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("unknown placeholder must refuse");
    assert!(
        err.to_string().contains("argument 'directory'")
            && err.to_string().contains("{{bogus-var}}"),
        "error attributes session argument and placeholder: {err}"
    );
}

/// A conditional destination the owner reserves refuses at
/// registry load: compilation must never synthesize a reserved
/// flag (it would land after the supervisor's own argv).
#[test]
fn reserved_conditional_destination_refuses() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let registry = format!(
        r#"
format-version = 1

[[adapters]]
name = "test-adapter"
executable = "{executable}"
protocol-major = 2
argument-keys = ["executable", "initial-command", "resume-command"]
payload-format = "paste-text"

[[adapters.conditional-arguments]]
destination = "executable"
fresh = "initial-command"
resume = "resume-command"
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
        .expect_err("reserved destination must refuse");
    assert!(
        err.to_string().contains("owner-reserved")
            && err.to_string().contains("executable"),
        "error names the reserved destination: {err}"
    );
}

/// Cross-binding collisions refuse order-independently: a key
/// that is one binding's destination and another's source makes
/// conditional application order matter, so it is rejected.
#[test]
fn cross_binding_conditional_collision_refuses() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let registry = format!(
        r#"
format-version = 1

[[adapters]]
name = "test-adapter"
executable = "{executable}"
protocol-major = 2
argument-keys = ["a", "b", "c", "d", "x", "y"]
payload-format = "paste-text"

[[adapters.conditional-arguments]]
destination = "x"
fresh = "a"
resume = "b"

[[adapters.conditional-arguments]]
destination = "y"
fresh = "x"
resume = "d"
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
        .expect_err("cross-binding collision must refuse");
    assert!(
        err.to_string().contains("collide"),
        "error names the collision: {err}"
    );
}

/// An authored value at a conditional destination that is not
/// one of its sources is ambiguous (compilation would silently
/// overwrite it) and refuses at preflight naming the key.
#[test]
fn authored_conditional_destination_refuses() {
    let temporary = TempDir::new().expect("temporary");
    let executable = fake_adapter(&temporary);
    let registry = format!(
        r#"
format-version = 1

[[adapters]]
name = "test-adapter"
executable = "{executable}"
protocol-major = 2
argument-keys = ["dest", "fresh", "resume"]
payload-format = "paste-text"

[[adapters.conditional-arguments]]
destination = "dest"
fresh = "fresh"
resume = "resume"
"#
    );
    let profile = r#"
format-version = 2
adapter = "test-adapter"

[arguments]
dest = "authored"
fresh = "f"
"#;
    let root = write_root(
        &temporary,
        &bundle_referencing(&temporary, r#"profile = "alpha""#),
        &[
            ("adapters.toml", registry),
            ("profiles/alpha.toml", profile.to_string()),
        ],
    );
    let err = load_bundle_configuration(&root, "alpha")
        .expect_err("ambiguous authored destination must refuse");
    assert!(
        err.to_string().contains("argument 'dest'")
            && err.to_string().contains("conditional destination"),
        "error attributes the ambiguous destination: {err}"
    );
}
