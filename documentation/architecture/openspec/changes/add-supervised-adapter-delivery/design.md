# Design: supervised adapter delivery

## Context

Delivery builds one `TransportImpl` per target from `TargetConfiguration` and
each transport spawns its coder child in-process (ACP: `command` from
`[coders.<id>.acp]`; Pty/tmux: `initial_command`). The supervisor implements
the full adapter lifecycle — spawn, versioned bind, out-of-band fence,
retire/admit, resume store — with zero production constructors; only tests
build `AdapterSupervisorConfig` today. The frozen wire contract
(`add-agent-adapter-contract`) fixes the adapter side; this change fixes the
relay side: operator-named executables, supervisor-routed delivery.

Stakeholders: operators (config authors), Transports lane (adapter
construction), smoke rail (release gate). Direction (operator-ratified
2026-12-18 with the wire re-freeze, `refreeze-adapter-wire-v2`):
profiles/ + adapters.toml registry model, load-time fail-fast preflight,
pure opt-in cutover per profile, Transports owns `build_supervisor_config`
with an ACP vs Pty+tmux split. The earlier Option A `[coders.<id>.adapter]`
schema is superseded and never merges.

## Goals / Non-Goals

Goals: (1) an operator can name, per execution profile, a trusted
adapter registration; (2) supervised targets are staged for
supervisor-managed generations at activation (fence-gated
replacement, resume continuity) with registry/preflight and the
dispatcher ready beforehand and no adapter launched on the worker
path until then; (3) launch and wire
failures surface to senders as typed outcomes, never silent drops; (4) the
in-process driver path is byte-for-byte unchanged for adapter-less
profiles, legacy coders included.

Non-goals: supervisor-pipe traffic (submit/look/choice/persist over the
supervisor pipe — named follow-on); the activation flip to exactly one
payload/delivery owner (gated with that follow-on); dropping in-process
drivers (follows the rail); building any adapter binary (lane proposals);
naming particular adapter executables in specs.

## Decisions

**D1 — Schema: `profiles/<id>.toml` + `adapters.toml` registry
(supersedes Option A).** The profile file carries the transport subtable
and harness argv templates exactly as a `[[coders]]` entry does, plus an
optional `adapter` registration name and namespaced `[arguments]`. The
registry holds availability only: absolute executable xor builtin shipped
sibling (install-dir discovery, never PATH), protocol-major, declared
argument keys. Rejected (Option A): inline executable+profile per coder
— it tangled process identity into the coder entry with no trust split
and carried the retired wire-profile tag into operator config.

**D2 — The registration pairing is orthogonal to the transport rule, not
a second selector.** The exactly-one-of-tmux/acp/pty validator is
untouched: the profile's transport subtable selects the *transport*;
the named registration names the *process* the supervisor launches.
Wrong-slot pairings (transport vs registration role) refuse at
preflight; no transport is ever inferred independently of the
profile/registration pairing.

**D3 — Load-time preflight with typed refusals naming the offender.**
Matches `deny_unknown_fields` strictness and alpha fail-fast defaults.
Preflight resolves the whole chain (member → profile → registration)
into one immutable launch record: unknown registration, unknown or
reserved argument keys, missing required declared keys, protocol-major
skew, dual definitions, and missing/non-executable resolved paths all
refuse at load naming the name/path/key. Rejected: launch-time checking
(delays a config error to first use, exactly when the operator is not
watching) and PATH fallback for builtin names (install-dir discovery
only, uniform no-shadowing of shipped names).

**D4 — Transports own `build_supervisor_config(target)`.** One dispatcher in
the transports module; ACP implements the acp mapping, Pty the pty+tmux
mappings (adapter authors define what their executables need: argv shape,
env beyond the merged layers, profile default). The relay passes the merged
operator config (coder/bundle/session env layers, relay timeout knobs) and
never imports adapter-side construction. The dispatcher feeds each
mapping body the preflight launch record and, after composition, sets
`payload_sweep_required` for tmux/pty kinds itself — builder composition
must never be able to drop the sweep flag (Pty caveat, activation-gate
checklist). Rationale: the wire is the contract; construction knowledge
lives with the adapter authors.

**D5 — Superseded: the wire profile tag is retired.** The closed
`{acp, generic}` vocabulary and `AdapterProfile` pinning are removed by
the re-freeze (`refreeze-adapter-wire-v2` R1): no dialect declaration on
the wire, launch identity from the trusted registration, one closed
look-kind vocabulary per response. "Profile" in operator config means
only the execution profile.

**D6 — Pure opt-in cutover; per-profile `adapter` presence IS the
switch.** No global flag (less config surface to regret, nothing to
mis-set fleet-wide). Adapter-less profiles — including every legacy
coder by normalization — take the identical in-process path as today;
the supervisor route is additive. Activation (suppressing in-process
startup for supervised targets) remains the separate gated flip, and
until it lands the worker launches no adapter at all: the lifecycle
host is staged behind isolated tests, because hosting beside the
in-process driver would give one target two payload owners.

**D7 — Failure surfacing reuses the typed `TransportFailure` shape.**
Launch failures (spawn refusal, bind refusal, handshake timeout) originate
locally in supervisor shape per the frozen supervision spec and resolve
through the existing terminal-outcome receipt path, so senders learn of
non-delivery through their own transport. No new failure vocabulary.

## Risks / Trade-offs

- [Risk] Operator names a wrapper script that ignores SIGTERM → teardown
  escalates to SIGKILL after the bounded grace, then fences on proof.
  → Mitigation: documented in the supervisor author guide (adapters must
  die cleanly); the fence never certifies without proof regardless.
- [Risk] Stale executable after upgrade (path now points at an old
  binary). → Mitigation: load-time existence check only proves presence,
  not version; skew policy gates the reference adapter per the wire spec.
  Documented as operator responsibility, same as `initial_command` today.
- [Risk] Double-spawn (driver + supervisor both launch the same
  payload). → Mitigation (staged): pre-activation the worker launches
  no adapter — supervised members build their in-process transport
  exactly once (pinned by
  `supervised_member_builds_in_process_only_pre_activation`); the
  activation flip suppressing in-process startup lands with the
  pipe-traffic follow-on and is gated on a no-shadow-spawn test at
  that time. An earlier hosting wiring that launched beside the
  driver was removed under Tier-1 HOLD for exactly this shape.
- [Risk] macOS `setsid`/process-group semantics for real adapters.
  → Mitigation: the fence already handles XNU EPERM (shipped); the macOS
  CI leg on the merge is the runtime receipt, as with every slice.

## Migration Plan

No migration: additive opt-in surface, no existing config changes meaning.
Rollback is deletion of the subtable (target falls back to the in-process
driver on next reload). No data migration (resume namespaces are per
generation and start empty for newly supervised targets).

## Open Questions

- Q1 (superseded by ratification 2026-12-18): schema — profiles/ +
  adapters.toml registry adopted; Option A does not ship.
- Q2 (superseded by ratification 2026-12-18): load-time preflight — ruled.
- Q3 (answered by direction): cutover — pure opt-in per profile, ruled.
- Q4 (answered by direction): Transports owns the constructor with the
  ACP vs Pty+tmux split — ruled.
- Q5 (superseded by the re-freeze): wire profile vocabulary retired
  outright; no closed dialect set remains on either side.
- Q6 (open, Transports lane): exact argv/env each adapter executable
  needs beyond the merged layers — defined by the adapter authors in
  their mapping implementations, reviewed in Tier-1.

## Fence hardening for daemonizing payloads (folded scope)
Daemonizing payloads (tmux server, portable-pty children that setsid
out of the group AND close inherited fds) defeat all four cessation
conjuncts from birth: group signals cannot reach pre-escaped
processes, so TERM-vs-KILL is orthogonal — a plain-TERM teardown
certifies a false Positive with no SIGKILL anywhere (leader zombie
→ reap → all four hold while the daemon lives). Cooperative
profiles keep the four-conjunct rule untouched; may-daemonize
deployments (tmux/pty transports, derived from the already-routed
target type — no new config key) take a stricter path that needs
no amendment.

- Sweep as cleanup evidence, never certification: enumerate
  the candidate payload set by ppid-chain walk rooted at the
  adapter pid BEFORE the first fence signal (assemble-time
  capture retained and unioned thereafter; a post-mortem walk
  is blind: double-forked daemons reparent to pid 1 on parent
  death), then kill each live candidate by direct pid (never
  killpg — no recycled-PGID hazard; identity pinned through the
  signal, fail-closed where the platform cannot supply it),
  post-order. A quiet rescan proves only the known set dead:
  a helper may have launched a payload and exited between
  scans, so full-effect-set certification for these
  deployments waits on owner-held containment through
  reparenting (activation gate). Every may-daemonize fence
  therefore resolves the downgrade below; bound expiry also
  fails closed (Uncertain/FailedStop). Linux reads `/proc`
  (bytes, fail-closed on incomplete rows); macOS uses libproc
  (`proc_listallpids`/`proc_pidinfo`, already in libc) with
  the same shape and downgrades live candidates (no stable
  identity carrier).
- Downgrade backstop: sweep-unavailable or sweep-inconclusive
  withholds Positive — FailedStop plus a typed event naming the
  unswept payload set, with restart-based recovery (existing
  FailedStop/restart-fresh-currency semantics; the old
  generation is never certified, a fresh supervisor makes no
  claim about the orphan). Vocabulary mirrors the contract
  floor: unreachable never counts as ceased, a negative fence
  fails stop.
- Rejected: process-global subreaper (prctl blast radius across
  every relay child; no macOS equivalent); tracked-pid reporting
  as primary (cooperative reporting cannot cover the
  uncatchable residual by definition — the adapter is SIGKILLed,
  the payload uncooperative).
- Ordering proof (test): a double-fork reparent fixture —
  post-mortem-only walk misses the daemon while the
  enumerate-before-signal set contains it; assert the candidate
  set pins the daemon pid pre-signal and verification reports
  it dead post-sweep.
