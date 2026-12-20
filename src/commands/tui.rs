use std::{
    cell::RefCell,
    path::PathBuf,
    process::{Child, Command, Stdio},
    rc::Rc,
    time::Duration,
};

use crate::{
    configuration::{
        ConfigurationRoots, embedded_binding_preset,
        load_bundle_group_memberships, shipped_binding_presets,
        ui_configuration_path,
    },
    runtime::{
        bootstrap::{
            BootstrapOptions, SpawnedRelay, bootstrap_relay,
            resolve_relay_program,
        },
        error::RuntimeError,
        paths::{RelayRuntimePaths, RuntimeRoots, ui_preferences_path},
        starter::ensure_starter_configuration_layout,
        tui_session::{
            load_ui_binding_configuration, load_ui_color_scheme_name,
            resolve_tui_launch_identity,
        },
        ui_preferences::load_remembered_ui_preferences,
    },
    tui::{
        BaselineReloader, ColorDepth, ConfiguredBaseline, LaunchSelection,
        ShippedPresetChoice, color_scheme_names, resolve_named_color_scheme,
    },
};

use super::{RuntimeArguments, TuiArguments, shared};

pub(super) fn run_agentmux_tui(
    arguments: &[String],
) -> Result<(), RuntimeError> {
    if arguments
        .iter()
        .any(|value| value == "--help" || value == "-h")
    {
        print_tui_help();
        return Ok(());
    }

    let parsed = parse_tui_arguments(arguments)?;
    let roots = shared::resolve_roots(&parsed.runtime)?;
    ensure_starter_configuration_layout(&roots)?;
    let options = resolve_launch_options(&roots, &parsed)?;
    let owned_relay = ensure_tui_relay_available(
        &roots,
        &RelayRuntimePaths::resolve(&roots.state_root),
    )?;
    let run_result = crate::tui::run(options);
    // Stop the relay this TUI auto-spawned, regardless of how the TUI exited
    // (quit key, terminal signal, or a run error). A relay that was already
    // running when the TUI started is not owned here and is left untouched.
    if let Some(relay) = owned_relay {
        relay.stop(OWNED_RELAY_STOP_GRACE);
    }
    run_result
}

// The relay force-exits within its own shutdown watchdog grace (5s) of a
// termination signal; wait slightly longer so graceful teardown — pruning the
// tmux sessions it owns and reaping the tmux server — completes before the TUI
// process exits and returns the shell to the operator.
const OWNED_RELAY_STOP_GRACE: Duration = Duration::from_millis(6_000);

/// Resolves everything `run_agentmux_tui` needs from configuration, short of
/// bringing up a relay: identity, available bundles, binding group, theme,
/// and relay socket path.
///
/// Factored out of `run_agentmux_tui` so the launch seam is testable without
/// spawning a relay or opening a terminal: the TUI reads UI-surface
/// configuration here, before any relay exists to tear down on failure, and
/// a test can assert what a real `ui.toml` selects all the way into the
/// launch options the run hands to the workbench.
pub(super) fn resolve_launch_options(
    roots: &RuntimeRoots,
    parsed: &TuiArguments,
) -> Result<crate::tui::TuiLaunchOptions, RuntimeError> {
    // The interactive TUI does not require a default bundle to launch: a fresh
    // install ships no `default-bundle` (and the example bundle is empty), so an
    // eager bundle load here would crash startup.
    // Resolve available bundles first and seed the browsing context from the
    // first one when no bundle is configured; the operator picks from there.
    let available_bundles =
        load_bundle_group_memberships(&roots.configuration_roots)
            .map_err(shared::map_bundle_load_error)?
            .into_iter()
            .map(|membership| membership.bundle_name)
            .collect::<Vec<_>>();
    let resolved_session = resolve_tui_launch_identity(
        &roots.configuration_roots,
        parsed.bundle_name.as_deref(),
        parsed.session_selector.as_deref(),
        available_bundles.first().map(String::as_str),
    )?;
    // Read before the relay is brought up, so a binding group that does not
    // validate fails the launch without a relay having been spawned to tear
    // down again. A missing `ui.toml`, or one declaring no bindings, resolves
    // to no configuration and the embedded base stands.
    let bindings = load_ui_binding_configuration(&roots.configuration_roots)?;
    let configured_color_scheme =
        load_ui_color_scheme_name(&roots.configuration_roots)?;
    let color_depth = ColorDepth::from_env();
    let shipped_binding_presets = shipped_binding_presets()
        .iter()
        .map(|preset| {
            let rows = embedded_binding_preset(preset.name, preset.text)
                .map_err(|source| {
                    RuntimeError::io(
                        format!("load shipped binding preset {}", preset.name),
                        std::io::Error::other(source.to_string()),
                    )
                })?;
            Ok(ShippedPresetChoice {
                name: preset.name.to_string(),
                rows,
            })
        })
        .collect::<Result<Vec<_>, RuntimeError>>()?;
    let preferences_path = ui_preferences_path(&roots.state_root);
    let remembered = load_remembered_ui_preferences(
        &preferences_path,
        &color_scheme_names()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>(),
        &shipped_binding_presets
            .iter()
            .map(|choice| choice.name.clone())
            .collect::<Vec<_>>(),
    );
    let effective_scheme_name = remembered
        .color_scheme
        .clone()
        .or_else(|| configured_color_scheme.clone())
        .unwrap_or_else(|| "default".to_string());
    let color_scheme =
        resolve_named_color_scheme(&effective_scheme_name, color_depth)
            .expect(
                "effective color scheme was validated against the registry",
            );
    let baseline_configuration_roots = roots.configuration_roots.clone();
    let baseline_reloader = BaselineReloader::new(move || {
        Ok(ConfiguredBaseline {
            color_scheme_name: load_ui_color_scheme_name(
                &baseline_configuration_roots,
            )?,
            bindings: load_ui_binding_configuration(
                &baseline_configuration_roots,
            )?,
        })
    });
    let selection = LaunchSelection {
        configured_color_scheme,
        remembered_color_scheme: remembered.color_scheme,
        remembered_binding_presets: remembered.binding_presets,
        color_depth,
        shipped_binding_presets,
        ui_preferences_path: preferences_path,
        configured_ui_path: ui_configuration_path(&roots.configuration_roots)
            .ok()
            .filter(|path| path.exists()),
        remembered_faults: remembered.faults,
        baseline_reloader: Some(baseline_reloader),
    };
    let relay_paths = RelayRuntimePaths::resolve(&roots.state_root);
    Ok(crate::tui::TuiLaunchOptions {
        namespace: resolved_session.namespace,
        sender_session: resolved_session.session_id,
        relay_socket: relay_paths.relay_socket,
        look_lines: parsed.lines,
        available_bundles,
        bindings,
        color_scheme,
        selection,
    })
}

fn parse_tui_arguments(
    arguments: &[String],
) -> Result<TuiArguments, RuntimeError> {
    let mut parsed = TuiArguments {
        bundle_name: None,
        session_selector: None,
        lines: None,
        runtime: RuntimeArguments::default(),
    };
    let mut index = 0usize;
    while index < arguments.len() {
        if shared::parse_runtime_flag(
            arguments,
            &mut index,
            &mut parsed.runtime,
        )? {
            index += 1;
            continue;
        }
        match arguments[index].as_str() {
            "--bundle" | "--bundle-name" => {
                parsed.bundle_name = Some(shared::take_value(
                    arguments, &mut index, "--bundle",
                )?);
            },
            "--as-session" => {
                parsed.session_selector = Some(shared::take_value(
                    arguments,
                    &mut index,
                    "--as-session",
                )?);
            },
            "--lines" => {
                let value =
                    shared::take_value(arguments, &mut index, "--lines")?;
                parsed.lines = Some(shared::parse_look_lines(value.as_str())?);
            },
            unknown => {
                return Err(RuntimeError::InvalidArgument {
                    argument: unknown.to_string(),
                    message: "unknown argument".to_string(),
                });
            },
        }
        index += 1;
    }
    Ok(parsed)
}

pub(super) fn print_tui_help() {
    println!(
        "Usage: agentmux tui [--bundle NAME] [--as-session NAME] [--lines N] [--configuration-directory PATH] [--state-directory PATH] [--inscriptions-directory PATH|--logs-directory PATH]"
    );
}

// Returns the relay this TUI invocation auto-spawned, or `None` when a relay
// was already reachable at startup (systemd, a peer client, or a prior
// invocation). Ownership is gated on `BootstrapReport.spawned_relay`, which is
// true only for the single contender that actually performed the spawn: under
// the bootstrap spawn lock, other contenders merely wait for readiness, never
// run the spawn closure, and therefore never own the relay for teardown.
fn ensure_tui_relay_available(
    roots: &RuntimeRoots,
    paths: &RelayRuntimePaths,
) -> Result<Option<SpawnedRelay>, RuntimeError> {
    let relay_program = resolve_relay_program()?;
    let configuration_roots = roots.configuration_roots.clone();
    let state_root = roots.state_root.clone();
    let inscriptions_root = roots.inscriptions_root.clone();
    let relay_command = relay_program.clone();
    // The spawn closure runs on the calling thread, so a single-threaded cell
    // is sufficient to hand the spawned child back out of `bootstrap_relay`.
    let spawned: Rc<RefCell<Option<SpawnedRelay>>> =
        Rc::new(RefCell::new(None));
    let spawned_inner = Rc::clone(&spawned);
    let outcome =
        bootstrap_relay(paths, BootstrapOptions::default(), move || {
            let child = spawn_relay_host_for_tui(
                relay_command.clone(),
                configuration_roots.clone(),
                state_root.clone(),
                inscriptions_root.clone(),
            )?;
            *spawned_inner.borrow_mut() = Some(SpawnedRelay::new(child));
            Ok(())
        });
    match outcome {
        Ok(report) if report.spawned_relay => Ok(spawned.borrow_mut().take()),
        Ok(_) => Ok(None),
        Err(error) => {
            // Bootstrap can fail *after* the spawn closure already launched the
            // relay — most notably a readiness timeout in `wait_for_relay_ready`
            // once the child is live. Such a child is captured here but never
            // reaches the ownership handoff to `run_agentmux_tui`, and dropping a
            // `std::process::Child` detaches rather than kills it. Tear down the
            // relay we own on this error path so a failed `agentmux tui` startup
            // does not leave an orphaned relay — and the tmux sessions it owns —
            // running behind the returned error.
            if let Some(relay) = spawned.borrow_mut().take() {
                relay.stop(OWNED_RELAY_STOP_GRACE);
            }
            Err(error)
        },
    }
}

fn spawn_relay_host_for_tui(
    relay_program: PathBuf,
    configuration_roots: ConfigurationRoots,
    state_root: PathBuf,
    inscriptions_root: PathBuf,
) -> Result<Child, RuntimeError> {
    let mut command = Command::new(&relay_program);
    command.arg("host").arg("relay");
    // One occurrence per layer, in list order. Passing only one layer would
    // hand the relay a different configuration from the TUI that spawned it,
    // and the two would disagree about which bundles exist.
    for layer in configuration_roots.layers() {
        command.arg("--configuration-directory").arg(layer);
    }
    command
        .arg("--state-directory")
        .arg(state_root)
        .arg("--inscriptions-directory")
        .arg(inscriptions_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    isolate_process_group(&mut command);
    command
        .spawn()
        .map_err(|source| RuntimeError::RelaySpawnFailure {
            command: relay_program,
            source,
        })
}

#[cfg(unix)]
fn isolate_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    // Put the auto-spawned relay in its own process group so incidental
    // terminal signals — SIGINT on Ctrl-C, SIGHUP on window close — do not reach
    // it through the TUI's process group. The TUI is then the sole author of the
    // spawned relay's shutdown, sending an explicit signal on exit regardless of
    // how the TUI itself was torn down.
    command.process_group(0);
}

#[cfg(not(unix))]
fn isolate_process_group(_command: &mut Command) {}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use crate::runtime::paths::{RuntimeRootOverrides, RuntimeRoots};

    use super::*;

    fn write_text(path: &std::path::Path, body: &str) {
        fs::create_dir_all(path.parent().expect("config file has a parent"))
            .expect("create config dir");
        fs::write(path, body).expect("write config file");
    }

    fn launch_roots(temporary: &TempDir) -> RuntimeRoots {
        let config = temporary.path().join("config");
        let state = temporary.path().join("state");
        let inscriptions = temporary.path().join("inscriptions");
        for dir in [&config, &state, &inscriptions] {
            fs::create_dir_all(dir).expect("create root dir");
        }
        write_text(
            &config.join("policies.toml"),
            "format-version = 1\ndefault = \"default\"\n\n[[policies]]\nid = \"default\"\n\n[policies.controls]\nfind = \"home\"\nlook = \"home\"\nsend = \"home\"\n",
        );
        write_text(
            &config.join("users.toml"),
            "default-session = \"user@GLOBAL\"\n\n[[sessions]]\nid = \"user@GLOBAL\"\npolicy = \"default\"\n\n[sessions.ui]\n",
        );
        RuntimeRoots::resolve(&RuntimeRootOverrides {
            configuration_layers: vec![config],
            state_root: Some(state),
            inscriptions_root: Some(inscriptions),
        })
        .expect("resolve test roots")
    }

    fn launch_arguments() -> TuiArguments {
        TuiArguments {
            bundle_name: None,
            session_selector: None,
            lines: None,
            runtime: RuntimeArguments::default(),
        }
    }

    fn resolve_with_ui(
        temporary: &TempDir,
        ui: Option<&str>,
    ) -> crate::tui::TuiLaunchOptions {
        if let Some(body) = ui {
            write_text(&temporary.path().join("config").join("ui.toml"), body);
        }
        let roots = launch_roots(temporary);
        // Available bundles stay empty on purpose: the browsing bundle is not
        // what this pins, and an empty membership needs no tmux behind it.
        resolve_launch_options(&roots, &launch_arguments())
            .expect("launch options resolve")
    }

    #[test]
    fn launch_options_default_to_the_default_theme() {
        let temporary = TempDir::new().expect("temporary");
        let options = resolve_with_ui(&temporary, None);
        assert_eq!(options.color_scheme.name(), "default");
    }

    #[test]
    fn launch_options_carry_the_configured_theme() {
        let temporary = TempDir::new().expect("temporary");
        let options =
            resolve_with_ui(&temporary, Some("color-scheme = \"contrast\"\n"));
        assert_eq!(options.color_scheme.name(), "contrast");
    }

    #[test]
    fn launch_options_refuse_unknown_and_blank_themes() {
        for body in
            ["color-scheme = \"midnight\"\n", "color-scheme = \"  \"\n"]
        {
            let temporary = TempDir::new().expect("temporary");
            let roots = launch_roots(&temporary);
            write_text(&temporary.path().join("config").join("ui.toml"), body);
            let error = resolve_launch_options(&roots, &launch_arguments())
                .expect_err("bad color scheme must fail launch");
            let rendered = error.to_string();
            assert!(
                rendered.contains("default") && rendered.contains("contrast"),
                "launch error names the built-ins: {rendered}"
            );
        }
    }

    /// A remembered pin never masks an invalid configured scheme: the
    /// configured name is validated at launch whether or not a pin exists.
    #[test]
    fn launch_options_refuse_unknown_scheme_even_with_a_pin() {
        let temporary = TempDir::new().expect("temporary");
        let roots = launch_roots(&temporary);
        write_text(
            &temporary.path().join("config").join("ui.toml"),
            "color-scheme = \"midnight\"\n",
        );
        write_text(
            &temporary.path().join("state").join("ui-preferences.toml"),
            "version = 1\ncolor-scheme = \"contrast\"\n",
        );
        let error = resolve_launch_options(&roots, &launch_arguments())
            .expect_err("unknown configured scheme must fail despite the pin");
        assert!(
            error.to_string().contains("midnight"),
            "error names the offending configured value: {error}"
        );
    }

    #[test]
    fn launch_options_carry_the_launch_identity() {
        let temporary = TempDir::new().expect("temporary");
        let options =
            resolve_with_ui(&temporary, Some("color-scheme = \"contrast\"\n"));
        // Session resolution is independent of theming; the point here is
        // that the same launch path carries both.
        assert_eq!(options.sender_session, "user@GLOBAL".to_string());
        assert_eq!(options.color_scheme.name(), "contrast");
    }
}
