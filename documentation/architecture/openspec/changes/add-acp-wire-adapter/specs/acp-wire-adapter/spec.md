## ADDED Requirements

### Requirement: ACP-profile adapter binary

The system SHALL provide an `agentmux-adapter-acp` binary speaking the ADAPTER SIDE of the re-frozen v2 agent-adapter wire: newline-delimited JSON-RPC 2.0 over stdio, `adapter.handshakeHello` with NO profile tag (a tag-carrying hello refuses typed), `adapter.submit` execution with trichotomy acks, `adapter.requestChoice` raising, `relay.look` poll answers, `persistState` writes, and `lifecycleEvent` emission. Wire shapes follow the re-frozen wire exactly; this change adds no wire method and alters no wire shape.

#### Scenario: ACP hello binds tag-free with declared latency

- **WHEN** the adapter completes version exchange
- **THEN** the hello carries no `adapter_profile` and declares `latency_declarations` covering the prompt turn-signal bound
- **AND** the binding is refused with a typed negotiation failure when declarations are missing, invalid, unbounded, or above max, per the supervision contract

### Requirement: Ordered ACP bootstrap inside the adapter

The adapter SHALL run the ordered ACP lifecycle — launch the agent child, publish the generation fencing surface before the first protocol request, `initialize` with capabilities negotiation, session select (configured id, else hydrated id when the supervisor store supplies one, else new), prompt-capability gate; in this change the configured-or-new legs are implemented and store hydration is the named follow-on (design D8) — Failure reporting splits at the bind: bootstrap runs before the wire handshake, so a bootstrap failure refuses startup (exit 2) with the frozen taxonomy code on stderr for operator diagnosis and the supervisor observes a pre-hello loss — typed-code carriage across bind is a named Backend follow-on, explicitly NOT claimed here. Permanent failures (capability gap, missing binary, denied exec) carry permanent-typed codes; retryable failures carry retryable codes.

#### Scenario: Generation surface precedes first request

- **WHEN** the adapter launches its agent child
- **THEN** the generation fencing surface is published before any ACP protocol request is attempted

#### Scenario: Permanent bootstrap failure carries a code

- **WHEN** bootstrap fails in a way respawn cannot resolve
- **THEN** the failure exits before bind carrying its permanent-typed code on stderr (never prose-only), and the supervisor's launch refusal is the observed outcome; supervisor keying on the code awaits the named typed-carriage follow-on

### Requirement: Submit drives the live framed write with write-evidence acks

Each admitted `adapter.submit` SHALL perform exactly one framed `session/prompt` write to the agent child carrying exactly the declared members. The reply SHALL be `Submitted` when the framed write succeeds, `RefusedBusy` (adapter single-flight, first-class, nothing queued) when a turn is already in flight, `TransportUnavailable` ONLY on provable no-effect (serialization failure, active-prompt refusal with demonstrably unbuffered bytes, no runtime), and `SubmissionUnknown` with `evidence_basis` otherwise. Completion of the turn SHALL arrive as target-health input only and SHALL NOT create a second disposition.

#### Scenario: Failed write without proof resolves unknown

- **WHEN** the framed write fails without proof that zero bytes left
- **THEN** the reply is `SubmissionUnknown` with its evidence basis, never success and never a silent retry

### Requirement: Agent permissions raise wire choices with dual cancel

Every agent permission request SHALL raise `adapter.requestChoice` carrying the adapter generation, originator-minted correlation, `message_id`, `target_session`, `decider_sessions`, title, species, details, and non-empty options — correlated on binding+correlation_id only, with the agent's native request id mapped locally and never appearing as a wire routing field — and SHALL block only its own turn resolver. The adapter SHALL record the outcome before answering the agent. Shutdown, respawn invalidation, or transport disconnect SHALL cancel the local resolver with `Cancelled` carrying the reason code; single-in-flight gate-drops SHALL resolve `Cancelled` with `busy_already_pending` and be inscribed with that code.

#### Scenario: Permission resolves through the wire round trip

- **WHEN** the agent raises a permission and the relay decides
- **THEN** the turn observes exactly the relay's outcome (Chosen with option and decider, or Cancelled with code) and the recorded outcome precedes the agent's answer

### Requirement: Look answers from the live replay buffer with prime-wait

Each `relay.look` SHALL render from the adapter's replay buffer with full freshness metadata, the generation the snapshot was read from, and stale/discontinuity flags. While the target reads initializing, the adapter SHALL wait up to the relay-supplied `prime_timeout_ms` for the first snapshot, then answer stale-tagged; zero timeout SHALL answer at once. A prime-wait in progress SHALL NOT block cancel, fence, ack, or choice traffic. ACP replay-buffer and pane-capture reads SHALL map to snapshot_source `live`.

#### Scenario: Initializing target primes then answers

- **WHEN** the relay reads a still-initializing target with a nonzero prime timeout
- **THEN** the adapter waits up to that timeout for the first snapshot before returning a stale-tagged result, serving all other traffic while held

### Requirement: Per-turn persist markers with supervisor hydration

The adapter SHALL emit `persistState` writes for completed-turn markers (adapter-owned resume state; never fabricated agent-effect bytes). Resume selection in this change is the configured session id (session/load) or a fresh session; supervisor-store hydration is the named resume-state follow-on. Tags carry the supervisor-issued binding; the adapter SHALL never check currency and SHALL never touch the current pointer.

#### Scenario: Completed turn persists its marker

- **WHEN** a turn genuinely completes (never at the write, never for a refused or no-effect submit)
- **THEN** the adapter submits a tagged persist write for the turn marker and continues on the supervisor's reply, refusing nothing locally on currency grounds
