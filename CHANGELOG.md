# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Live tmux and pty wire adapters:** `agentmux-adapter-tmux` and
  `agentmux-adapter-pty` speak the frozen agent-adapter wire against
  real terminal transports — one privately-owned tmux server or
  portable-pty child per adapter instance, paste/master-write submit
  with the terminator evidence rule, capture-pane/terminal-snapshot
  look, no choice raising (generic profile). The reference
  `agentmux-adapter` stays on as the deterministic conformance
  oracle.

## [0.11.0] - 2026-12-20

### Added

- **Isolated executable agent-adapter processes:** the supervisor runs
  adapter executables over a frozen, versioned wire contract —
  spawn/supervision lifecycle, handshake and capabilities negotiation,
  delivery acknowledgments, out-of-band fencing, and typed launch/wire
  failures. Ships with the wire's first implementation: the
  deterministic reference adapter (`agentmux-adapter`) with scripted
  fixtures and a conformance suite. Per-transport adapter executables
  (`agentmux-adapter-acp`, `agentmux-adapter-pty`, and
  `agentmux-adapter-tmux`) run as supervised standalone processes over
  the same wire. Adapters are hosted under a supervision model whose
  fencing never certifies cessation it cannot prove (payload sweeps are
  cleanup evidence), and delivery activates per target with exactly one
  owner — adapter or in-process. The wire was re-frozen pre-release: one
  closed entry-kind vocabulary and no profile tag — containment derives
  from trusted launch policy. Operators configure adapters through
  execution profiles (`profiles/<id>.toml`) and a trusted adapter
  registry (`adapters.toml`).
- **Runtime Configuration picker:** color schemes and keybinding
  presets selectable at runtime with Apply / Apply-and-Remember /
  Reset-to-configured, selection precedence (session over remembered
  over configured over built-in) shown with provenance. The `theme` key
  is renamed `color-scheme`; curated schemes use opaque RGB quantized
  per terminal depth, and the default rendering remains byte-identical
  to previous versions.
- **Embeddable runtime public dispatch surface:** public relay handlers
  for `send`, `look`, `raww`, and `list` with verified principal context
  and fused multi-target semantics, over a sealed runtime-owned dispatch
  wiring. Compile-time gated and non-operative until the managed-
  publication cutover opens.
- **Managed configuration publication contract (R1):** the normative
  contract for when external configuration edits become effective — at
  successful serialized runtime publication with generation validation,
  never at file write and never at last read. Proposal-level in this
  release; implementation follows.
- **TUI themes v1:** named semantic color roles with built-in themes
  selected in `ui.toml`; the default theme renders identically to
  previous versions. Color resolution is capability-aware (named ANSI
  only).
- **Transient one-shot CLI connections:** CLI commands may opt into a
  transient connection mode that skips the identity claim — fixing
  TUI/CLI coexistence on one identity — with per-request credential
  re-verification, a single-request bound, and bounded idle reaping
  (decision record 0006).
- **SEP-2575 stateless-discovery support:** the MCP server answers
  `server/discover` with versions, capabilities, and instructions,
  both before and after the `initialize` handshake, via the rmcp 3.11
  upgrade (rmcp and rmcp-macros pinned to exactly 3.11.0). Clients
  that probe discovery first no longer see the session terminate.

### Fixed

- **Pty delivery honesty:** unterminated Pty writes now report
  `SubmissionUnknown` instead of `Delivered`; the transport no longer
  claims receipt it cannot prove. Test harnesses arm read timeouts once
  at connect so an arming failure can never stand in for receipt
  evidence.
- **TUI/CLI identity-claim wedge:** a live TUI session no longer makes
  same-identity CLI one-shot commands time out; the conflict error now
  names the identity holding the claim.
- **macOS CI stability:** the adapter pipe/stdio assertion family now
  derives ordering expectations from the contract, and the saturation
  drain test bounds its wait for slow runners — the timing-fragile class
  that made macOS runs unreliable is retired.
- **Assorted correctness:** SIGPIPE termination on early stdout close,
  pty eager-startup races, oversize-input discard, and cross-lane
  emission assertions fixed family-wide.

### Security

- **Agent CLI attribution:** agent sessions must use the MCP tools for
  messaging, never the CLI; the CLI's default-identity fallback could
  silently attribute agent messages to the operator (fleet incident
  2026-11-29). Doctrine recorded; a credential-isolation design
  (password-protected token cache) is tracked for a follow-on release.

## [0.10.5] - 2026-10-10

### Fixed

- **Session ownership marking uses immutable session ID:** `create_member_once`
  now captures the tmux session ID at creation (`new-session -P -F
  '#{session_id}'`) and marks ownership against that ID, preventing wrong-session
  marking when a same-prefix sibling exists and recording failure when the created
  session disappears before marking.
- **Test scratch space:** use `/tmp/scratch` for test socket paths, created on
  CI runners. `/tmp` is not writable in the Cistella container; macOS `TMPDIR`
  is too long for tmux socket paths.

## [0.10.4] - 2026-09-23

### Fixed

- **Relay misdelivery under tmux session-name ambiguity:** when a target
  tmux session was temporarily unavailable, `tmux -t <name>` silently
  fell back to a foreign window with the same name (typically the most
  recently active one), causing messages to be delivered to the wrong
  session while relay logs showed the correct target. This was exposed
  by Cistella containerization, which introduced naming collisions
  (Cargo-installed wrappers produced window name `cistella`; local
  developer builds produced `target/debug/cistella`). Fix fails closed
  by verifying the resolved session identity against the requested
  target, converting silent misdelivery into loud non-delivery.

## [0.10.3] - 2026-09-19

### Added

- **`{{bundle-name}}` coder-template variable:** the canonical bundle id
  from the bundle filename, validated against the shell-safe grammar at
  load and substituted raw in any template context — including composed
  words adjacent to `{{session-directory}}`.

## [0.10.2] - 2026-09-16

### Added

- **Composed `{{session-directory}}` templates:** the directory token may
  now compose inside a larger unquoted word with shell-literal-safe
  affixes (ASCII letters/digits plus `-_.:/=,+@%`) and adjacent
  grammar-safe variables, so `--dir={{session-directory}}` and
  `--mount {{project-name}}:{{session-directory}}` resolve with the
  composed word arriving as one argument on both transports.
  Quote/escape adjacency, unsafe affixes, shell-assignment-shaped words,
  and adjacency to the unconstrained `{{coder-session-id}}` fail load.
- **`{{project-name}}` interpolation:** sessions accept an explicit
  `project-name` override and bundles/sessions accept a
  `project-name-from` rule (`session-directory-basename` |
  `bundle-name`). Precedence is override, then session rule, then bundle
  rule, then the directory basename. Names admit ASCII alphanumerics
  plus `-`, `_`, `.` (excluding `.`/`..`) with no length cap, so dotted
  and long bundle ids resolve as-is; derived values validate only when
  the chosen template uses the variable.

### Fixed

- **`list --as-session` with `@GLOBAL` suffix:** an explicit canonical
  `--as-session user@GLOBAL` now resolves the requester namespace for
  `list` without requiring a `ui.toml` default-bundle. Bare selectors
  still require associated/default bundle context.

## [0.10.1] - 2026-09-12

### Fixed

- **Packaged binding configuration:** shipped binding TOML presets moved to
  `data/configuration/bindings/` with recursive Cargo package inclusion.
  CI now verifies `cargo package` succeeds.

## [0.10.0] - 2026-09-12

### Added

- **Pull-model mailboxes:** each target now owns an in-memory mailbox for
  undelivered entries. A target that is busy or not ready retains its entries
  until its transport can deliver them, while unreachable targets resolve
  through the configured dwell policy.
- **Configurable TUI bindings:** `ui.toml` can select a built-in binding preset
  and override or unbind named actions by context. The TUI help overlay and
  pane hints use the same effective binding table.
- **`agentmux link peer` (CLI) / `link` (MCP):** safe cross-relay
  credential provisioning. One-way mode registers, mints, and installs
  a single direction; `--paired` verifies cross-matched
  alias/`connect-as` names and cross-installs both directions with two
  mints, two installs, and zero drops; `--upgrade` rotates in place
  with no registration step. Raw PSKs are never printed, logged, or
  copied by hand — only hashes sit in the principal store, raw bytes
  rest `0600` under `<state-root>/peers/`. Uncertain issuance or
  registration reports `link_issuance_unknown` /
  `link_registration_unknown` for explicit recovery instead of blind
  retry. See `documentation/usage/reciprocal-relay-setup.md`.
- **`agentmux change scope` (CLI) / `change.scope` (MCP):** replace a
  peer relay principal's ingress scope in place without rotating its
  credential, gated on the new `change.scope=all` control (rotation
  rights confer none of it).
- **Coder command interpolation:** `{{bundle-session-id}}` and
  `{{session-directory}}` (rendered as a single shell-quoted
  standalone word) join the standardized double-brace vocabulary
  alongside the migrated `{{coder-session-id}}`.
- **Multi-namespace peer grants:** ingress scopes use the namespace
  grammar — `'*'` for every addressable namespace (including `GLOBAL`
  and future addressable types, never `RELAY`/`EXTERNAL`),
  comma-separated namespace sets, or absent for no rights.

### Changed

- **BREAKING: coder templates use double-brace syntax only.**
  `{coder-session-id}` is rejected as an unknown placeholder; update
  templates to `{{coder-session-id}}`. Unknown placeholders of either
  brace shape fail configuration load.
- **BREAKING: exact-principal peer grants removed.** A stored peer
  scope outside the namespace grammar fails store loading rather than
  acquiring fallback rights. Reprovision affected peers with
  `new peer` / `change scope`; there is no conversion path.
- Pinned Rust toolchain to 1.98.0 (`rust-toolchain.toml`; CI and
  pre-commit hooks run the identical compiler).

### Fixed

- State-root symlink confinement for credential writes: symlinked
  ancestors abort with `validation_invalid_credential_path` instead of
  traversing attacker-influenced paths.
- macOS `mode_t` widths in confined directory creation (`mkdirat` /
  `openat`).

## [0.9.0] - 2026-08-26

### Added

- **Inter-relay communication (headline 0.9.0 feature):** peers via
  `relay.toml` `[[peers]]` (`alias` / `address` / `connect-as`), PSK
  credential administration (`agentmux new peer` / `change psk` /
  `drop peer` with `--output` / `--write-config` and `--scope`),
  cross-relay `send` via `session@bundle!peer` bang-path, relay-wide
  discovery (`list relays` / `discover`), and sender attribution
  (`on_behalf_of` on delivered envelopes and responses). Attribution
  follows connection admission — present whether the origin's
  connection was credential-verified or accepted as a socket-trust
  claim — with `require-session-credentials` the single setting that
  decides which. The current peer credential is presented on every
  redial; unmatched ingress scopes are recorded rather than silently
  ignored.

- **`agentmux drop peer` / `drop` (CLI and MCP):** deletes a principal
  from the relay-wide credential store; self-drop is rejected ahead of
  authorization, and dropping a principal revokes every session bound
  to it.

- **Layered configuration roots:** repeatable `--configuration-directory`
  (first wins, per-file; `bundles/` unions by identifier) and
  `AGENTMUX_CONFIGURATION_DIRECTORY` (`:`-separated, same order).
  `overlay/` convention removed. The relay stamps
  `AGENTMUX_STATE_DIRECTORY` (authoritative) and
  `AGENTMUX_CONFIGURATION_DIRECTORY` at spawn, normalized to absolute
  paths; `agentmux check configuration` reports which file won each
  lookup.

- **State root unification:** single resolution tier
  (`--state-directory` / `AGENTMUX_STATE_DIRECTORY` / `XDG_STATE_HOME` /
  `~/.local/state/agentmux`) in every build profile. Repository-local
  debug state removed; one state root is one relay. Inscriptions follow
  the state root unless `--inscriptions-directory` overrides.

- **Pty transport stub:** `libghostty-vt`-backed Pty transport behind
  `Cargo.toml` feature `pty` (default build does not require it), wired
  throughout `src/pty/`. Graduation deferred past 0.9.0; known gaps
  remain. See `src/pty/README.md`.

- **Operations:** `agentmux up` / `agentmux down` now exit non-zero when
  any bundle transition failed.

### Changed

- **Delivery is now a relay-owned queue.** Per-coder prime / readiness /
  wedge timers are retired; a reachable but not-ready target waits
  indefinitely. What is bounded is the queue: per-target and relay-global
  admission quotas in `relay.toml` `[delivery]`, plus a separate
  `unreachable-dwell-ms` that resolves a continuously unreachable target
  as `not_submitted`. `submission-timeout-ms` is not yet enforced and is
  documented as such.

- **Startup health is grounded in readiness.** Bundle health
  (`healthy` / `degraded` / `down`) derives from whether each session's
  target is ready, not from recorded failures. One session failing does
  not fail the whole bundle bring-up.

- **Bundle watching is reliable on macOS:** the watcher now sweeps on
  both file notifications and a recurring interval, so a coalesced
  `[Create, Remove]` FSEvent no longer leaves a deleted bundle running.
  Graceful `SIGTERM`/`SIGINT` drains delivery workers and reaps ACP
  children before the process exits.

### Fixed

- Relay no longer loses the frame a shut-down socket still holds
  (macOS `EINVAL` on `SO_RCVTIMEO` arming).
- Reloading a bundle no longer inherits the prior generation's delivery
  worker — workers are stopped before tmux teardown.
- `relay.toml` peer and configuration-layer validation now reports the
  offending file and reason instead of `internal_unexpected_failure`.
- Cross-relay envelope `From` no longer misattributes the sender to the
  connecting relay's own identity, previously doubled `@RELAY@RELAY`.
- A relay stream client — an outbound peer connection or an ordinary
  session — revoked while otherwise idle no longer wedges permanently.
  The revoking side writes its typed error frame before closing, which
  left a socket that was simultaneously dead and readable; only a read
  failure evicted the cached connection, so the request write that
  followed a revocation failed forever and never redialed. Both the
  write and the read now share one eviction decision, and a held
  connection is also classified dead on `POLLHUP` even with buffered
  bytes still unread.
- A principal rotating its own PSK no longer loses the rotated
  credential to its own revocation sweep.
- The starter `operator` policy preset grants `drop.peer`, matching the
  `new.peer` / `change.psk` grants already present.

## [0.8.0] - 2026-06-27

### Changed

- `raww` is now asynchronous, appears in TUI pending-delivery tracking,
  and its authorization default is tightened to `none` (explicit grant
  required).
- `bundle_name` removed from MCP inscription keys and responses; use
  canonical principal ids (`session@namespace`).
- Permission surface renamed from `grant` to `choose` / `choices`; the
  standalone `grant` MCP tool is retired (use the integrated choices
  surface).
- Policy scopes simplified to `home` and `all` (`policies.toml` is now
  authoritative for the full ladder; per-control caps removed).
- Policy validation and bundle startup failures are now surfaced in
  operator output.

### Fixed

- Reconnecting under an existing identity no longer exhausts the retry
  window when the previous owner is dead — the dead writer is evicted
  immediately and the error is `relay_timeout`.
- Relay readiness now requires `relay.ready` (signal handlers installed
  and accept loop running), not just socket existence.
- A bundle held by `down` (or `autostart = false`) stays held across
  file edits until an explicit `up`.

## [0.7.0] - 2026-06-10

### Added

- Relay peers with signed credentials: expired credentials rejected at
  Hello; live sessions disconnected on rotation/revocation; `new peer`
  / `change psk` via relay and MCP.
- Cross-bundle `send` / `look` / `raww` with uniform `home` / `all`
  authorization; `@GLOBAL` senders can address `session@bundle`
  targets; `authenticated_identity` on delivered envelopes.
- TUI: bundle switcher (F5), recipient persistence, unified
  Interaction-mode entry, `@GLOBAL` operator without a default bundle,
  per-session ready/hosted indicators, keybinding hints.
- MCP: `list` now takes a namespace selector and renames sessions to
  `principals`; `@GLOBAL` appears in listings; `updown` lifecycle tool;
  automatic relay reconnect; `look` windowing with `tail-N` + `offset`.
- Live bundle file watching: edits to `bundles/*.toml` reload without
  restarting the relay.

### Fixed

- Relay now exits cleanly on `SIGTERM` within a bounded grace period
  (watchdog guarantees exit even if the runtime is starved).

## [0.6.0] - 2026-05-26

### Changed

- One relay socket at `<state_root>/relay.sock` for all bundles; unknown
  bundles receive `validation_unknown_bundle`.
- Bundle lifecycle (`up` / `down`) now requires the `updown` policy
  control (`operator` preset grants `home`; `default` denies).
- `agentmux chat` renamed to `agentmux send` (wire protocol, CLI, MCP,
  and inscriptions).

### Added

- `users.toml` accepts bare ids (e.g. `user` → `user@GLOBAL`).

## [0.5.0] - 2026-05-19

### Changed

- All `send` delivery is now async-only (sync delivery mode removed;
  TUI and MCP updated).

### Fixed

- Reconnecting with the same identity now reclaims a dead owner
  immediately instead of waiting out the retry window (`relay_timeout`).

## [0.4.0] - 2026-05-16

### Added

- TUI Communication / Interaction two-mode surface.
- MCP `grant` tool for approving ACP permission requests.

### Changed

- More concurrent relay connections handled without pool exhaustion
  (larger worker pool; `AGENTMUX_RELAY_CONNECTION_WORKERS` still
  overrides).

## [0.3.0] - 2026-05-15

### Added

- Bracketed paste for tmux injection (preserves bracketed paste mode in
  the target pane).
- ACP workers auto-respawn after transport failures (1 s → 30 s backoff).
- Look overlay with full-screen permission panel.
- `raww` for raw input to coder sessions (CLI, TUI, MCP).
- Separate `opencode` (Tmux) and `opencode-acp` coder definitions.

### Changed

- Lower TUI CPU when idle.

## [0.2.0] - 2026-04-21

### Added

- Initial `agentmux` relay, TUI workbench, relay CLI (`list` / `look` /
  `raww` / `send` / `tui`), MCP bridge, tmux / ACP transports, and
  multi-worktree association.

[Unreleased]: https://github.com/emcd/agentmux/compare/v0.11.0...HEAD
[0.11.0]: https://github.com/emcd/agentmux/compare/v0.10.5...v0.11.0
[0.10.0]: https://github.com/emcd/agentmux/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/emcd/agentmux/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/emcd/agentmux/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/emcd/agentmux/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/emcd/agentmux/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/emcd/agentmux/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/emcd/agentmux/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/emcd/agentmux/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/emcd/agentmux/releases/tag/v0.2.0
