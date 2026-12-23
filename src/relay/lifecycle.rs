use std::sync::Arc;
use std::{collections::HashSet, path::Path, thread, time::Duration};

use serde_json::json;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::configuration::{
    BundleConfiguration, BundleMember, ConfigurationRoots,
    TargetConfiguration, inject_spawn_state_directory,
    load_bundle_configuration, load_tui_configuration,
};
use crate::runtime::inscriptions::emit_inscription;
use crate::runtime::paths::BundleRuntimePaths;

use super::identity::canonical_session_id;
use super::startup_state::{
    note_session_served_successfully, prune_startup_failures_for_non_members,
};
use super::stream::register_configured_session;
use super::{
    BundleStartupReport, ReconciliationReport, RelayError, ShutdownReport,
    StartupFailureRecord, map_config, map_tui_config, relay_error,
};
use crate::relay::authorization::{
    choices_pending_max, load_authorization_context,
};
use crate::relay::delivery::DeliveryContext;
use crate::relay::delivery::context::OwnershipClaim;
#[cfg(feature = "pty")]
use crate::relay::delivery::initialize_pty_target_for_startup;
use crate::relay::delivery::{
    initialize_acp_target_for_startup,
    initialize_supervised_target_for_startup, stop_workers_for_bundle,
    wait_for_bundle_workers_stopped,
};
use crate::tmux::lifecycle::{
    CreationStage, TmuxLifecycleError, cleanup_tmux_server_when_unowned,
    create_member_with_retry, list_owned_sessions, prune_owned_session,
    session_exists, startup_tmux_member,
};

/// Room beyond the generation fence's own budget for a stopping worker to finish
/// its bookkeeping and leave the registry.
const BUNDLE_WORKER_STOP_MARGIN_MS: u64 = 1_000;

impl From<TmuxLifecycleError> for RelayError {
    fn from(error: TmuxLifecycleError) -> Self {
        relay_error(error.code.as_str(), error.message.as_str(), error.details)
    }
}

/// Reconciles configured bundle sessions against tmux state.
///
/// # Errors
///
/// Returns structured validation/configuration errors when bundle loading
/// fails, and internal failures when tmux session operations fail.
pub(super) fn reconcile_bundle(
    delivery: &Arc<DeliveryContext>,
    configuration_roots: &ConfigurationRoots,
    paths: &BundleRuntimePaths,
) -> Result<ReconciliationReport, RelayError> {
    let bundle = load_hosted_bundle(configuration_roots, paths)?;
    let authorization =
        load_authorization_context(configuration_roots, Some(&bundle))?;
    reconcile_loaded_bundle(
        delivery,
        &bundle,
        paths,
        choices_pending_max(&authorization),
    )
}

/// Validates a bundle's configuration exactly as startup does — bundle and
/// coders schema plus authorization-policy resolution (`policies.toml`,
/// `relay.toml`, and `users.toml` policy mappings) — without touching tmux or
/// relay runtime state. Backs the `agentmux check configuration` pre-flight
/// command: it shares the `load_bundle_configuration` + `load_authorization_context`
/// path so a pre-flight catches exactly what a live startup would reject.
///
/// # Errors
///
/// Returns the same structured validation/configuration errors as startup when
/// any artifact fails to parse or resolve.
pub(super) fn preflight_bundle_configuration(
    configuration_roots: &ConfigurationRoots,
    bundle_name: &str,
) -> Result<(), RelayError> {
    let bundle = load_bundle_configuration(configuration_roots, bundle_name)
        .map_err(map_config)?;
    let _authorization =
        load_authorization_context(configuration_roots, Some(&bundle))?;
    Ok(())
}

/// Tears one bundle's runtime down: stops its delivery workers, prunes its
/// managed tmux sessions, and reaps the tmux server when safe.
///
/// Every teardown path reaches a bundle's runtime through here — `down`, a
/// watcher reload, and a watcher unload — so the transports it owns end wherever
/// it is stopped rather than only when the process exits. A tmux-only teardown
/// left an ACP member's worker running with its child process, and on a reload
/// that surviving worker was handed straight back to the restarted bundle,
/// which is how an edited configuration could report success while the old agent
/// kept serving.
///
/// Workers are asked to stop and then waited for, because the drain runs on the
/// worker's own runtime: it closes itself to new sends, resolves what it holds,
/// and ends its generation through the same bounded fence a relay shutdown uses.
/// The wait is bounded and a worker still present when it elapses is reported
/// rather than waited on further — teardown that cannot say it finished is worth
/// more than a teardown that blocks the operator's request indefinitely.
///
/// # Errors
///
/// Returns internal failures when tmux session operations fail.
pub(super) fn shutdown_bundle_runtime(
    delivery: &Arc<DeliveryContext>,
    bundle_name: &str,
    runtime_directory: &Path,
    tmux_socket: &Path,
) -> Result<ShutdownReport, RelayError> {
    let mut report = ShutdownReport::default();
    let signalled = stop_workers_for_bundle(
        delivery.async_registry(),
        bundle_name,
        runtime_directory,
    );
    // Bounded by what the operator configured the fence to spend, plus room for
    // the worker's own bookkeeping afterwards. Deriving it rather than fixing a
    // constant keeps a relay configured for slow targets from reporting a
    // teardown incomplete that its own settings said to wait for.
    let stop_timeout = Duration::from_millis(
        delivery
            .delivery_configuration()
            .fence_observation_timeout_ms
            + BUNDLE_WORKER_STOP_MARGIN_MS,
    );
    report.signalled_worker_count = signalled;
    report.unstopped_worker_count = wait_for_bundle_workers_stopped(
        delivery.async_registry(),
        bundle_name,
        runtime_directory,
        stop_timeout,
    );
    let mut owned_sessions = list_owned_sessions(tmux_socket)?;
    owned_sessions.sort();
    for session_name in owned_sessions {
        prune_owned_session(tmux_socket, &session_name)?;
        report.pruned_sessions.push(session_name);
    }
    report.killed_tmux_server = cleanup_tmux_server_when_unowned(tmux_socket)?;
    Ok(report)
}

/// Stamps `bundle` for the relay hosting `paths`, overwriting
/// `AGENTMUX_STATE_DIRECTORY` in every member with that relay's state root.
///
/// The single definition of that overwrite, applied wherever a bundle is
/// prepared on a path that can end in a spawn. There are three such paths and
/// they must agree: first startup, `up`/reconcile, and the lazy Pty spawn a
/// delivery triggers, which loads its own copy of the bundle at delivery time. A
/// member spawned by one and a member spawned by another must be pointed at the
/// same relay, or which path an operator happened to take decides whether the
/// child can find it.
///
/// Takes the bundle by value and requires the hosting relay's
/// [`BundleRuntimePaths`] rather than a bare state root: a caller holding an
/// unstamped configuration cannot reach a spawn without moving it through here,
/// and cannot call this without having established which relay is hosting.
/// Idempotent, so a bundle that arrives already stamped is unharmed.
pub(super) fn stamp_hosted_bundle(
    mut bundle: BundleConfiguration,
    paths: &BundleRuntimePaths,
) -> BundleConfiguration {
    for member in &mut bundle.members {
        inject_spawn_state_directory(
            &mut member.environment,
            paths.state_root.as_path(),
        );
    }
    bundle
}

/// Loads the bundle named by `paths`, stamped for the relay hosting it.
///
/// Every relay path that loads a bundle it may spawn from loads through here.
/// The signature is what carries the requirement: the authoritative paths are
/// not optional and there is no name-only form, so a new spawn path cannot be
/// written that silently keeps a member's own state-root declaration.
///
/// # Errors
///
/// Returns the structured configuration errors bundle loading raises.
pub(super) fn load_hosted_bundle(
    configuration_roots: &ConfigurationRoots,
    paths: &BundleRuntimePaths,
) -> Result<BundleConfiguration, RelayError> {
    let bundle = load_bundle_configuration(
        configuration_roots,
        paths.bundle_name.as_str(),
    )
    .map_err(map_config)?;
    Ok(stamp_hosted_bundle(bundle, paths))
}

/// Returns `bundle`'s members prepared for spawning by the relay owning
/// `paths`.
fn members_for_spawn(
    bundle: &BundleConfiguration,
    paths: &BundleRuntimePaths,
) -> Vec<BundleMember> {
    stamp_hosted_bundle(bundle.clone(), paths).members
}

pub(super) fn startup_bundle(
    delivery: &Arc<DeliveryContext>,
    configuration_roots: &ConfigurationRoots,
    paths: &BundleRuntimePaths,
) -> Result<BundleStartupReport, RelayError> {
    let bundle = load_hosted_bundle(configuration_roots, paths)?;
    let authorization =
        load_authorization_context(configuration_roots, Some(&bundle))?;
    startup_loaded_bundle(
        delivery,
        &bundle,
        paths,
        choices_pending_max(&authorization),
    )
}

/// Registers the relay-wide principals declared in `users.toml` as static
/// (offline) unified-registry entries at relay startup.
///
/// A declared relay-wide principal (e.g. an operator `@GLOBAL` UI session) is a
/// known target whether or not it is connected: offline is a state, not absence.
/// Registering it here lets look/raww resolve its capability from the registry —
/// a declared-but-disconnected principal sorts as `validation_unsupported_operation`
/// (capability gate) rather than `validation_unknown_target` — and a Hello later
/// flips the same entry online. Absent `users.toml` is not an error.
pub(super) fn register_configured_relay_wide_principals(
    delivery: &Arc<DeliveryContext>,
    configuration_roots: &ConfigurationRoots,
) -> Result<(), RelayError> {
    let Some(users) =
        load_tui_configuration(configuration_roots).map_err(map_tui_config)?
    else {
        return Ok(());
    };
    for session in &users.sessions {
        register_configured_session(
            delivery,
            session.id.as_str(),
            session.session_type,
        )
        .map_err(
            |error| {
                relay_error(
                    "internal_unexpected_failure",
                    "failed to register configured relay-wide principal in the unified registry",
                    Some(json!({ "session_id": session.id, "cause": error.to_string() })),
                )
            },
        )?;
    }
    Ok(())
}

/// Registers every configured member of `bundle` as a static (routing/capability)
/// unified-registry entry, without starting any transport.
///
/// The registry must hold every known principal — offline is a state, not absence
/// — so look/raww/list resolve a declared-but-not-yet-ready member from its entry
/// rather than treating it as an unknown target. Re-registration is idempotent: it
/// refreshes the static shell and preserves any stream state already attached by a
/// live connection.
pub(super) fn register_configured_bundle_principals(
    delivery: &Arc<DeliveryContext>,
    bundle: &BundleConfiguration,
) -> Result<(), RelayError> {
    for member in &bundle.members {
        register_configured_session(
            delivery,
            canonical_session_id(member.id.as_str(), bundle.bundle_name.as_str()).as_str(),
            member.target.session_type(),
        )
        .map_err(|error| {
            relay_error(
                "internal_unexpected_failure",
                "failed to register configured session in the unified registry",
                Some(json!({ "session_id": member.id, "cause": error.to_string() })),
            )
        })?;
    }
    Ok(())
}

/// Loads `bundle_name` and registers its configured members as static registry
/// shells without starting transports.
///
/// Used by the process-only / `--no-autostart` host path, where no `startup` or
/// `reconcile` runs: the registry still holds every configured principal before
/// the relay begins serving, so a declared-but-offline member is a known target
/// rather than an unknown one.
pub(super) fn register_configured_bundle(
    delivery: &Arc<DeliveryContext>,
    configuration_roots: &ConfigurationRoots,
    bundle_name: &str,
    runtime_directory: &Path,
) -> Result<(), RelayError> {
    let bundle = load_bundle_configuration(configuration_roots, bundle_name)
        .map_err(map_config)?;
    register_configured_bundle_principals(delivery, &bundle)?;
    // Process-only hosting starts no transports AND admits no
    // sends (the bundle is held until `up`): a supervised member
    // here is HELD, not deferred — no first-send election is
    // scheduled on this path, so the deferred spelling stays
    // reserved for genuine deferrals. The held inscription keeps
    // the member visible in `list` with `ready = false`; a later
    // `up`/startup attempt discharges it (success or failure).
    for member in &bundle.members {
        if member.adapter.is_some() {
            delivery.mark_member_held_for(
                bundle_name,
                runtime_directory,
                member.id.as_str(),
                "process-only host registers shells without starting \
                 transports; bundle held until up",
            );
        }
    }
    Ok(())
}

/// Reconciles `bundle`'s configured sessions against tmux state and reports what
/// changed alongside what is ready afterward.
///
/// A configured session that fails to be created does not abort the pass: a
/// bundle is a set of sessions, and one failing is not a reason to withhold the
/// rest — the same tolerance [`startup_loaded_bundle`] already applies. Failures
/// that are not attributable to one session (a tmux state query, a prune, the
/// principal registration) still fail the whole operation, because a pass that
/// cannot say what it did or did not do has nothing to report.
pub(super) fn reconcile_loaded_bundle(
    delivery: &Arc<DeliveryContext>,
    bundle: &BundleConfiguration,
    paths: &BundleRuntimePaths,
    choices_pending_max: usize,
) -> Result<ReconciliationReport, RelayError> {
    let tmux_socket = paths.tmux_socket.as_path();
    let runtime_directory = paths.runtime_directory.as_path();
    // Refresh the static registry shells for every configured member so the
    // reconcile/`up` path keeps the unified registry complete (offline members
    // included), independent of transport readiness.
    register_configured_bundle_principals(delivery, bundle)?;
    let mut members = members_for_spawn(bundle, paths);
    members.sort_by(|left, right| left.id.cmp(&right.id));
    // Supervised (adapter-registered) tmux members are NOT
    // configured legacy sessions: their payloads live on the
    // adapter's private socket, so any pre-existing relay-socket
    // session for them is stale-owned custody and prunes below
    // before the eager election starts the replacement.
    // A custody-retained member (unproven supervised
    // cessation parked in recovery) is likewise excluded even
    // after a profile change removed its registration: its
    // legacy session, if one somehow exists, prunes as
    // stale-owned below, and none is recreated.
    let configured_sessions = members
        .iter()
        .filter(|member| matches!(member.target, TargetConfiguration::Tmux(_)))
        .filter(|member| member.adapter.is_none())
        .filter(|member| {
            !delivery.has_supervised_ownership_for(
                &bundle.bundle_name,
                runtime_directory,
                &member.id,
            )
        })
        .map(|member| member.id.clone())
        .collect::<HashSet<_>>();
    let missing = members
        .iter()
        .filter(|member| matches!(member.target, TargetConfiguration::Tmux(_)))
        .filter(|member| member.adapter.is_none())
        .filter(|member| {
            !delivery.has_supervised_ownership_for(
                &bundle.bundle_name,
                runtime_directory,
                &member.id,
            )
        })
        .filter_map(|member| match session_exists(tmux_socket, &member.id) {
            Ok(true) => None,
            Ok(false) => Some(Ok(member.clone())),
            Err(reason) => Some(Err(relay_error(
                "internal_unexpected_failure",
                "failed to query tmux session state during reconciliation",
                Some(json!({"session_name": member.id, "cause": reason})),
            ))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    // Legacy ownership is claimed per creation ATTEMPT below
    // (check-and-reserve against the same target authority
    // supervised launches reserve), never bulk-reserved here:
    // a reservation taken before later fallible operations
    // would strand unstarted claims. A proven-no-spawn
    // creation failure releases only that attempt's token; an
    // uncertain failure preserves the claim (custody may
    // exist); success commits it until prune.

    let mut report = ReconciliationReport::default();

    let mut stale_owned = list_owned_sessions(tmux_socket)?
        .into_iter()
        .filter(|session_name| !configured_sessions.contains(session_name))
        .collect::<Vec<_>>();
    stale_owned.sort();
    for session_name in stale_owned {
        prune_owned_session(tmux_socket, &session_name)?;
        delivery.clear_legacy_ownership_for(
            &bundle.bundle_name,
            runtime_directory,
            &session_name,
        );
        report.pruned_sessions.push(session_name);
    }

    // Failure history names sessions, not members: a renamed or removed
    // member's records would otherwise report stale failures forever, since
    // no future serve can clear them. Pruned here, beside the stale-owned
    // pruning above, so one reconcile pass retires both kinds of
    // member-shaped leftovers. A hygiene failure must not fail bring-up, so
    // it is recorded as an inscription rather than propagated.
    if let Err(cause) = prune_startup_failures_for_non_members(
        runtime_directory,
        &bundle
            .members
            .iter()
            .map(|member| member.id.clone())
            .collect::<HashSet<_>>(),
    ) {
        emit_inscription(
            "relay.reconcile.prune_failures_error",
            &json!({
                "namespace": bundle.bundle_name,
                "cause": cause,
            }),
        );
    }

    if let Some(bootstrap_member) = missing.first().cloned() {
        // Supervised ownership landed first (or was already
        // held): the adapter owns this payload; creating a
        // legacy session would dual-own it. Skip silently —
        // not a startup failure. A concurrent attempt in flight
        // likewise skips: this pass neither starts nor rolls
        // back the outstanding creation.
        if let OwnershipClaim::Attempt(token) = delivery
            .claim_legacy_ownership_for(
                &bundle.bundle_name,
                runtime_directory,
                &bootstrap_member.id,
            )
        {
            match create_member_with_retry(tmux_socket, &bootstrap_member) {
                Ok(()) => {
                    delivery.commit_legacy_ownership_for(
                        &bundle.bundle_name,
                        runtime_directory,
                        &bootstrap_member.id,
                        token,
                    );
                    report.bootstrap_session =
                        Some(bootstrap_member.id.clone());
                    report.created_sessions.push(bootstrap_member.id.clone());
                },
                Err(error) => {
                    settle_legacy_attempt(
                        delivery,
                        &bundle.bundle_name,
                        runtime_directory,
                        &bootstrap_member.id,
                        token,
                        error.creation_stage,
                        tmux_socket,
                    );
                    report.failed_startups.push(creation_failure_record(
                        &bootstrap_member,
                        &error,
                    ));
                },
            }
        }
    }

    let remaining = missing.into_iter().skip(1).collect::<Vec<_>>();
    if !remaining.is_empty() {
        let mut handles = Vec::with_capacity(remaining.len());
        for member in remaining {
            let OwnershipClaim::Attempt(token) = delivery
                .claim_legacy_ownership_for(
                    &bundle.bundle_name,
                    runtime_directory,
                    &member.id,
                )
            else {
                continue;
            };
            let tmux_socket = tmux_socket.to_path_buf();
            let delivery_thread = Arc::clone(delivery);
            let bundle_name_thread = bundle.bundle_name.clone();
            let runtime_thread = runtime_directory.to_path_buf();
            handles.push(thread::spawn(move || {
                match create_member_with_retry(&tmux_socket, &member) {
                    Ok(()) => {
                        delivery_thread.commit_legacy_ownership_for(
                            &bundle_name_thread,
                            &runtime_thread,
                            &member.id,
                            token,
                        );
                        Ok(member.id.clone())
                    },
                    // Boxed so the failure path does not widen every worker's
                    // result to the size of a whole failure record.
                    Err(error) => {
                        settle_legacy_attempt(
                            &delivery_thread,
                            &bundle_name_thread,
                            &runtime_thread,
                            &member.id,
                            token,
                            error.creation_stage,
                            &tmux_socket,
                        );
                        Err(Box::new(creation_failure_record(&member, &error)))
                    },
                }
            }));
        }
        for handle in handles {
            match handle.join() {
                Ok(Ok(created_session)) => {
                    report.created_sessions.push(created_session)
                },
                Ok(Err(failure)) => report.failed_startups.push(*failure),
                // A panicked worker leaves the pass unable to say whether that
                // member was created, so it stays a whole-operation failure
                // rather than being folded in as a per-session one.
                Err(_) => {
                    return Err(relay_error(
                        "internal_unexpected_failure",
                        "reconciliation worker thread panicked",
                        None,
                    ));
                },
            }
        }
    }

    // Every configured member is brought up here, not only the ones the tmux
    // phase above created: a member that was already running may not be ready, a
    // member this pass created may not have become ready, and a member with no
    // tmux session to create at all — an ACP target — has not been started yet.
    // Counting creations instead would call a bundle healthy on the strength of
    // `new-session` returning, and would report a target `up` never tried to
    // start as one that failed.
    // Supervised members come through this same pass:
    // `startup_member`'s supervised-first arm elects their worker
    // eagerly (the eager start IS the election — the normal worker
    // a first send would elect, started at host time), so exactly
    // one payload owner starts for them and `list` availability
    // reflects a serving adapter session before any send.
    // Supervised ownership is a legacy-exclusion there, never a
    // reason to skip supervised reconciliation or evidence of
    // readiness: a custody-retained member re-enters through the
    // retained host, and an adapter-less member under unproven
    // supervised custody is blocked with a typed failure below.
    let pending = members
        .iter()
        .filter(|member| {
            !report
                .failed_startups
                .iter()
                .any(|failure| failure.session_id == member.id)
        })
        .cloned()
        .collect::<Vec<_>>();
    let (ready_session_count, mut failed_startups, elected_sessions) =
        startup_members(
            delivery,
            bundle.bundle_name.as_str(),
            runtime_directory,
            tmux_socket,
            &pending,
            choices_pending_max,
        )?;
    report.ready_session_count = ready_session_count;
    report.elected_sessions = elected_sessions;
    report.failed_startups.append(&mut failed_startups);

    report.failed_startups = crate::relay::persist_startup_failures(
        bundle.bundle_name.as_str(),
        runtime_directory,
        &report.failed_startups,
    )
    .map_err(|cause| {
        relay_error(
            "internal_unexpected_failure",
            "failed to persist startup failure history during reconciliation",
            Some(json!({ "bundle_name": bundle.bundle_name, "cause": cause })),
        )
    })?;

    let _ = cleanup_tmux_server_when_unowned(tmux_socket)?;
    Ok(report)
}

#[path = "lifecycle_startup_records.rs"]
mod startup_records;
use self::startup_records::{creation_failure_record, member_failure_record};

/// Brings one configured member to ready state, or reports why it could not.
///
/// Settles one legacy creation attempt by creation-stage
/// evidence: pre-spawn failures release the attempt;
/// new-session refusals release only when the session is
/// demonstrably absent (corroboration, never absence alone
/// after a spawn); spawned failures commit custody (a session
/// was created — later absence by name does not unwind it).
fn settle_legacy_attempt(
    delivery: &Arc<DeliveryContext>,
    bundle_name: &str,
    runtime_directory: &Path,
    member_id: &str,
    token: u64,
    stage: CreationStage,
    tmux_socket: &Path,
) {
    match stage {
        CreationStage::PreSpawn => {
            delivery.release_legacy_attempt_for(
                bundle_name,
                runtime_directory,
                member_id,
                token,
            );
        },
        CreationStage::NewSessionRefused => {
            if matches!(session_exists(tmux_socket, member_id), Ok(false)) {
                delivery.release_legacy_attempt_for(
                    bundle_name,
                    runtime_directory,
                    member_id,
                    token,
                );
            } else {
                delivery.commit_legacy_ownership_for(
                    bundle_name,
                    runtime_directory,
                    member_id,
                    token,
                );
            }
        },
        CreationStage::Spawned | CreationStage::UncertainPostSpawn => {
            delivery.commit_legacy_ownership_for(
                bundle_name,
                runtime_directory,
                member_id,
                token,
            );
        },
    }
}

/// The single per-member bring-up step, shared by the startup pass and the
/// reconcile/`up` pass. The two have to agree about what starting a member
/// *means*, not merely about how to observe one: a transport the startup path
/// initializes but the reconcile path only inspects would have `up` report the
/// member failed for the sole reason that `up` never tried to start it.
///
/// Idempotent for every transport — a tmux member whose session exists is only
/// checked for readiness, and an ACP member whose worker is already registered is
/// left alone — so a repeated pass over a healthy bundle changes nothing.
///
/// Returns whether this pass newly elected a supervised worker
/// (vs adopting one already serving): the reconcile `changed`
/// accounting carries new elections, so a first `up` that starts
/// an adapter reports hosted while a repeated `up` reports
/// skipped. Legacy arms always return `false` — their creations
/// are already carried by the reconcile tmux phase.
fn startup_member(
    delivery: &Arc<DeliveryContext>,
    bundle_name: &str,
    runtime_directory: &Path,
    tmux_socket: &Path,
    member: &BundleMember,
    choices_pending_max: usize,
) -> Result<bool, (String, String, Option<serde_json::Value>)> {
    // Supervised members start through the supervised arm FIRST,
    // before any session-kind branch: eager election of the normal
    // worker (host + wire transport exclusively — never a legacy
    // tmux session, ACP bootstrap, or in-process Pty beside it).
    // The arm owns failure accounting: a missing executable, bind
    // refusal, or deadline is a typed startup failure, and a
    // custody-retained host re-enters through the same build.
    // Supervised ownership is never consulted here — it is a
    // legacy exclusion (below), not readiness evidence and not a
    // reason to skip.
    if member.adapter.is_some() {
        return initialize_supervised_target_for_startup(
            delivery,
            bundle_name,
            runtime_directory,
            member,
            choices_pending_max,
        );
    }
    // An adapter-less member under supervised ownership is under
    // unproven supervised cessation retained in recovery custody
    // (its profile lost the registration while custody held):
    // blocked, not ready — a typed failed-stop in failure
    // accounting, never a silent skip and never a deferral. The
    // legacy arms below must not create a payload beside the
    // possibly-live predecessor.
    if delivery.has_supervised_ownership_for(
        bundle_name,
        runtime_directory,
        &member.id,
    ) {
        return Err((
            "relay.supervised_failed_stop".to_string(),
            "supervised cessation unproven and retained in recovery \
             custody; member blocked until recovery retire proves cessation"
                .to_string(),
            Some(json!({
                "target_session": member.id,
            })),
        ));
    }
    match &member.target {
        TargetConfiguration::Tmux(_) => {
            // Same per-attempt check-and-reserve as reconcile
            // creation: claim before creating, settle by
            // creation-stage evidence on failure.
            match delivery.claim_legacy_ownership_for(
                bundle_name,
                runtime_directory,
                &member.id,
            ) {
                OwnershipClaim::Attempt(token) => {
                    match startup_tmux_member(tmux_socket, member) {
                        Ok(()) => {
                            delivery.commit_legacy_ownership_for(
                                bundle_name,
                                runtime_directory,
                                &member.id,
                                token,
                            );
                            Ok(false)
                        },
                        Err(error) => {
                            settle_legacy_attempt(
                                delivery,
                                bundle_name,
                                runtime_directory,
                                &member.id,
                                token,
                                error.creation_stage,
                                tmux_socket,
                            );
                            Err((error.code, error.message, error.details))
                        },
                    }
                },
                // Committed custody: startup checks/creates under
                // the existing claim. Outstanding attempt or
                // supervised ownership: skip — never start a
                // second creation or roll back the first.
                OwnershipClaim::Committed => {
                    match startup_tmux_member(tmux_socket, member) {
                        Ok(()) => Ok(false),
                        Err(error) => {
                            Err((error.code, error.message, error.details))
                        },
                    }
                },
                OwnershipClaim::AttemptOutstanding
                | OwnershipClaim::Denied => Ok(false),
            }
        },
        TargetConfiguration::Acp(_) => initialize_acp_target_for_startup(
            delivery,
            bundle_name,
            runtime_directory,
            member,
            choices_pending_max,
        )
        .map(|()| false),
        // Pty members elect their delivery worker at bring-up through the
        // registry, the same election a first delivery would run: whichever
        // site wins owns the target's only worker, and the child is spawned
        // inside that worker's first generation build. Without the `pty`
        // feature there is no Pty transport to construct, so the member
        // still records ready on clean config resolution.
        #[cfg(feature = "pty")]
        TargetConfiguration::Pty(_) => initialize_pty_target_for_startup(
            delivery,
            bundle_name,
            runtime_directory,
            member,
        )
        .map(|()| false),
        #[cfg(not(feature = "pty"))]
        TargetConfiguration::Pty(_) => Ok(false),
        // Adapter members with a launch record returned through the
        // supervised arm above; reaching here means the record is
        // absent — a configuration inconsistency, typed loudly
        // rather than silently skipped.
        TargetConfiguration::Adapter => Err((
            "relay.adapter_config".to_string(),
            "adapter target without a launch record cannot start \
             through legacy bring-up"
                .to_string(),
            Some(json!({
                "target_session": member.id,
            })),
        )),
        // `ui`/`pubsub` members have no implemented startup path; record a
        // structured startup failure and exclude them from active routing.
        TargetConfiguration::Ui | TargetConfiguration::Pubsub => Err((
            "runtime_session_type_not_implemented".to_string(),
            "session type delivery is not yet implemented".to_string(),
            None,
        )),
    }
}

/// Brings up each member of `members`, returning how many reached ready state,
/// a record for each that did not, and the members whose supervised
/// worker this pass newly elected (adopted workers are not listed).
fn startup_members(
    delivery: &Arc<DeliveryContext>,
    bundle_name: &str,
    runtime_directory: &Path,
    tmux_socket: &Path,
    members: &[BundleMember],
    choices_pending_max: usize,
) -> Result<(usize, Vec<StartupFailureRecord>, Vec<String>), RelayError> {
    let mut ready_session_count = 0usize;
    let mut failed_startups = Vec::<StartupFailureRecord>::new();
    let mut elected_sessions = Vec::<String>::new();
    for member in members {
        match startup_member(
            delivery,
            bundle_name,
            runtime_directory,
            tmux_socket,
            member,
            choices_pending_max,
        ) {
            Ok(newly_elected) => {
                clear_session_startup_failures(
                    runtime_directory,
                    member.id.as_str(),
                )?;
                // Serving now: any held/deferred inscription (the
                // process-only host path) is discharged by this
                // attempt, so `list` stops reporting it.
                delivery.clear_member_deferred_for(
                    bundle_name,
                    runtime_directory,
                    member.id.as_str(),
                );
                delivery.clear_member_held_for(
                    bundle_name,
                    runtime_directory,
                    member.id.as_str(),
                );
                if newly_elected {
                    elected_sessions.push(member.id.clone());
                }
                ready_session_count += 1;
            },
            Err(error) => {
                // An attempted startup discharges a stale
                // held/deferred inscription even on failure: the
                // failure record below is now the member's truth,
                // and `list` must not keep reporting a deferral
                // for a member whose election was tried and failed.
                delivery.clear_member_deferred_for(
                    bundle_name,
                    runtime_directory,
                    member.id.as_str(),
                );
                delivery.clear_member_held_for(
                    bundle_name,
                    runtime_directory,
                    member.id.as_str(),
                );
                failed_startups.push(member_failure_record(member, error))
            },
        }
    }
    Ok((ready_session_count, failed_startups, elected_sessions))
}

fn startup_loaded_bundle(
    delivery: &Arc<DeliveryContext>,
    bundle: &BundleConfiguration,
    paths: &BundleRuntimePaths,
    choices_pending_max: usize,
) -> Result<BundleStartupReport, RelayError> {
    let runtime_directory = paths.runtime_directory.as_path();
    let tmux_socket = paths.tmux_socket.as_path();
    // The legacy keep set, aligned with reconcile's: supervised
    // members and custody-held members are not configured legacy
    // sessions — a relay-socket session under their names is
    // stale-owned custody and prunes below, before any election.
    let configured_tmux_sessions = bundle
        .members
        .iter()
        .filter(|member| matches!(member.target, TargetConfiguration::Tmux(_)))
        .filter(|member| member.adapter.is_none())
        .filter(|member| {
            !delivery.has_supervised_ownership_for(
                &bundle.bundle_name,
                runtime_directory,
                &member.id,
            )
        })
        .map(|member| member.id.clone())
        .collect::<HashSet<_>>();

    let mut stale_owned = list_owned_sessions(tmux_socket)?
        .into_iter()
        .filter(|session_name| {
            !configured_tmux_sessions.contains(session_name)
        })
        .collect::<Vec<_>>();
    stale_owned.sort();
    for session_name in stale_owned {
        prune_owned_session(tmux_socket, &session_name)?;
    }

    // Register a static unified-registry entry for every configured member
    // before attempting startup, so look/raww resolve the target's capabilities
    // from the registry and an offline-but-declared principal is a known target
    // (not an unknown one). The entries persist independently of transport
    // readiness; a Hello later flips a member online.
    register_configured_bundle_principals(delivery, bundle)?;

    let mut members = members_for_spawn(bundle, paths);
    members.sort_by(|left, right| left.id.cmp(&right.id));

    let (ready_session_count, failed_startups, _elected_sessions) =
        startup_members(
            delivery,
            bundle.bundle_name.as_str(),
            runtime_directory,
            tmux_socket,
            &members,
            choices_pending_max,
        )?;

    Ok(BundleStartupReport {
        ready_session_count,
        failed_startups,
    })
}

fn clear_session_startup_failures(
    runtime_directory: &Path,
    session_id: &str,
) -> Result<(), RelayError> {
    note_session_served_successfully(runtime_directory, session_id).map_err(|reason| {
        relay_error(
            "internal_unexpected_failure",
            "failed to clear startup failure history after successful session startup",
            Some(json!({"session_id": session_id, "cause": reason})),
        )
    })
}

fn startup_timestamp() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

#[cfg(test)]
#[path = "lifecycle_settle_tests.rs"]
mod settle_tests;
