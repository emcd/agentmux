## ADDED Requirements

### Requirement: Supervisor pipe-traffic operations with bounded triggers

The supervisor SHALL execute adapter submit and look operations over the bound pipe with pending-response routing keyed by binding plus wire id, bounded by the negotiated ack deadlines. A submit SHALL resolve `SubmissionUnknown` only on a bounded trigger (disconnect, fence, or watchdog expiry), never on absence-of-ack alone; `TransportUnavailable` SHALL be returned only for provable non-submission. Concurrent submit, look, and choice-reply traffic SHALL interleave without misrouting responses.

#### Scenario: Submit resolves through the adapter ack
- **WHEN** the relay submits a declared unit through a bound generation
- **THEN** the adapter's terminal outcome resolves every member of the unit exactly once, correlated by binding + wire id

#### Scenario: Disconnect after write resolves unknown
- **WHEN** the adapter pipe drops after a framed submit with no ack observed
- **THEN** the supervisor resolves the pending submit `SubmissionUnknown` on the disconnect trigger, never as success and never by blind replay

### Requirement: Inbound choice and persist dispatch

The supervisor SHALL dispatch adapter-originated `requestChoice` frames to the relay chooser off the pipe-read path, correlating on binding + correlation_id only, with native request ids mapped locally by the wire transport; a pending choice SHALL unblock Cancelled on fence or shutdown, never hang. Inbound `persistState` SHALL commit-or-refuse against the resume store before any reply is written, under the frozen retention and supersession rules.

#### Scenario: Choice raised mid-submit does not stall other traffic
- **WHEN** an adapter raises a choice while a submit is in flight
- **THEN** fence, look, and ack traffic keep progressing, and the choice resolves through the operator decision back to the same correlation

#### Scenario: Persist replies only after commit or refusal
- **WHEN** an adapter submits resume state
- **THEN** the reply arrives only after the store commit (persisted) or a typed refusal, never on receipt alone

### Requirement: Wire transport over the transports seam

The wire-backed transport SHALL deliver through the shared delivery-executor loop (declare-before-effect, always-ack) over an injected adapter channel, rendering peeked entries as submit members with negotiated content types and mapping outcomes to evidence (`Submitted`, `RefusedBusy` as no-effect single-flight, `TransportUnavailable`, `SubmissionUnknown`). Wire look SHALL map the unified kind vocabulary onto relay look payloads with `entry_meta` passthrough and honest freshness (synthetic snapshots stay stale). Transports code SHALL NOT import relay types to do so.

#### Scenario: Busy adapter refusal is no-effect evidence
- **WHEN** the wire transport submits while the adapter reports single-flight busy
- **THEN** the members resolve as no-effect evidence naming the adapter refusal, never as submitted and never as unknown

#### Scenario: Structured wire look needs no dialect state
- **WHEN** an adapter answers look with structured entries carrying `entry_meta`
- **THEN** the relay look payload carries the entries and metadata with freshness intact and no profile negotiated

### Requirement: Single-owner activation flip

Generation build SHALL construct exactly one payload owner per target by exclusive branch: a member carrying a launch record SHALL build the supervised host and wire transport and SHALL NOT build an in-process transport; adapter-less members SHALL keep their existing in-process paths with identical behavior. Replacement SHALL publish only after a positive fence proof on the supervised generation (negative verdicts fail stop with the unswept set inscribed). No target SHALL ever have both owners live.

#### Scenario: Supervised target executes once, parented by the adapter
- **WHEN** a send addresses an activated supervised target
- **THEN** exactly one payload execution occurs, owned by the adapter instance, and no in-process transport was built for the target

#### Scenario: Replacement waits for fence proof at activation
- **WHEN** a supervised generation must be replaced
- **THEN** no replacement publishes until cessation is positively proven; a negative verdict fail-stops the worker with the unswept payloads inscribed

### Requirement: Staged-host error paths retained and honored

The lifecycle host SHALL retain the supervisor and handle on uncertain-cleanup bind refusals for recovery retiring instead of dropping them. A transport-build failure after a successful bind SHALL retire the bound generation under fence proof before the construction error returns. Worker shutdown SHALL honor a negative supervised retirement by fail-stop inscription rather than ignoring the verdict.

#### Scenario: Uncertain bind keeps its handle
- **WHEN** binding ends in uncertain cleanup
- **THEN** the host retains the handle so a later retire can still attempt cessation proof, instead of discarding the only recovery path

#### Scenario: Post-bind build failure retires before surfacing
- **WHEN** transport construction fails after the adapter bound
- **THEN** the generation is retired (or fail-stopped with its unswept set) before the typed construction failure reaches the sender
