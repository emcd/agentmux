## 1. Contract freeze (completion gate — all required before approval)

- [x] 1.1 Tier-1 re-review of the Tier-2 rework — Reviewer General. (Reconciled 2026-12-07: freeze commit 7e31e744 records Tier-1/Tier-2 ratification at da524872; coordinator attests historical completion.)
- [x] 1.2 Tier-2 sign-off — Advisor. (Reconciled 2026-12-07: same ratification record as 1.1; coordinator attests historical completion.)
- [x] 1.3 Backend completes the supervision interface slice (outer look bound, fence mechanism, version/skew policy, submit payloads, event schema, ownership model). (Reconciled 2026-12-09: all six interface items present in the frozen specs — outer look deadline with hung-adapter scenario in adapter-supervision; fencing; version-skew negotiation in adapter-wire-schema; packing membership for submit payloads; lifecycleEvent schema; binding-triple ownership model. Coordinator attests historical completion alongside 1.4's ratification record.)
- [x] 1.4 Joint freeze deliverables (ACP + Backend, ALL required before approval): `epoch` removed from all routed messages with rationale recorded (per D2 — design D2 + wire-schema binding); single-target scope decided (adapter-supervision scope requirement); supervisor-owned resume store with persist/hydrate interface and explicit import decided (cessation-before-replacement + identity/custody requirements); version/framing/limits negotiated (wire-schema negotiation table); packing payload schema with membership validation (packing schema requirement); event schema (lifecycle event envelope); bounded per-attempt submission resolution when the adapter stays connected but withholds ack (watchdog policy with declaration fields); normative backpressure bounds with control cap (framing/queue requirement); chosen human-choice wait policy. Unknown/no-ack text is always read with its bounded-trigger requirement, never as immediate timeout-less classification. (Reconciled 2026-12-07: all eight deliverables present in the frozen specs; coordinator attests historical completion.)

Approval as a frozen wire contract requires 1.1–1.4 ALL complete. Backend *implementation* against the frozen contract is deferred work, not a freeze gate — but the interface slice (1.3) and the joint freeze (1.4) are prerequisites for calling this a frozen contract.

## 2. Backend implementation (deferred, not a freeze gate)

- [x] 2.1 Backend implements the supervisor slice against the frozen contract. Owned by the Backend lane; implementation follows the freeze, it does not gate it. (Closed 2026-12-09 by merge 408709d4 — supervisor lifecycle and bind landed with Tier-1 CLEAR 104a27a7 and Tier-2 final CLEAR 5e55ae9d. Supervisor-pipe traffic completion remains a named follow-on per the packet scoping call.)

## 3. Deferred follow-on (explicitly NOT part of this change's completion)

- [x] 3.1 Deterministic reference adapter implementing the frozen wire. (Reconciled 2026-12-07: `src/adapter/` + `agentmux-adapter` binary + fixture/transcript conformance corpus in `tests/unit/adapter_*` and `tests/fixtures/adapter/`; coordinator attests historical completion.)
- [ ] 3.2 Conformance suite with QA Partner (each spec scenario is a test case, including negative auth cases and disconnect-after-write cases).
- [ ] 3.3 Streaming look attached additively to the frozen poll schema.

## 4. Explicit non-tasks

- [ ] 4.1 No in-process transport behavior changes in this change.
- [ ] 4.2 No SDK adoption (`todos/acp/29` stays deferred behind the wire boundary).
