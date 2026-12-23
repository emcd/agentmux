## Why

Execution profiles were defined to mirror coder entries transport-for-transport: each profile carried exactly one `[tmux]`/`[acp]`/`[pty]` subtable, the relay composed adapter argv through per-kind builders, and profile `[arguments]` were passed to the adapter verbatim — so a template-bearing command (the standard `{{session-directory}}`/`{{project-name}}` forms coders expand at spawn) reached the pane literal and died there. The schema also hardcodes adapter dialects into relay configuration parsing, so a third-party adapter cannot work without relay-side knowledge. Operator directive (2026-12-22, todos/backend/16 + addendum; Advisor consultation 2026-12-23): profiles must have functional parity with coders through one generic mechanism, with zero adapter-specific knowledge in relay-side parsing. This change corrects the schema, renders templates once per member at resolution, makes the supervised target generic, and lands the issues/relay/105 startup-visibility track (per-member disposition inscriptions, inventory reconciliation, opt-in journal mirror). coders.toml retirement is a separate later change (todos/backend/17), sequenced after profiles are proven.

## What Changes

- **Corrected profile schema (breaking)**: `profiles/<id>.toml` at format-version 2 is exactly an adapter registration name, a generic `[arguments]` table validated against the registration's declared keys, and `[[environment]]` layers. Retired transport subtables refuse at load with a migration message; there is no dual parser. A profile must name a registration.
- **Registration contracts**: in addition to declared/required argument keys, a registration declares a required generic `payload-format` (`mail` | `paste-text`), payload-sweep policy (absent fails closed to may-daemonize), per-key template kinds (`scalar` | `command` | `literal`, default literal), generic fresh/resume conditional bindings, and optional arguments for unresolved native-session rendering.
- **Render once per member**: a per-member compiled launch record renders effective arguments at bundle resolution with the coder path's session context — conditional sources select before expansion, scalar values substitute raw within one argv value, command values keep the existing placement/quoting grammar, literal values stay opaque, single pass with member/key-attributed refusals. Launch consumes resolved pairs verbatim.
- **Generic adapter target**: profile members carry a first-class generic adapter target orthogonal to legacy kind variants; list reports transport `adapter` with the registration identity. Every adapter election installs the bounded pending queue. Adapter argv is arguments-only (no kind builders, no last-wins overrides). Payload environment reaches the payload on the reserved `AGENTMUX_PAYLOAD_ENV_JSON` channel, consumed and stripped by shipped adapters; the wire writer frames mail by the registration payload-format contract.
- **Startup visibility (issues/relay/105)**: every attempted member leaves one durable `relay.startup.member` disposition inscription (elected/adopted/ready/failed/blocked/aborted with typed cause); each pass closes with a `relay.startup.inventory` reconciling counts against the configured membership (mismatch inscribed loudly); `--journal-sink` mirrors startup-family inscriptions to the native journal with bounded, reported failure. Inscriptions stay authoritative.

## Capabilities

### New Capabilities

- `profile-schema`: the corrected execution-profile schema, registration contracts, once-per-member argument rendering, the generic adapter target surface, payload-environment channel, startup disposition inscriptions with inventory reconciliation, and the opt-in journal mirror.

### Modified Capabilities

- None in the main spec tree. The still-unarchived `add-supervised-adapter-delivery` staging requirement (profile/registry configuration, superseded in part by activation) is amended by this change's breaking schema correction; coders.toml/coder= remain the isolated legacy route until the separate retirement change.

## Impact

- Configuration: profiles.rs/raw.rs/loaders/targets — schema v2, registration contract validation, per-member compilation; coders.toml loading isolated and untouched in behavior.
- Launch: `build_supervisor_config` emits compiled pairs only; relay-side kind builders removed; shipped adapters consume the payload-env channel (tmux `-e`, pty child env, ACP agent env) and strip it.
- Transports/relay: generic adapter session type (+ list transport `adapter` with registration identity — additive public surface); wire framing by payload-format contract; bounded queue for every adapter election.
- Operators: profile files and `adapters.toml` entries must migrate (format-version 2, payload-format declaration, arguments replacing subtables). R&D profile conversion is staged with the matching binary; rollback is the previous binary plus previous config pair.
- Out of scope: coders.toml retirement (todos/backend/17, after profiles are proven in production shape), the systemd run-context suppression root cause in issues/relay/105 (remains open; this change makes its outcomes observable when it recurs), ACP lane qualification gates.
