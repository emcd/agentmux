//! The production supervisor: one owner composing spawn, bind,
//! fence, and replacement.
//!
//! Helpers alone are not a lifecycle: this owner is the only path
//! that spends generations, binds children, publishes replacements,
//! and tears down. One live generation per target, enforced by the
//! owner — not by convention: duplicate launches refuse, verdicts
//! are produced by the owner's own observation (never taken from a
//! caller), retirement and store publication happen in one
//! owner-bound transition, and every teardown is bounded. It is
//! callable independently of bundle, schema, and submit wiring —
//! constructed from [`AdapterSupervisorConfig`] alone — so tests
//! and the traffic follow-on drive the same composition production
//! uses.
//!
//! A bind is spawn, bounded hello read, validation against the
//! actually spawned target, bounded result write, and a ping/pong
//! round trip as positive post-bind evidence, all before the
//! adapter is admitted. A refusal or timeout tears the child down
//! boundedly: terminate, bounded wait, escalate, reap — never an
//! orphan, never an unbounded wait. Replacement is admitted only
//! on a positive fence verdict the owner itself observed for the
//! retired generation; a negative verdict denies replacement and
//! the target holds.
//!
//! Exclusive waitership: the supervisor is the sole waiter on
//! every child it spawns — the `Child` handle moves into the
//! bound generation at assemble, and only the owner's teardown
//! and Drop paths ever wait on it. The non-reaping exit poll
//! (`WNOWAIT`) pins the PID only under this premise: it catches
//! an already-lost child (ECHILD fails closed as uncertain) but
//! cannot cover a concurrent external reap racing the
//! check-then-signal window. No such waiter exists by
//! construction; embedding layers must preserve that (never
//! waitpid a supervised child), as a violation is detected
//! fail-closed on the next observation but the window itself is
//! excluded by contract, not by mechanism.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD as Base64};

use super::bind::{
    BOOTSTRAP_MAX_FRAME_BYTES, HelloProposal, evaluate_hello,
    validate_hello_envelope,
};
use super::bound::BoundAdapter;
use super::bound::traffic::{PersistHandler, PersistOutcome, PersistRequest};
use super::config::AdapterSupervisorConfig;
use super::failures::TransportFailure;
use super::generation::{AdapterGenerationLedger, InstanceId};
use super::pipe::ReadError;
use super::process::{LaunchOutcome, SupervisedProcess};
use super::store::ResumeStore;
use crate::relay::delivery::fence::FenceVerdict;

/// Owner-shared lifecycle state. One slot per target with an
/// explicit lifecycle: at most one generation is ever live,
/// starting, or retiring for a target, and only the owner moves
/// slots — never a dropped handle, never a caller verdict.
#[derive(Debug)]
struct SupervisorState {
    ledger: AdapterGenerationLedger,
    store: ResumeStore,
    slots: HashMap<String, Slot>,
}

/// The per-target lifecycle, owned exclusively by the
/// supervisor. `FailedStop` blocks ordinary launch: a fenced or
/// torn-down generation that never proved cessation must go
/// through retire-then-admit, never around it. The ledger counts
/// spent numbers (every attempt issues, never reused); the slot
/// carries admission authority — the two are never conflated, so
/// a retry after clean teardown issues fresh and still passes on
/// the predecessor proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    /// No generation: fresh launch may reserve.
    Idle,
    /// Bind in flight (spawned, not yet admitted), holding the
    /// issued number it binds under.
    Starting { generation: u64 },
    /// Admitted and authoritative for the target.
    Live { generation: u64 },
    /// Fence in progress; no admission either way.
    Retiring { generation: u64 },
    /// Fence proved cessation; only admit may move forward.
    Retired { generation: u64 },
    /// Cessation unproven: ordinary launch stays refused until a
    /// later retire proves it. The recovery owner is whoever holds
    /// the handle — retire it, then admit on the proof.
    FailedStop { generation: u64 },
}

/// The supervisor: config, instance identity, and shared lifecycle
/// state under one owner.
#[derive(Debug)]
pub struct Supervisor {
    config: AdapterSupervisorConfig,
    instance: InstanceId,
    state: Arc<Mutex<SupervisorState>>,
}

/// Why a bind did not produce an admitted adapter. Never
/// `Clone`: the uncertain-cleanup case carries the live handle
/// itself, and handles are one-use by construction.
#[derive(Debug)]
pub enum BindRefusal {
    /// Spawn or validation refused with a typed failure; the child
    /// (if any) was torn down boundedly.
    Refused(TransportFailure),
    /// No hello before the handshake deadline; torn down boundedly.
    HelloTimeout,
    /// The child died or went silent mid-bind; torn down boundedly.
    Lost(String),
    /// The post-bind ping did not prove a live peer; torn down.
    PingFailed(String),
    /// The target already has a live generation; no rival minted.
    Occupied(String),
    /// The bind failed and cessation is unproven: the slot is
    /// `FailedStop` and the caller owns recovery — retire this
    /// handle until it proves cessation, then admit on the proof.
    /// Dropping it instead wedges the target failed-closed.
    UncertainCleanup {
        reason: String,
        handle: Box<BoundAdapter>,
    },
}

/// Proof that a generation retired under this owner: the exact
/// predecessor, the verdict the owner's own observation produced,
/// the instance that owns both, and any payloads still unswept
/// at verdict time (non-empty only on a negative verdict for a
/// may-daemonize deployment). Fields are private —
/// [`retire`](Supervisor::retire) is the only constructor — and
/// the slot transition it names is consumed atomically by
/// [`admit_replacement`](Supervisor::admit_replacement): no Clone,
/// no foreign instance, no replay.
#[derive(Debug)]
pub struct RetiredAdapter {
    target_generation: (String, u64),
    verdict: FenceVerdict,
    instance: String,
    unswept_payloads: Vec<u32>,
}

impl RetiredAdapter {
    pub fn target(&self) -> &str {
        &self.target_generation.0
    }

    pub fn generation(&self) -> u64 {
        self.target_generation.1
    }

    pub fn verdict(&self) -> FenceVerdict {
        self.verdict
    }

    /// Payload pids still live and unswept at verdict time. Empty
    /// on every Positive verdict and on negatives that left
    /// nothing captured behind.
    pub fn unswept_payloads(&self) -> &[u32] {
        &self.unswept_payloads
    }
}

impl Supervisor {
    /// Owns supervision for one adapter target. Validates the
    /// configuration up front: an invalid config never spawns.
    pub fn new(
        config: AdapterSupervisorConfig,
    ) -> Result<Self, TransportFailure> {
        config.validate()?;
        let max_retained = config.max_retained_write_ids as usize;
        let instance = InstanceId::fresh();
        let ledger = AdapterGenerationLedger::new(instance.clone());
        let store = ResumeStore::new(max_retained);
        store.open_instance(instance.as_str());
        Ok(Self {
            config,
            instance,
            state: Arc::new(Mutex::new(SupervisorState {
                ledger,
                store,
                slots: HashMap::new(),
            })),
        })
    }

    pub fn instance(&self) -> &InstanceId {
        &self.instance
    }

    pub fn current_generation(&self, target: &str) -> Option<u64> {
        self.state
            .lock()
            .expect("supervisor poisoned")
            .ledger
            .current(target)
    }

    /// Spawns, binds, and ping-proves one adapter generation for
    /// the configured target. Refuses unless the slot is Idle:
    /// one live generation per target, no rivals. The number is
    /// issued atomically with the Starting reservation — every
    /// attempt spends, never reused — and publication with the
    /// Live move happens only on the success path. A failed bind
    /// tears the child down boundedly: proven dead returns Idle,
    /// unproven returns the handle for owner recovery under
    /// FailedStop, never silently dropped.
    pub fn launch_and_bind(&self) -> Result<BoundAdapter, BindRefusal> {
        let target = self.config.target_session.clone();
        // Reserve Starting atomically with issuance: a concurrent
        // launch sees the reservation instead of minting a rival.
        let generation = {
            let mut state = self.state.lock().expect("supervisor poisoned");
            match state.slots.get(&target).copied().unwrap_or(Slot::Idle) {
                Slot::Idle => {},
                slot => {
                    return Err(BindRefusal::Refused(Self::occupied_failure(
                        &target, slot,
                    )));
                },
            }
            let generation = state.ledger.issue(&target);
            state
                .slots
                .insert(target.clone(), Slot::Starting { generation });
            generation
        };
        let process = match SupervisedProcess::spawn(&self.config) {
            LaunchOutcome::Launched(child) => child,
            // No child was acquired: known absence, so back to Idle
            // is safe — there is nothing to fence.
            LaunchOutcome::Refused(failure) => {
                let mut state =
                    self.state.lock().expect("supervisor poisoned");
                state.slots.insert(target, Slot::Idle);
                return Err(BindRefusal::Refused(failure));
            },
        };
        let mut bound = BoundAdapter::assemble(
            generation,
            target.clone(),
            process,
            &self.instance,
        );
        let outcome = self.bind_inner(&mut bound, &target, generation);
        match outcome {
            Ok(resume_source) => {
                let mut state =
                    self.state.lock().expect("supervisor poisoned");
                // Publication imports the staged resume source —
                // the last published namespace — never an
                // unpublished process predecessor.
                let imported =
                    state.store.publish_with_import(generation, resume_source);
                bound.set_imported_resume_entries(imported);
                state.slots.insert(target, Slot::Live { generation });
                Ok(bound)
            },
            Err(refusal) => {
                let ceased = bound.teardown(Duration::from_millis(
                    self.config.handshake_timeout_ms,
                ));
                if ceased {
                    // Proven dead: nothing was ever admitted, so Idle
                    // is safe with the spent number left behind.
                    let mut state =
                        self.state.lock().expect("supervisor poisoned");
                    state.slots.insert(target, Slot::Idle);
                    Err(refusal)
                } else {
                    let mut state =
                        self.state.lock().expect("supervisor poisoned");
                    state
                        .slots
                        .insert(target, Slot::FailedStop { generation });
                    Err(BindRefusal::UncertainCleanup {
                        reason: format!("{refusal:?}"),
                        handle: Box::new(bound),
                    })
                }
            },
        }
    }

    /// Refusal for an occupied slot, naming the state so the
    /// caller can tell busy-startup from fencing from failed-stop.
    fn occupied_failure(target: &str, slot: Slot) -> TransportFailure {
        let (code, reason) = match slot {
            Slot::Starting { .. } => (
                "target-generation",
                format!("target {target:?} already has a bind in flight"),
            ),
            Slot::Live { .. } | Slot::Retiring { .. } => (
                "target-generation",
                format!("target {target:?} already has a live generation"),
            ),
            Slot::Retired { .. } => (
                "target-generation",
                format!(
                    "target {target:?} awaits admit after retire; launch is not the path"
                ),
            ),
            Slot::FailedStop { .. } => (
                "target-failed-stop",
                format!(
                    "target {target:?} is failed/stopped: retire must prove cessation first"
                ),
            ),
            Slot::Idle => {
                unreachable!("Idle is reservable, never occupied")
            },
        };
        TransportFailure::backpressure(code, reason)
    }

    /// Retires a bound generation under this owner: fences,
    /// terminates out-of-band, and observes to `grace`. The
    /// verdict comes from the owner's own observation — never
    /// from a caller. The handle's owner and the exact held
    /// transition are verified BEFORE any signal: a foreign handle
    /// for the same target and number is rejected without
    /// signaling its child and without touching the local slot,
    /// which stays live. Positive moves the slot to Retired, so
    /// only [`admit_replacement`](Self::admit_replacement) can
    /// move it forward; negative or uncertain moves it to
    /// FailedStop, which blocks ordinary launch until a later
    /// retire proves cessation. Returns the unforgeable proof
    /// admit consumes.
    pub fn retire(
        &self,
        bound: &mut BoundAdapter,
        grace: Duration,
    ) -> Result<RetiredAdapter, BindRefusal> {
        if bound.owner() != &self.instance {
            return Err(BindRefusal::Refused(TransportFailure::binding(
                "retire names a handle owned by a foreign supervisor",
                None,
            )));
        }
        {
            let mut state = self.state.lock().expect("supervisor poisoned");
            match state.slots.get(bound.target()).copied() {
                Some(Slot::Live { generation })
                    if generation == bound.generation() => {},
                Some(Slot::FailedStop { generation })
                    if generation == bound.generation() => {},
                _ => {
                    return Err(BindRefusal::Refused(
                        TransportFailure::superseded_generation(
                            "retire names a generation that does not hold the target",
                            None,
                        ),
                    ));
                },
            }
            // Slot authority implies ledger currency under
            // issue-at-reserve: a mismatch is owner-state desync,
            // fail closed rather than admit on it.
            if !state.ledger.is_current(
                bound.target(),
                bound.generation(),
                &self.instance,
            ) {
                return Err(BindRefusal::Refused(
                    TransportFailure::superseded_generation(
                        "retire names a generation outside ledger currency",
                        None,
                    ),
                ));
            }
            let (target, generation) =
                (bound.target().to_string(), bound.generation());
            state.slots.insert(target, Slot::Retiring { generation });
        }
        bound.fence_generation();
        let ceased = bound.teardown(grace);
        let verdict = if ceased {
            FenceVerdict::Positive
        } else {
            FenceVerdict::Negative
        };
        let (target, generation) =
            (bound.target().to_string(), bound.generation());
        {
            let mut state = self.state.lock().expect("supervisor poisoned");
            let slot = if ceased {
                Slot::Retired { generation }
            } else {
                Slot::FailedStop { generation }
            };
            state.slots.insert(target.clone(), slot);
        }
        Ok(RetiredAdapter {
            target_generation: (target, generation),
            verdict,
            instance: self.instance.as_str().to_string(),
            unswept_payloads: bound.unswept_payload_pids(),
        })
    }

    /// Tears down a bound generation without fencing for
    /// replacement (operator abort paths): verifies owner and the
    /// exact held transition BEFORE any signal — a foreign handle
    /// is rejected without signaling its child and without a slot
    /// write, so the local live slot stays live — then bounded
    /// teardown, Idle only on observed cessation, FailedStop
    /// otherwise. A negative or uncertain teardown never reopens
    /// ordinary launch.
    pub fn teardown_bound(&self, bound: &mut BoundAdapter) -> bool {
        if bound.owner() != &self.instance {
            return false;
        }
        {
            let state = self.state.lock().expect("supervisor poisoned");
            match state.slots.get(bound.target()).copied() {
                Some(Slot::Live { generation })
                    if generation == bound.generation() => {},
                Some(Slot::FailedStop { generation })
                    if generation == bound.generation() => {},
                _ => return false,
            }
        }
        bound
            .teardown(Duration::from_millis(self.config.handshake_timeout_ms));
        let mut state = self.state.lock().expect("supervisor poisoned");
        let ceased = bound.generation_ceased();
        let (target, generation) =
            (bound.target().to_string(), bound.generation());
        let slot = if ceased {
            Slot::Idle
        } else {
            Slot::FailedStop { generation }
        };
        state.slots.insert(target, slot);
        ceased
    }

    /// Admits a replacement generation for a retired one. The proof
    /// must be positive, carry this supervisor's instance, and name
    /// the generation the slot holds retired — the check and the
    /// move to Starting happen atomically, so concurrent or stale
    /// replacements lose and a negative verdict admits nothing.
    /// Authority is the slot plus the instance-bound proof, never
    /// the spent ledger counter: each attempt issues fresh (no
    /// reuse), so a retry after clean teardown passes on the same
    /// predecessor proof. Store publication (with explicit import)
    /// and the new bind happen in this one owner-bound transition;
    /// a failed bind with proven cessation returns the slot to
    /// Retired for retry, while unproven cessation keeps FailedStop
    /// and returns the handle for owner recovery.
    pub fn admit_replacement(
        &self,
        retired: &RetiredAdapter,
    ) -> Result<BoundAdapter, BindRefusal> {
        if !matches!(retired.verdict, FenceVerdict::Positive) {
            return Err(BindRefusal::Refused(TransportFailure::shutdown(
                format!(
                    "negative fence for generation {}: no replacement admitted",
                    retired.generation()
                ),
            )));
        }
        if retired.instance != self.instance.as_str() {
            return Err(BindRefusal::Refused(TransportFailure::binding(
                "fence proof carries a foreign supervisor instance",
                None,
            )));
        }
        let (target, generation) =
            (retired.target().to_string(), retired.generation());
        let next = {
            let mut state = self.state.lock().expect("supervisor poisoned");
            match state.slots.get(&target).copied() {
                Some(Slot::Retired {
                    generation: retired_gen,
                }) if retired_gen == generation => {},
                _ => {
                    return Err(BindRefusal::Refused(
                        TransportFailure::superseded_generation(
                            "fence proof does not match the retired slot",
                            None,
                        ),
                    ));
                },
            }
            let next = state.ledger.issue(&target);
            state
                .slots
                .insert(target.clone(), Slot::Starting { generation: next });
            next
        };
        let process = match SupervisedProcess::spawn(&self.config) {
            LaunchOutcome::Launched(child) => child,
            // No child was acquired: known absence — back to Retired
            // so the same proof retries clean with a fresh number.
            LaunchOutcome::Refused(failure) => {
                let mut state =
                    self.state.lock().expect("supervisor poisoned");
                state.slots.insert(target, Slot::Retired { generation });
                return Err(BindRefusal::Refused(failure));
            },
        };
        let mut bound = BoundAdapter::assemble(
            next,
            target.clone(),
            process,
            &self.instance,
        );
        let outcome = self.bind_inner(&mut bound, &target, next);
        match outcome {
            Ok(resume_source) => {
                let mut state =
                    self.state.lock().expect("supervisor poisoned");
                // The import follows the staged handshake source,
                // not the retired process predecessor: a generation
                // that never published contributes no resume image.
                let imported =
                    state.store.publish_with_import(next, resume_source);
                bound.set_imported_resume_entries(imported);
                state.slots.insert(target, Slot::Live { generation: next });
                Ok(bound)
            },
            Err(refusal) => {
                let ceased = bound.teardown(Duration::from_millis(
                    self.config.handshake_timeout_ms,
                ));
                if ceased {
                    // Proven dead: the spent number stays spent and
                    // the slot returns to Retired, so the same proof
                    // retries with a fresh number — never reused.
                    let mut state =
                        self.state.lock().expect("supervisor poisoned");
                    state.slots.insert(target, Slot::Retired { generation });
                    Err(refusal)
                } else {
                    let mut state =
                        self.state.lock().expect("supervisor poisoned");
                    state
                        .slots
                        .insert(target, Slot::FailedStop { generation: next });
                    Err(BindRefusal::UncertainCleanup {
                        reason: format!("{refusal:?}"),
                        handle: Box::new(bound),
                    })
                }
            },
        }
    }

    fn bind_inner(
        &self,
        bound: &mut BoundAdapter,
        target: &str,
        generation: u64,
    ) -> Result<Option<u64>, BindRefusal> {
        let exchange_bound =
            Duration::from_millis(self.config.handshake_timeout_ms);
        let deadline = Instant::now() + exchange_bound;
        let hello_text = bound
            .read_frame(deadline, BOOTSTRAP_MAX_FRAME_BYTES)
            .map_err(|error| match error {
                ReadError::Timeout => BindRefusal::HelloTimeout,
                ReadError::Eof => BindRefusal::Lost(
                    "child closed stdout mid-bind".to_string(),
                ),
                ReadError::OverCap(bytes) => {
                    BindRefusal::Refused(TransportFailure::framing(
                        format!("hello frame exceeds cap at {bytes} bytes"),
                        None,
                    ))
                },
                ReadError::Io(detail) => BindRefusal::Lost(detail),
            })?;
        let hello: serde_json::Value = serde_json::from_str(&hello_text)
            .map_err(|_| {
                BindRefusal::Refused(TransportFailure::framing(
                    "hello is not one JSON object",
                    None,
                ))
            })?;
        validate_hello_envelope(&hello).map_err(BindRefusal::Refused)?;
        let id = hello.get("id").cloned().expect("envelope validated");
        let params = hello.get("params").cloned().expect("envelope validated");
        let proposal: HelloProposal =
            serde_json::from_value(params).map_err(|_| {
                BindRefusal::Refused(TransportFailure::framing(
                    "hello params do not match the handshake shape",
                    None,
                ))
            })?;
        // Bound against the actually spawned target: the owner
        // never takes a caller-supplied target here.
        let selection = match evaluate_hello(&self.config, target, &proposal) {
            super::bind::BindOutcome::Bound(selection) => selection,
            super::bind::BindOutcome::Refused { failure, .. } => {
                return Err(BindRefusal::Refused(failure));
            },
        };
        let (snapshot, resume_source) = self.stage_resume();
        bound
            .write_result(
                &id,
                &self.instance,
                generation,
                &selection,
                &snapshot,
                deadline,
            )
            .map_err(BindRefusal::Lost)?;
        bound
            .ping(&self.instance, target, generation, &selection, deadline)
            .map_err(BindRefusal::PingFailed)?;
        // The ping proved a live peer on the synchronous path;
        // hand the pipe to the traffic reader thread for all
        // steady-state operations from here on.
        bound.start_traffic(&selection, Some(self.persist_handler()));
        Ok(resume_source)
    }

    /// The `persistState` store callback for bound traffic:
    /// commits into this supervisor's resume store under the
    /// shared state lock. Tag validation already happened in the
    /// traffic core; refusal codes map onto the wire's closed
    /// persisted/refusal vocabulary, everything else is a
    /// validation failure answered as a wire error.
    fn persist_handler(&self) -> PersistHandler {
        let state = Arc::clone(&self.state);
        let instance = self.instance.as_str().to_string();
        Arc::new(move |request: PersistRequest| {
            let guard = state.lock().expect("supervisor poisoned");
            match guard.store.persist(
                &instance,
                request.tag_generation,
                &request.write_id,
                request.blob,
            ) {
                Ok(()) => PersistOutcome::Persisted,
                Err(failure) => match failure.code.as_str() {
                    "relay.superseded_generation" => {
                        PersistOutcome::RefusedSuperseded
                    },
                    "relay.persistence_retention_full" => {
                        PersistOutcome::RefusedRetention
                    },
                    _ => PersistOutcome::Invalid(failure.reason),
                },
            }
        })
    }

    /// Stages one explicit resume image and its source together:
    /// the handshake snapshot and the later atomic publication
    /// import the SAME source. The source is the last published
    /// namespace — the process predecessor is authority for the
    /// slot, never evidence of resume continuity. Empty store
    /// stages no source.
    fn stage_resume(&self) -> (String, Option<u64>) {
        let state = self.state.lock().expect("supervisor poisoned");
        let source = state.store.current_generation();
        let entries = state.store.hydrate();
        drop(state);
        if entries.is_empty() {
            return (String::new(), None);
        }
        let map: std::collections::HashMap<String, String> = entries
            .into_iter()
            .map(|(id, blob)| (id, Base64.encode(blob)))
            .collect();
        let json = serde_json::to_string(&map).unwrap_or_default();
        (Base64.encode(json), source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_for(
        executable: &str,
        args: Vec<String>,
    ) -> AdapterSupervisorConfig {
        let mut config = AdapterSupervisorConfig::minimal("true", "alpha");
        if executable != "true" {
            config.executable = executable.to_string();
        }
        config.args = args;
        config.handshake_timeout_ms = 5_000;
        config
    }

    #[test]
    fn invalid_config_never_spawns() {
        let mut config = config_for("true", vec![]);
        config.executable.clear();
        let supervisor =
            Supervisor::new(config).expect_err("invalid config refuses");
        let _ = supervisor;
    }

    #[test]
    fn duplicate_launch_refuses_while_live() {
        // The executable here is never spawned: the slot is
        // pre-occupied below, so launch is refused at the
        // reservation step before any process exists. ("sleep"
        // resolves via PATH like the script fixtures; it is never
        // executed in this test.)
        let supervisor =
            Supervisor::new(config_for("sleep", vec!["30".to_string()]))
                .expect("config validates");
        // Sleep ignores nothing: it dies on the supervisor flags,
        // so bind fails — but the live slot is only taken on
        // success. Occupy it directly through the owner clock:
        {
            let mut state =
                supervisor.state.lock().expect("supervisor poisoned");
            state
                .slots
                .insert("alpha".to_string(), Slot::Live { generation: 1 });
        }
        match supervisor.launch_and_bind() {
            Err(BindRefusal::Refused(failure)) => {
                assert_eq!(failure.code, "relay.backpressure");
            },
            other => panic!("occupied target must refuse, got {other:?}"),
        }
    }

    #[test]
    fn negative_verdict_denies_replacement() {
        let config = config_for("true", vec![]);
        let supervisor = Supervisor::new(config).expect("config validates");
        // A proof the owner never issued: unforgeable by
        // construction, but the verdict gate must still deny it.
        let forged = RetiredAdapter {
            target_generation: ("alpha".to_string(), 1),
            verdict: FenceVerdict::Negative,
            instance: "rt-foreign".to_string(),
            unswept_payloads: Vec::new(),
        };
        match supervisor.admit_replacement(&forged) {
            Err(BindRefusal::Refused(failure)) => {
                assert_eq!(failure.code, "relay.shutdown");
            },
            other => panic!("negative verdict must deny, got {other:?}"),
        }
        assert_eq!(
            supervisor.current_generation("alpha"),
            None,
            "denied replacement issues nothing"
        );
    }

    #[test]
    fn stale_proof_denies_replacement() {
        let config = config_for("true", vec![]);
        let supervisor = Supervisor::new(config).expect("config validates");
        {
            let state = supervisor.state.lock().expect("supervisor poisoned");
            state.ledger.issue("alpha");
            state.ledger.issue("alpha");
        }
        let stale = RetiredAdapter {
            target_generation: ("alpha".to_string(), 1),
            verdict: FenceVerdict::Positive,
            instance: supervisor.instance.as_str().to_string(),
            unswept_payloads: Vec::new(),
        };
        match supervisor.admit_replacement(&stale) {
            Err(BindRefusal::Refused(failure)) => {
                assert_eq!(failure.code, "relay.superseded_generation");
            },
            other => panic!("stale proof must deny, got {other:?}"),
        }
    }

    #[test]
    fn admit_spawn_refusal_returns_to_retired() {
        // A retired slot whose replacement cannot spawn holds no
        // child: known absence, so the same proof retries clean
        // instead of wedging behind a phantom reservation.
        let mut config = config_for("true", vec![]);
        config.executable = "/nonexistent/agentmux-adapter-probe".to_string();
        let supervisor = Supervisor::new(config).expect("config validates");
        {
            let mut state =
                supervisor.state.lock().expect("supervisor poisoned");
            state.ledger.issue("alpha");
            state
                .slots
                .insert("alpha".to_string(), Slot::Retired { generation: 1 });
        }
        let proof = RetiredAdapter {
            target_generation: ("alpha".to_string(), 1),
            verdict: FenceVerdict::Positive,
            instance: supervisor.instance.as_str().to_string(),
            unswept_payloads: Vec::new(),
        };
        match supervisor.admit_replacement(&proof) {
            Err(BindRefusal::Refused(failure)) => {
                assert_eq!(failure.code, "relay.launch_permanent");
            },
            other => panic!("missing binary must refuse, got {other:?}"),
        }
        assert_eq!(
            supervisor
                .state
                .lock()
                .expect("supervisor poisoned")
                .slots
                .get("alpha"),
            Some(&Slot::Retired { generation: 1 }),
            "spawn refusal keeps the retired slot retryable"
        );
        assert_eq!(
            supervisor.current_generation("alpha"),
            Some(2),
            "refused spawn spends its number without going live"
        );
    }

    #[test]
    fn staged_resume_source_starts_empty() {
        let supervisor = Supervisor::new(config_for("true", vec![]))
            .expect("config validates");
        let (snapshot, source) = supervisor.stage_resume();
        assert!(snapshot.is_empty());
        assert_eq!(source, None);
    }

    #[test]
    fn staged_resume_source_tracks_last_published() {
        // One explicit source staged once: the handshake image and
        // the atomic publication import the SAME namespace — the
        // process predecessor never substitutes for it.
        let supervisor = Supervisor::new(config_for("true", vec![]))
            .expect("config validates");
        let instance = supervisor.instance.as_str().to_string();
        {
            let state = supervisor.state.lock().expect("supervisor poisoned");
            state.store.publish_with_import(1, None);
            state
                .store
                .persist(&instance, 1, "w1", b"one".to_vec())
                .expect("persists under the published generation");
        }
        let (snapshot, source) = supervisor.stage_resume();
        assert!(!snapshot.is_empty());
        assert_eq!(source, Some(1));
        // Launch-shaped publish imports the staged source.
        let imported = {
            let state = supervisor.state.lock().expect("supervisor poisoned");
            state.store.publish_with_import(2, source)
        };
        assert_eq!(imported, 1, "continuity imports the staged image");
        // The image is continuous under the new generation.
        let (snapshot2, source2) = supervisor.stage_resume();
        assert_eq!(source2, Some(2));
        assert_eq!(snapshot2, snapshot);
        // Admit-shaped publish after an unpublished predecessor:
        // the process predecessor contributes no namespace; the
        // staged source (last published) carries continuity.
        let imported3 = {
            let state = supervisor.state.lock().expect("supervisor poisoned");
            state.store.publish_with_import(3, source2)
        };
        assert_eq!(imported3, 1);
        assert_eq!(supervisor.stage_resume().1, Some(3));
    }

    #[test]
    fn retire_from_failed_stop_recovers() {
        let _serial = super::super::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A live child assembled under this instance with the slot
        // forced FailedStop — the shape an uncertain attempt leaves
        // for its recovery owner: retire tears it down, proves
        // cessation, and yields a Positive proof admit can consume.
        // The sleeper ignores supervisor argv and never speaks, so
        // the admit bind times out instead of binding.
        let sleeper = {
            let path = std::env::temp_dir()
                .join(format!("supervisor-sleeper-{}.sh", std::process::id()));
            std::fs::write(&path, "#!/bin/sh\nsleep 30\n")
                .expect("script writes");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut permissions = std::fs::metadata(&path)
                    .expect("script exists")
                    .permissions();
                permissions.set_mode(0o755);
                std::fs::set_permissions(&path, permissions)
                    .expect("script executable");
            }
            path
        };
        let mut config = config_for(&sleeper.to_string_lossy(), vec![]);
        config.handshake_timeout_ms = 1_000;
        let supervisor = Supervisor::new(config).expect("config validates");
        let child = match SupervisedProcess::spawn(&supervisor.config) {
            LaunchOutcome::Launched(child) => child,
            LaunchOutcome::Refused(failure) => {
                panic!("sleep spawns: {}", failure.reason)
            },
        };
        let mut bound = BoundAdapter::assemble(
            1,
            "alpha".to_string(),
            child,
            &supervisor.instance,
        );
        {
            let mut state =
                supervisor.state.lock().expect("supervisor poisoned");
            state.ledger.issue("alpha");
            state.slots.insert(
                "alpha".to_string(),
                Slot::FailedStop { generation: 1 },
            );
        }
        let proof = supervisor
            .retire(&mut bound, Duration::from_secs(10))
            .expect("retire recovers the failed stop");
        assert!(matches!(proof.verdict(), FenceVerdict::Positive));
        assert_eq!(proof.generation(), 1);
        // Admit spawns the same sleeper config: the bind times out
        // (no hello), teardown proves cessation, and the slot
        // returns to Retired for another attempt.
        match supervisor.admit_replacement(&proof) {
            Err(BindRefusal::HelloTimeout) => {},
            other => {
                panic!("sleeper admit must time out clean, got {other:?}")
            },
        }
        let _ = std::fs::remove_file(&sleeper);
    }
}
