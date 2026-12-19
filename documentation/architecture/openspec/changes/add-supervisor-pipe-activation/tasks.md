## 1. Supervisor pipe-traffic core

- [x] 1.1 Bound traffic core: split writer lock from custody/reader state; pending-response routing (wire id → frame, condvar) admitted by binding + wire id; ops `submit`/`look` bounded by negotiated ack deadlines; disconnect/fence/watchdog resolve pending submits `SubmissionUnknown`, pending looks typed-stale.
- [x] 1.2 Inbound dispatch: `requestChoice` off the read path to a registered handler (bounded pre-handler queue at negotiated in-flight cap; handler threads never block pipe reads); `persistState` to the supervisor store callback, reply only after commit-or-refusal; lifecycle events latched.
- [x] 1.3 Pipe round-trip tests over the real reference adapter: concurrent submit+look, choice raised mid-submit resolving without stalling fence/look traffic, persist commit/supersession, disconnect-mid-submit unknown.

## 2. Transports seam + wire transport

- [x] 2.1 `AdapterChannel` trait in `transports::contract` (submit/look/fence/health/choice-handler registration); relay-side implementation over `BoundAdapter` + store callback. No `crate::relay` import from transports.
- [x] 2.2 Wire transport in `transports/`: `Transport` + `DeliveryWriter` on the shared executor loop (plan renders peeked entries to negotiated-type members; write maps outcomes to evidence incl. `RefusedBusy` no-effect), `OutputView` look mapping (unified kinds, `entry_meta` passthrough, honest freshness), `GenerationFence` delegation, health via reachability latch. `TransportImpl::Wire` variant.
- [x] 2.3 Wire-transport unit tests with a fake channel: declare-before-effect ordering, evidence mapping per outcome, look mapping incl. synthetic-stale, content-type refusal when undeclared.

## 3. Activation flip + host error paths

- [x] 3.1 Worker flip: exclusive supervised branch in `build_generation` (host + wire transport; no in-process build for launch-record members; adapter-less paths untouched). Remove `#[cfg(test)]` staging from `SupervisedHost` machinery; reinstate retire/admit threading from the staged host.
- [x] 3.2 Host error paths: uncertain-cleanup handle retention for recovery retire; post-bind transport-build failure retires the generation before returning the typed error; shutdown honors negative retirement (fail-stop + unswept inscription).
- [x] 3.3 Inversion of the pre-activation pin: activated supervised member builds wire transport only (in-process builder absent), adapter parentage proven by counting executable.

## 4. End-to-end activation evidence (closes prior tasks)

- [x] 4.1 Live worker-path e2e (supervised-delivery task 5.1): tmux and pty adapters through the public send path — one adapter-parented execution per send, look served over the wire, fence-gated replacement, negative-verdict fail-stop inscription. ACP path rides its lane binary when it lands.
- [x] 4.2 Sweep-flag composition pin re-verified on the production path (`payload_sweep_required=true` survives dispatcher composition for both terminal kinds — may-daemonize fences downgrade, never certify; proven by dispatcher composition tests plus the activation pin's negative-verdict retire).
- [x] 4.3 Cross-checks: refreeze §3 activation items (3.1 flip, 3.2 cross-binary conformance incl. skew/refusals already matrix-green, 3.3 merge-checklist evidence) dispositioned in this change's tasks.

## 5. Validation + routing

- [ ] 5.1 `openspec validate --all --strict` green; full nextest green (default + pty feature focused); clippy/fmt/Darwin test-compile clean.
- [ ] 5.2 Repacket to Tier-1; merge request only after operator pre-review of this proposal and Tier-1 clearance.
