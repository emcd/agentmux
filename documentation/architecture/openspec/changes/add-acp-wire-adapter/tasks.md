## 1. Scope record

- [x] 1.1 Proposal, design (with QA stub ruling D6 recorded), specs, tasks for `add-acp-wire-adapter`.
- [x] 1.2 Real-supervisor receipt: `live_acp_binds_and_retires_through_real_supervisor` (production launch_and_bind + Positive retire against the stub agent) and `live_acp_missing_agent_refuses_bind` (pre-hello Lost) in tests/integration/adapter_live_acp.rs. Typed-code carriage across bind remains the named Backend follow-on (spec bootstrap requirement).

## 2. Decouple

- [x] 2.1 Add src/adapter_acp/ (agent, bootstrap, replay_buf, resolve, turn, backend).
- [x] 2.2 Adapter-owned resolver types in resolve.rs (wire outcome parsing) + backend choice_resolved callback.
- [x] 2.3 Boundary lint extended (adapter_acp tree); taxonomy mapping tests in adapter_acp_resolve.

## 3. Binary and handshake

- [x] 3.1 agentmux-adapter-acp [[bin]] mirroring the tmux live-adapter supervision pattern.
- [x] 3.2 Tag-free v2 handshake via the shared wire engine; latency default 120000 declared.
- [x] 3.3 Ordered ACP bootstrap in bootstrap.rs with frozen failure taxonomy.

## 4. Submit path

- [x] 4.1 TurnGate single-flight in turn.rs + backend classification.
- [x] 4.2 Framed write + trichotomy mapping (turn.rs SubmitReply -> OutcomeLiteral).
- [x] 4.3 Completion classified as health only; no replay (engine terminalizes once).

## 5. Choice reverse-RPC

- [x] 5.1 Permission pump -> ChoiceRequestSpec -> engine requestChoice raise.
- [x] 5.2 Record-before-respond via engine resolver + choice_resolved callback answering the agent.
- [x] 5.3 Dual-cancel: agent disconnect kills turn (backend disconnected state); stale replies engine-discarded.

## 6. Look and persist

- [x] 6.1 Replay-buffer snapshots, unified kinds, engine prime-wait over SnapshotPoll.
- [x] 6.2 Engine per-turn persist markers; configured-id resume (store hydration = follow-on, design D8).

## 7. Lifecycle and fence

- [x] 7.1 Ping/liveness + lifecycle via shared engine.
- [x] 7.2 Fence-hint per-type terminalization via shared engine; backend teardown kills agent child.

## 8. Conformance adaptation (joint with QA Partner)

- [x] 8.1 ACP suite registered in the binary x transcript matrix; stub agent + six fixtures.
- [x] 8.2 Matrix green against agentmux-adapter-acp; real-agent smoke remains non-gating per QA ruling (d).
- [x] 8.3 Falsification mutants run against the gate (see merge packet receipts).

## 9. Validation

- [x] 9.1 fmt/clippy/nextest/openspec validate in the pre-commit gate.
- [ ] 9.2 Tier-1 review packets per implementation rules.
