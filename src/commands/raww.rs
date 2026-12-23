use serde_json::{Map, Value, json};

use crate::{
    configuration::load_bundle_configuration,
    relay::{
        ListedSessionTransport, RelayRequest, RelayResponse, request_relay,
    },
    runtime::{
        error::RuntimeError, paths::RelayRuntimePaths,
        starter::ensure_starter_configuration_layout,
        tui_session::resolve_tui_session_identity,
    },
};

use super::{RawwArguments, RuntimeArguments, shared};

pub(super) fn run_agentmux_raww(
    arguments: &[String],
) -> Result<(), RuntimeError> {
    if arguments
        .iter()
        .any(|value| value == "--help" || value == "-h")
    {
        print_raww_help();
        return Ok(());
    }

    let parsed = parse_raww_arguments(arguments)?;
    let roots = shared::resolve_roots(&parsed.runtime)?;
    ensure_starter_configuration_layout(&roots)?;
    let resolved_session = resolve_tui_session_identity(
        &roots.configuration_roots,
        parsed.bundle_name.as_deref(),
        parsed.session_selector.as_deref(),
    )?;
    load_bundle_configuration(
        &roots.configuration_roots,
        &resolved_session.namespace,
    )
    .map_err(shared::map_bundle_load_error)?;
    let relay_paths = RelayRuntimePaths::resolve(&roots.state_root);
    let response = request_relay(
        &relay_paths.relay_socket,
        &resolved_session.namespace,
        &resolved_session.session_id,
        &RelayRequest::Raww {
            request_id: None,
            requester_session: resolved_session.session_id.clone(),
            target_session: parsed.target_session,
            text: parsed.text,
            no_enter: parsed.no_enter,
            on_behalf_of: None,
        },
    )
    .map_err(|source| {
        shared::map_relay_request_failure(&relay_paths.relay_socket, source)
    })?;
    let payload = match response {
        RelayResponse::Raww {
            schema_version,
            status,
            target_session,
            transport,
            request_id,
            message_id,
        } => {
            let mut payload = Map::new();
            payload.insert(
                "schema_version".to_string(),
                Value::String(schema_version),
            );
            payload.insert("status".to_string(), Value::String(status));
            payload.insert(
                "target_session".to_string(),
                Value::String(target_session),
            );
            payload.insert(
                "transport".to_string(),
                json!(render_transport(&transport)),
            );
            if let Some(value) = request_id {
                payload.insert("request_id".to_string(), Value::String(value));
            }
            if let Some(value) = message_id {
                payload.insert("message_id".to_string(), Value::String(value));
            }
            Value::Object(payload)
        },
        RelayResponse::Error { error } => {
            return Err(shared::map_relay_error(error));
        },
        other => {
            return Err(RuntimeError::validation(
                "internal_unexpected_failure",
                format!(
                    "relay returned unexpected response variant: {other:?}"
                ),
            ));
        },
    };

    if parsed.output_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|source| {
                RuntimeError::io(
                    "encode raww response json",
                    std::io::Error::other(source),
                )
            })?
        );
    } else {
        let status = payload
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let target_session = payload
            .get("target_session")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let transport = payload
            .get("transport")
            .and_then(Value::as_str)
            .unwrap_or_default();
        println!(
            "status={status} target={target_session} transport={transport}"
        );
    }
    Ok(())
}

fn parse_raww_arguments(
    arguments: &[String],
) -> Result<RawwArguments, RuntimeError> {
    let mut parsed = RawwArguments {
        bundle_name: None,
        session_selector: None,
        target_session: String::new(),
        text: String::new(),
        no_enter: false,
        output_json: false,
        runtime: RuntimeArguments::default(),
    };
    let mut target_session = None::<String>;
    let mut text = None::<String>;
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
            "--text" => {
                text =
                    Some(shared::take_value(arguments, &mut index, "--text")?);
            },
            "--no-enter" => parsed.no_enter = true,
            "--json" => parsed.output_json = true,
            value if !value.starts_with('-') => {
                if target_session.is_some() {
                    return Err(RuntimeError::InvalidArgument {
                        argument: value.to_string(),
                        message: "unknown argument".to_string(),
                    });
                }
                target_session = Some(value.to_string());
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
    parsed.target_session =
        target_session.ok_or_else(|| RuntimeError::InvalidArgument {
            argument: "<target-session>".to_string(),
            message: "missing value".to_string(),
        })?;
    parsed.text = text.ok_or_else(|| {
        RuntimeError::validation(
            "validation_invalid_params",
            "text is required via --text".to_string(),
        )
    })?;
    Ok(parsed)
}

fn render_transport(transport: &ListedSessionTransport) -> &'static str {
    match transport {
        ListedSessionTransport::Tmux => "tmux",
        ListedSessionTransport::Acp => "acp",
        ListedSessionTransport::Pty => "pty",
        ListedSessionTransport::Adapter => "adapter",
        ListedSessionTransport::Ui => "ui",
        ListedSessionTransport::Pubsub => "pubsub",
    }
}

pub(super) fn print_raww_help() {
    println!(
        "Usage: agentmux raww <target-session> --text TEXT [--no-enter] [--bundle NAME] [--as-session NAME] [--json] [--configuration-directory PATH] [--state-directory PATH] [--inscriptions-directory PATH|--logs-directory PATH]\n\
         \n\
         The target accepts the relay-qualified form <principal>!<relay_id>\n\
         (for example session@bundle!peer) for bundle sessions and @GLOBAL\n\
         users; the relay forwards the write cross-relay."
    );
}
