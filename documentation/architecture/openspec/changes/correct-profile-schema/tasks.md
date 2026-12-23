## 1. Corrected profile schema + render-once

- [x] 1.1 Registration contracts: required payload-format, sweep policy (fail-closed default), template kinds, conditional bindings, optional arguments; validated at registry load.
- [x] 1.2 Breaking profile schema v2: adapter required, generic [arguments] only, retired-subtable and version refusals with migration messages; coders.toml isolated as legacy route.
- [x] 1.3 Per-member compiled launch records at bundle resolution (conditional selection before expansion; scalar/command/literal kinds; single pass; attributed refusals).
- [x] 1.4 Generic adapter target + arguments-only launch (kind builders removed, no last-wins); wire framing by payload-format contract; bounded queue for every adapter election; payload-env channel consumed/stripped by shipped adapters.
- [x] 1.5 Acceptance pins: per-member fresh/resume expansion with literal passthrough + launch-argv assertion (bypass-render mutant falsified), payload-env delivery into a live pane, full supervised suite restaged.

## 2. Startup visibility (issues/relay/105)

- [x] 2.1 Per-member disposition inscriptions (elected/adopted/ready/failed/blocked/aborted with typed cause), including tmux creation failures.
- [x] 2.2 Inventory reconciliation per pass with loud mismatch inscription.
- [x] 2.3 Opt-in `--journal-sink` native journal mirror with bounded, once-reported failure; absent-sink degradation pin.

## 3. Docs, specs, and staging

- [x] 3.1 Configuration README and this change's specs updated alongside the code.
- [ ] 3.2 R&D profile files rewritten to the corrected schema and staged with the matching binary + rollback pair (operator-side staging; proof rides the same binary).
- [ ] 3.3 Real startup/delivery/restart proof on R&D relays with corrected profiles before the coders retirement change (todos/backend/17).

## 4. Validation + routing

- [x] 4.1 `openspec validate --all --strict` green at packet time; full nextest green (default + pty feature); clippy/fmt/Darwin test-compile clean.
- [x] 4.2 Tier-1 packet; merge request only after Tier-1 clearance. No activation/qualification claim.
