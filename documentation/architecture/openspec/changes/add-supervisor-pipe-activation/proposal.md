## Why

The re-freeze wave landed the wire vocabulary, profiles/registry configuration, the dispatcher, and a staged (test-only) lifecycle host, but delivery traffic still rides in-process transports: `BoundAdapter` exposes only lifecycle/fence/ping, so no production target can actually send through its adapter. The activation gate from the ratification — exactly one payload/delivery owner per supervised target, flipping deterministically with supervisor-pipe traffic — is the remaining theme work. This change builds that traffic path and flips the switch: supervised targets are served through supervisor-managed adapter instances over the pipe (submit, look, choice, persist), in-process transport startup is suppressed for them, and the shadow-spawn shape Tier-1 executed during review becomes structurally impossible (exclusive build branch, not a runtime check).

## What Changes

- **Supervisor pipe-traffic core** (`src/relay/supervisor/bound/`): `BoundAdapter` gains submit/look operations over the wire with pending-response routing (concurrent ops, bounded triggers: disconnect/fence/watchdog resolve submits `SubmissionUnknown` per the frozen submit-acks contract), split writer/reader locking so executor submit, look-path reads, and choice replies interleave safely, and inbound dispatch for adapter-originated `requestChoice` (to the relay `Chooser` on a dedicated thread) and `persistState` (to the supervisor resume store, reply only after commit-or-refusal).
- **Transports seam + wire transport**: a new `AdapterChannel` trait in `transports::contract` (implemented relay-side over `BoundAdapter`; transports still never import `crate::relay`), and a wire-backed transport in `transports/` implementing `Transport`/`DeliveryWriter`/`OutputView` over that channel: shared delivery-executor loop (declare-before-effect unchanged), member rendering from peeked mailbox entries with negotiated content types, submit-outcome → evidence mapping (`Submitted`/`RefusedBusy` no-effect/`TransportUnavailable`/`SubmissionUnknown`), wire look → `LookSnapshotPayload` (unified kinds, `entry_meta` passthrough), fence/health delegation to the bound generation.
- **Single-owner activation flip** (delivery worker): `build_generation` gains an exclusive branch — a member carrying a launch record builds the lifecycle host + wire transport and never the in-process transport; adapter-less members keep today's paths byte-identical. Replacement retires under fence proof before admit on the same supervisor/store; a negative verdict fail-stops with the unswept set inscribed. The staged host loses its `#[cfg(test)]` staging and its error paths are fixed as part of wiring: uncertain-cleanup handles are retained for recovery retiring (never dropped into the void), transport-build failure after bind retires the generation before returning the error, and shutdown honors a negative retirement instead of ignoring it.
- **Evidence**: live worker-path e2e for tmux/pty adapters (one payload execution, parented by the adapter; look served over the wire; fence-gated replacement), closing supervised-delivery task 5.1 and refreeze activation tasks 3.1–3.3. The pre-activation pin test is replaced by the activation pin (adapter-parented single execution, in-process build absent).

## Capabilities

### New Capabilities

- `supervisor-pipe-activation`: supervisor pipe-traffic operations and their bounded-trigger semantics, the wire transport over the transports seam, the single-owner activation flip in the delivery worker, and staged-host error-path behavior.

### Modified Capabilities

- None in the main spec tree. This change amends the still-unarchived `add-supervised-adapter-delivery` staging requirement (superseded by activation) and carries tasks forward from `refreeze-adapter-wire-v2` §3 (3.1–3.3) and `add-supervised-adapter-delivery` task 5.1. The frozen wire specs (`add-agent-adapter-contract`, as re-frozen) are implemented against, not amended.

## Impact

- Supervisor: traffic core in `bound/` (pending routing, split writer, inbound dispatch), store callback wiring in `owner.rs`; fence/resume/lifecycle semantics unchanged (never-certify posture for may-daemonize kinds preserved — sweep-required configs now actually launch).
- Transports: `AdapterChannel` seam + `TransportImpl::Wire` variant + wire transport executor/look; no-back-edge rule preserved (relay implements the seam).
- Delivery worker: exclusive supervised branch in generation build; staged host becomes production; error paths retain handles and honor negative retirements at shutdown.
- Operators: a profile naming a registration now actually serves traffic through that adapter; adapter-less profiles and legacy coders are byte-identical. No config schema change.
- Out of scope: ACP adapter binary (lane-owned; ACP wire transport rides the same seam when it lands), restart cleanup of prior-lifetime orphaned adapters (documented unimplemented), Q3 argument-key typing (lane contracts), capability negotiation beyond negotiated limits.
