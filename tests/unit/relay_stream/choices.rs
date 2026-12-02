use super::*;

#[test]
fn choice_decision_rejects_submitter_without_choose_capability() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    // Permission decisioning is now gated on the `choose` policy capability
    // rather than a hello-asserted client class. The `alpha` bundle member
    // resolves to the default policy, which omits `choose`.
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_non_choose";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    let (mut client_stream, join_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let read_stream = client_stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(read_stream);

    send_json(
        &mut client_stream,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": format!("alpha@{bundle_name}"),
            "identity_token": "socket-trust",
        }),
    );
    let hello_ack = read_json(&mut reader);
    assert_eq!(hello_ack["frame"], "hello_ack");

    send_json(
        &mut client_stream,
        json!({
            "frame": "request",
            "namespace": bundle_name,
            "request_id": "req-1",
            "request": {
                "operation": "choices_pick",
                "choice_request_id": "perm-1",
                "outcome": "cancelled"
            }
        }),
    );
    let mut response = read_json(&mut reader);
    while response["frame"] != "response" {
        response = read_json(&mut reader);
    }
    assert_eq!(response["frame"], "response");
    assert_eq!(response["request_id"], "req-1");
    assert_eq!(response["response"]["kind"], "error");
    assert_eq!(
        response["response"]["error"]["code"],
        "authorization_forbidden"
    );
    assert_eq!(
        response["response"]["error"]["details"]["capability"],
        "choose"
    );

    shutdown_stream(&client_stream, "shutdown client stream");
    join_handle.join().expect("join relay thread");
}

#[test]
fn choice_decision_denial_uses_choose_capability() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_choose_capability";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    let (mut client_stream, join_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let read_stream = client_stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(read_stream);

    send_json(
        &mut client_stream,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": global_user_id(bundle_name),
            "identity_token": "socket-trust",
        }),
    );
    let hello_ack = read_json(&mut reader);
    assert_eq!(hello_ack["frame"], "hello_ack");

    send_json(
        &mut client_stream,
        json!({
            "frame": "request",
            "namespace": bundle_name,
            "request_id": "req-1",
            "request": {
                "operation": "choices_pick",
                "choice_request_id": "perm-1",
                "outcome": "cancelled"
            }
        }),
    );
    let response = read_json(&mut reader);
    assert_eq!(response["frame"], "response");
    assert_eq!(response["request_id"], "req-1");
    assert_eq!(response["response"]["kind"], "error");
    assert_eq!(
        response["response"]["error"]["code"],
        "authorization_forbidden"
    );
    assert_eq!(
        response["response"]["error"]["details"]["capability"],
        "choose"
    );

    shutdown_stream(&client_stream, "shutdown client stream");
    join_handle.join().expect("join relay thread");
}

#[test]
fn choice_decision_rejects_empty_option_id() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_empty_option";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    let (mut client_stream, join_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let read_stream = client_stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(read_stream);

    send_json(
        &mut client_stream,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": global_user_id(bundle_name),
            "identity_token": "socket-trust",
        }),
    );
    let hello_ack = read_json(&mut reader);
    assert_eq!(hello_ack["frame"], "hello_ack");

    send_json(
        &mut client_stream,
        json!({
            "frame": "request",
            "namespace": bundle_name,
            "request_id": "req-1",
            "request": {
                "operation": "choices_pick",
                "choice_request_id": "perm-1",
                "outcome": "selected",
                "option_id": "   "
            }
        }),
    );
    let response = read_json(&mut reader);
    assert_eq!(response["frame"], "response");
    assert_eq!(response["request_id"], "req-1");
    assert_eq!(response["response"]["kind"], "error");
    assert_eq!(
        response["response"]["error"]["code"],
        "validation_invalid_params"
    );
    assert_eq!(
        response["response"]["error"]["details"]["field"],
        "option_id"
    );

    shutdown_stream(&client_stream, "shutdown client stream");
    join_handle.join().expect("join relay thread");
}

#[test]
fn choice_decision_rejects_selected_without_option_id() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_selected_missing_option";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    let (mut client_stream, join_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let read_stream = client_stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(read_stream);

    send_json(
        &mut client_stream,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": global_user_id(bundle_name),
            "identity_token": "socket-trust",
        }),
    );
    let hello_ack = read_json(&mut reader);
    assert_eq!(hello_ack["frame"], "hello_ack");

    send_json(
        &mut client_stream,
        json!({
            "frame": "request",
            "namespace": bundle_name,
            "request_id": "req-1",
            "request": {
                "operation": "choices_pick",
                "choice_request_id": "perm-1",
                "outcome": "selected"
            }
        }),
    );
    let response = read_json(&mut reader);
    assert_eq!(response["frame"], "response");
    assert_eq!(response["request_id"], "req-1");
    assert_eq!(response["response"]["kind"], "error");
    assert_eq!(
        response["response"]["error"]["code"],
        "validation_invalid_params"
    );
    assert_eq!(
        response["response"]["error"]["details"]["field"],
        "option_id"
    );

    shutdown_stream(&client_stream, "shutdown client stream");
    join_handle.join().expect("join relay thread");
}

#[test]
fn choice_decision_rejects_cancelled_with_option_id() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_cancelled_with_option";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    let (mut client_stream, join_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let read_stream = client_stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(read_stream);

    send_json(
        &mut client_stream,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": global_user_id(bundle_name),
            "identity_token": "socket-trust",
        }),
    );
    let hello_ack = read_json(&mut reader);
    assert_eq!(hello_ack["frame"], "hello_ack");

    send_json(
        &mut client_stream,
        json!({
            "frame": "request",
            "namespace": bundle_name,
            "request_id": "req-1",
            "request": {
                "operation": "choices_pick",
                "choice_request_id": "perm-1",
                "outcome": "cancelled",
                "option_id": "allow-once"
            }
        }),
    );
    let response = read_json(&mut reader);
    assert_eq!(response["frame"], "response");
    assert_eq!(response["request_id"], "req-1");
    assert_eq!(response["response"]["kind"], "error");
    assert_eq!(
        response["response"]["error"]["code"],
        "validation_invalid_params"
    );
    assert_eq!(
        response["response"]["error"]["details"]["field"],
        "option_id"
    );

    shutdown_stream(&client_stream, "shutdown client stream");
    join_handle.join().expect("join relay thread");
}

#[test]
fn choices_snapshot_then_replay_carries_option_metadata() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_snapshot_options";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    write_policies_with_choose(&configuration_roots, "home");
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    seed_choices_queue_with_options(
        &bundle_paths.runtime_directory,
        &[("perm-aaa", "allow-once"), ("perm-bbb", "allow-once")],
    );

    let (mut client_stream, join_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let read_stream = client_stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(read_stream);

    send_json(
        &mut client_stream,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": global_user_id(bundle_name),
            "identity_token": "socket-trust",
        }),
    );
    let hello_ack = read_json(&mut reader);
    assert_eq!(hello_ack["frame"], "hello_ack");

    let snapshot = read_until_event_type(&mut reader, "choices.snapshot");
    let snapshot_payload = &snapshot["event"]["payload"];
    assert_eq!(snapshot_payload["pending_count"], 2);
    assert_eq!(
        snapshot_payload["choice_request_ids"],
        json!(["perm-aaa", "perm-bbb"])
    );

    let first = read_until_event_type(&mut reader, "choices.requested");
    let first_payload = &first["event"]["payload"];
    assert_eq!(first_payload["choice_request_id"], "perm-aaa");
    assert_eq!(
        first_payload["target_session"],
        format!("alpha@{bundle_name}")
    );
    let options = first_payload["requested_details"]["options"]
        .as_array()
        .expect("options array on choices.requested payload");
    assert_eq!(options.len(), 2);
    assert_eq!(options[0]["option_id"], "allow-once");
    assert_eq!(options[0]["name"], "Allow once");
    assert_eq!(options[0]["kind"], "allow_once");
    assert_eq!(options[1]["option_id"], "allow-once-reject");
    assert_eq!(options[1]["kind"], "reject_once");

    let second = read_until_event_type(&mut reader, "choices.requested");
    assert_eq!(second["event"]["payload"]["choice_request_id"], "perm-bbb");

    shutdown_stream(&client_stream, "shutdown client stream");
    join_handle.join().expect("join relay thread");
}

#[test]
fn choice_request_persists_across_authorized_ui_reconnect() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_persists";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    write_policies_with_choose(&configuration_roots, "home");
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    seed_choices_queue(
        &bundle_paths.runtime_directory,
        "perm-persistent",
        "allow-once",
    );

    let hello_frame = json!({
        "frame": "hello",
        "schema_version": "1",
        "principal_id": global_user_id(bundle_name),
        "identity_token": "socket-trust",
    });

    let (mut first_client, first_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let first_read = first_client.try_clone().expect("clone first stream");
    let mut first_reader = BufReader::new(first_read);
    send_json(&mut first_client, hello_frame.clone());
    let ack = read_json(&mut first_reader);
    assert_eq!(ack["frame"], "hello_ack");
    let snapshot =
        read_until_event_type(&mut first_reader, "choices.snapshot");
    assert_eq!(snapshot["event"]["payload"]["pending_count"], 1);
    let requested =
        read_until_event_type(&mut first_reader, "choices.requested");
    assert_eq!(
        requested["event"]["payload"]["choice_request_id"],
        "perm-persistent"
    );
    shutdown_stream(&first_client, "shutdown first client");
    first_handle.join().expect("join first relay thread");

    thread::sleep(RELAY_CONNECTION_CLEANUP_BUDGET);

    let (mut second_client, second_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let second_read = second_client.try_clone().expect("clone second stream");
    let mut second_reader = BufReader::new(second_read);
    send_json(&mut second_client, hello_frame);
    let ack = read_json(&mut second_reader);
    assert_eq!(ack["frame"], "hello_ack");
    let snapshot =
        read_until_event_type(&mut second_reader, "choices.snapshot");
    assert_eq!(snapshot["event"]["payload"]["pending_count"], 1);
    let requested =
        read_until_event_type(&mut second_reader, "choices.requested");
    assert_eq!(
        requested["event"]["payload"]["choice_request_id"],
        "perm-persistent"
    );

    shutdown_stream(&second_client, "shutdown second client");
    second_handle.join().expect("join second relay thread");
}

#[test]
fn choices_pick_selected_emits_resolved_event_with_option_id() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_selected_emit";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    write_policies_with_choose(&configuration_roots, "home");
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    seed_choices_queue(
        &bundle_paths.runtime_directory,
        "perm-selected",
        "allow-once",
    );

    let (mut client_stream, join_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let read_stream = client_stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(read_stream);
    send_json(
        &mut client_stream,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": global_user_id(bundle_name),
            "identity_token": "socket-trust",
        }),
    );
    let ack = read_json(&mut reader);
    assert_eq!(ack["frame"], "hello_ack");
    let _snapshot = read_until_event_type(&mut reader, "choices.snapshot");
    let _requested = read_until_event_type(&mut reader, "choices.requested");

    send_json(
        &mut client_stream,
        json!({
            "frame": "request",
            "namespace": bundle_name,
            "request_id": "req-resolve-selected",
            "request": {
                "operation": "choices_pick",
                "choice_request_id": "perm-selected",
                "outcome": "selected",
                "option_id": "allow-once"
            }
        }),
    );

    let resolved = read_until_event_type(&mut reader, "choices.resolved");
    let payload = &resolved["event"]["payload"];
    assert_eq!(payload["choice_request_id"], "perm-selected");
    assert_eq!(payload["outcome"], "selected");
    assert_eq!(payload["reason_code"], Value::Null);
    assert_eq!(payload["decided_by"], global_user_id(bundle_name));

    let response = read_json(&mut reader);
    assert_eq!(response["frame"], "response");
    assert_eq!(response["request_id"], "req-resolve-selected");
    assert_eq!(response["response"]["kind"], "choices_pick");
    assert_eq!(response["response"]["outcome"], "selected");
    assert_eq!(response["response"]["status"], "resolved");
    assert_eq!(response["response"]["choice_request_id"], "perm-selected");
    assert_eq!(
        response["response"]["decided_by"],
        global_user_id(bundle_name)
    );

    shutdown_stream(&client_stream, "shutdown client stream");
    join_handle.join().expect("join relay thread");
}

#[test]
fn choices_pick_cancelled_emits_resolved_event_with_reason_code() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_cancelled_emit";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    write_policies_with_choose(&configuration_roots, "home");
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    seed_choices_queue(
        &bundle_paths.runtime_directory,
        "perm-cancelled",
        "allow-once",
    );

    let (mut client_stream, join_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let read_stream = client_stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(read_stream);
    send_json(
        &mut client_stream,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": global_user_id(bundle_name),
            "identity_token": "socket-trust",
        }),
    );
    let ack = read_json(&mut reader);
    assert_eq!(ack["frame"], "hello_ack");
    let _snapshot = read_until_event_type(&mut reader, "choices.snapshot");
    let _requested = read_until_event_type(&mut reader, "choices.requested");

    send_json(
        &mut client_stream,
        json!({
            "frame": "request",
            "namespace": bundle_name,
            "request_id": "req-resolve-cancelled",
            "request": {
                "operation": "choices_pick",
                "choice_request_id": "perm-cancelled",
                "outcome": "cancelled"
            }
        }),
    );

    let resolved = read_until_event_type(&mut reader, "choices.resolved");
    let payload = &resolved["event"]["payload"];
    assert_eq!(payload["choice_request_id"], "perm-cancelled");
    assert_eq!(payload["outcome"], "cancelled");
    assert_eq!(payload["reason_code"], "runtime_choices_request_cancelled");
    assert_eq!(payload["decided_by"], global_user_id(bundle_name));

    let response = read_json(&mut reader);
    assert_eq!(response["frame"], "response");
    assert_eq!(response["request_id"], "req-resolve-cancelled");
    assert_eq!(response["response"]["kind"], "choices_pick");
    assert_eq!(response["response"]["outcome"], "cancelled");
    assert_eq!(
        response["response"]["reason_code"],
        "runtime_choices_request_cancelled"
    );

    shutdown_stream(&client_stream, "shutdown client stream");
    join_handle.join().expect("join relay thread");
}

#[test]
fn choices_pending_max_out_of_range_is_rejected() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choices_pending_max_invalid";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    write_policies_with_choose(&configuration_roots, "home");
    std::fs::write(
        configuration_roots.base_layer().join("relay.toml"),
        r#"
[choices]
pending-max = 10000
"#,
    )
    .expect("write relay configuration");
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");

    let (mut client_stream, join_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let read_stream = client_stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(read_stream);

    send_json(
        &mut client_stream,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": global_user_id(bundle_name),
            "identity_token": "socket-trust",
        }),
    );
    let ack = read_json(&mut reader);
    assert_eq!(ack["frame"], "hello_ack");
    let response = read_json(&mut reader);
    assert_eq!(response["frame"], "response");
    assert_eq!(response["response"]["kind"], "error");
    assert_eq!(
        response["response"]["error"]["code"],
        "validation_invalid_arguments"
    );
    assert_eq!(
        response["response"]["error"]["details"]["field"],
        "choices.pending-max"
    );
    assert_eq!(response["response"]["error"]["details"]["value"], 10000);
    assert_eq!(response["response"]["error"]["details"]["maximum"], 4096);

    shutdown_stream(&client_stream, "shutdown client stream");
    join_handle.join().expect("join relay thread");
}

#[test]
fn choices_pick_selected_rejects_unknown_option_id() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_unknown_option";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    write_policies_with_choose(&configuration_roots, "home");
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    seed_choices_queue(
        &bundle_paths.runtime_directory,
        "perm-unknown-option",
        "allow-once",
    );
    let (mut client_stream, join_handle) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let read_stream = client_stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(read_stream);

    send_json(
        &mut client_stream,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": global_user_id(bundle_name),
            "identity_token": "socket-trust",
        }),
    );
    let hello_ack = read_json(&mut reader);
    assert_eq!(hello_ack["frame"], "hello_ack");

    send_json(
        &mut client_stream,
        json!({
            "frame": "request",
            "namespace": bundle_name,
            "request_id": "req-1",
            "request": {
                "operation": "choices_pick",
                "choice_request_id": "perm-unknown-option",
                "outcome": "selected",
                "option_id": "not-present"
            }
        }),
    );
    let mut response = read_json(&mut reader);
    while response["frame"] != "response" {
        response = read_json(&mut reader);
    }
    assert_eq!(response["frame"], "response");
    assert_eq!(response["request_id"], "req-1");
    assert_eq!(response["response"]["kind"], "error");
    assert_eq!(
        response["response"]["error"]["code"],
        "validation_invalid_params"
    );
    assert_eq!(
        response["response"]["error"]["details"]["field"],
        "option_id"
    );
    assert_eq!(
        response["response"]["error"]["details"]["value"],
        "not-present"
    );

    shutdown_stream(&client_stream, "shutdown client stream");
    join_handle.join().expect("join relay thread");
}

/// Asserts no frame arrives within a short budget: the connection stays open
/// (EOF would mean it was torn down) but nothing is delivered to it.
fn expect_no_frame(reader: &mut BufReader<UnixStream>, context: &str) {
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(500)))
        .expect("set negative-assertion read timeout");
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => panic!("{context}: connection closed unexpectedly"),
        Ok(_) => panic!("{context}: unexpected frame: {line}"),
        Err(source)
            if source.kind() == ErrorKind::TimedOut
                || source.kind() == ErrorKind::WouldBlock => {},
        Err(source) => panic!("{context}: unexpected read error: {source:?}"),
    }
}

// A transient UI Hello for an already-held identity must not replay to the
// coexisting holder. Registration replay is routed by principal through the
// registry to the *registered* connection, not the new one, so an ungated
// transient Hello would send an unsolicited reconnect snapshot plus pending
// replay to the existing holder even if the transient never submits a
// request. Claiming reconnects still replay (see
// choice_request_persists_across_authorized_ui_reconnect): the holder's
// initial snapshot below pins the intact path.
#[test]
fn transient_ui_hello_sends_no_replay_to_coexisting_holder() {
    let delivery = std::sync::Arc::new(agentmux::relay::DeliveryContext::new(
        agentmux::relay::DeliveryConfiguration::default(),
    ));
    let temporary = TempDir::new().expect("temporary directory");
    let bundle_name = "party_choice_transient_no_replay";
    let configuration_roots =
        write_bundle_configuration(&temporary, bundle_name);
    write_tui_configuration(&configuration_roots, "default", bundle_name);
    write_policies_with_choose(&configuration_roots, "home");
    let state_root = temporary.path().join("state");
    let bundle_paths = BundleRuntimePaths::resolve(&state_root, bundle_name)
        .expect("bundle paths");
    seed_choices_queue(
        &bundle_paths.runtime_directory,
        "perm-held",
        "allow-once",
    );
    let holder_id = global_user_id(bundle_name);

    // Claiming holder connects first: its snapshot plus replay pin the
    // intact claiming path.
    let (mut holder, holder_join) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let mut holder_reader =
        BufReader::new(holder.try_clone().expect("clone holder stream"));
    send_json(
        &mut holder,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": holder_id,
            "identity_token": "socket-trust",
        }),
    );
    assert_eq!(
        read_json(&mut holder_reader)["frame"],
        "hello_ack",
        "holder hello not acked"
    );
    let snapshot =
        read_until_event_type(&mut holder_reader, "choices.snapshot");
    assert_eq!(snapshot["event"]["payload"]["pending_count"], 1);
    let requested =
        read_until_event_type(&mut holder_reader, "choices.requested");
    assert_eq!(
        requested["event"]["payload"]["choice_request_id"],
        "perm-held"
    );

    // Transient Hello for the same identity: acked without claiming.
    let (mut transient, transient_join) =
        spawn_relay_connection(&delivery, &configuration_roots, &bundle_paths);
    let mut transient_reader =
        BufReader::new(transient.try_clone().expect("clone stream"));
    send_json(
        &mut transient,
        json!({
            "frame": "hello",
            "schema_version": "1",
            "principal_id": holder_id,
            "identity_token": "socket-trust",
            "transient": true,
        }),
    );
    assert_eq!(
        read_json(&mut transient_reader)["frame"],
        "hello_ack",
        "transient hello not acked"
    );

    // Neither the holder nor the transient itself receives any replay.
    expect_no_frame(
        &mut holder_reader,
        "holder must receive no replay for a transient hello",
    );
    expect_no_frame(
        &mut transient_reader,
        "transient hello yields its ack only",
    );

    shutdown_stream(&transient, "shutdown transient stream");
    transient_join.join().expect("join transient relay thread");
    shutdown_stream(&holder, "shutdown holder stream");
    holder_join.join().expect("join holder relay thread");
}
