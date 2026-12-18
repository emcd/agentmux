## 1. Wire amendments (repacket wave, after ratification)

- [x] 1.1 Amend `add-agent-adapter-contract` specs: wire-schema (remove `adapter_profile`, tag-present refusal, unified kind vocabulary, entry_meta contract), choice-rpc (correlation-only routing, native id adapter-local), look-poll (one kind vocabulary, honesty rule), lifecycle-handshake (neutral events only), supervision (launch identity from registration).
- [x] 1.2 Sweep `add-supervised-adapter-delivery` proposal/design/spec/tasks for the same claims (profile tag, `[coders.<id>.adapter]` schema) and supersede with profiles/registry shape.
- [x] 1.3 Supervisor: retire `AdapterProfile` pinning and the `--profile` launch flag; hello validation drops profile (unknown field refuses); executable identity from registration only.
- [x] 1.4 Reference adapter + conformance matrix: emit unified kinds, refuse tag-carrying hellos in fixtures, skew/refusal matrix green.

## 2. Profiles and registry configuration

- [x] 2.1 Loader: `profiles/<id>.toml` (filename stem = id) + `adapters.toml` registry (absolute xor builtin sibling resolution, no PATH fallback, uniform shipped-name shadowing policy, protocol-major + argument-key declarations).
- [x] 2.2 Preflight resolution member -> profile -> registration into one immutable launch record; typed refusals naming missing names/paths, wrong-slot pairings, and reserved-key overrides; registry/profile inputs in managed-publication inventory.
- [x] 2.3 Legacy normalization: `coders.toml`/`member.coder` -> adapter-less profiles (byte-identical drivers); dual-definition rejection; migration tests.

## 3. Activation gate (with pipe-traffic follow-on)

- [ ] 3.1 Single-owner flip: supervised targets suppress in-process transport startup deterministically at activation; hosting reconciles on launch-identity change, never mutates a live binding.
- [ ] 3.2 Cross-binary conformance: ACP/Pty/Tmux adapter binaries against re-frozen wire (ACP lifecycle contained, unified kinds, choice correlation, skew/refusals).
- [ ] 3.3 Merge checklist evidence: fence paths green, migration coverage, activation exclusivity test (no shadow spawn).

## 4. Validation + routing

- [ ] 4.1 `openspec validate --all --strict` green; full nextest green on the repacketed stack.
- [ ] 4.2 Repacket to Tier-1 (wire-touching), then Tier-2 per mandate; merge request only after operator ratification of this re-freeze.
