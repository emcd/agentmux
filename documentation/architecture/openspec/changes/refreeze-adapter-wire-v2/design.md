# Design: adapter wire v2 re-freeze

## Context

The frozen wire (`add-agent-adapter-contract`, unarchived, unshipped)
declares `adapter_profile: {acp, generic}` in `adapter.handshakeHello`.
Investigation during operator pre-review (Advisor ruling + Nbspec/Cistella
owner patterns) established:

- The tag bundles look entry-kind vocabulary, choice correlation shape,
  and adapter-internal ACP lifecycle ordering into one binding-wide
  declaration. Only the first belongs anywhere near the wire, and it
  belongs per-response: relay-internal look already types responses
  (`Lines` vs `StructuredEntries`, `src/protocol/look.rs`), and every
  wire entry already carries its `kind`.
- The supervisor uses the tag only to pin hello-vs-launch consistency
  and gate kind legality. Fence (incl. the landed payload sweep),
  watchdog, resume store, and generation ledger are profile-agnostic.
  Containment strength must derive from trusted launch policy
  (deployment kind), never from a self-declared tag.
- Sister projects converge on the same operator model: Nbspec
  registries list availability only (`name -> command`), profiles bundle
  a registered driver with arguments, declarations name the profile
  only, preflight resolves the whole graph before launch, and builtin
  is absence (no registry entry → native). Cistella profiles are
  one-file-per-profile recipes referencing isolator/extensions by name,
  resolved shipped-sibling-first.

## Goals / Non-Goals

Goals: (1) one wire, one kind vocabulary, no dialect declaration;
(2) `profile` means exactly one thing everywhere — the operator's
execution recipe; (3) registrations are trusted, named, and
availability-only; (4) legacy coder configuration keeps working by
explicit normalization, never silent adapter spawning; (5) cutover
(single payload owner) is a separate, gated flip.

Non-goals: supervisor-pipe traffic; building any adapter binary;
capability negotiation machinery beyond what exists (limits
negotiation stays); restart cleanup of orphaned prior-lifetime
adapters (remains the documented unimplemented slice); renaming
`coders.toml` on disk in this change (profiles/ lands beside it,
legacy path normalized, removal is a later explicit step).

## Lexicon (normative for this cycle)

| Term | Meaning | Replaces |
|---|---|---|
| harness | External agent product/program (e.g. an ACP agent), independent of hosting | — |
| execution profile (short: profile, config sense only) | Reusable named launch recipe in `profiles/<id>.toml` | `[[coders]]` entry |
| adapter registration | Trusted name → installed executable (`executable` absolute path xor `builtin` shipped name) + declared argument keys, in `adapters.toml` | inline executable selection |
| adapter | Implementation of the versioned wire (a process) | — |
| adapter instance | One supervised adapter process bound to (runtime, target, generation) | "bound adapter" loosely |
| session | Logical target surviving instance replacement | — |
| payload | Harness process and helpers owned by an adapter instance | — |
| transport | Adapter→harness mechanism (ACP stdio; terminal via tmux; terminal via PTY). Not the relay wire, not an independent selector | ambiguous uses |
| supervisor | Relay-side owner of instances (existing) | — |
| wire profile / dialect | **Retired.** Was the v2 `adapter_profile` discriminator. Do not revive under a new name | `adapter_profile` |

## Decisions

**R1 — Retire the tag; re-freeze v2; no dual parse.** Remove
`adapter_profile` from `adapter.handshakeHello` params. A hello carrying
it refuses typed (unknown-field framing failure, consistent with the
existing deviation rule). `protocol_major` stays 2 and the minor window
is unchanged; this document supersedes the prior v2 wire text. Rationale:
nothing has shipped; a vestigial tag taxes every external adapter author
forever. Rejected: keep-tag-and-derive-internally (preserves a field
with no function — the coordinator's speed alternative, recorded);
permissive dual parse (two dialects forever, the exact failure mode
being removed).

**R2 — Look kinds: one closed vocabulary, encapsulated per response.**
Entry `kind` ∈ {text, user, agent, cognition, invocation, update} for
every sender, identical semantics. Producers emit only kinds they
genuinely hold (fictitious kinds are a conformance failure — the
existing synthetic-snapshot honesty rule generalizes). Unknown kind =
typed framing failure. `text_b64` carries rendered lines for every
kind; kind-specific structured data (e.g. invocation call id/status/
result) rides `entry_meta` as an opaque JSON object the relay passes
through. No hello-time kind declaration: kinds are data, typed per
entry, exactly like relay-internal `StructuredEntries`.

**R3 — Choice correlation is generic.** Wire routes on the binding
triple + `correlation_id` only. `acp_request_id` is removed from
`requestChoice` params; the ACP adapter maps correlation ↔ native ACP
id locally across its agent protocol. Audit linkage, where an adapter
wants it recorded, rides the existing opaque `details` value — never
routing, never authority (extending the frozen "Non-ACP choices"
no-invented-IDs rule to all senders by making native ids unrepresentable
on the wire). No dummy successes: producers that cannot raise a choice
simply never send `requestChoice`; a relay request a target cannot
honour resolves typed-unsupported through the existing terminal paths.

**R4 — ACP lifecycle stays inside the ACP adapter.** Initialize,
session select/persist, prompt-capability gate, prime-waits, and
single-flight remain adapter-internal with ACP-slice conformance. The
wire keeps only neutral lifecycle events (ready/degraded/failed/
progress/heartbeat). The supervisor enforces its own handshake,
liveness, and watchdog bounds independently, as today. No lifecycle
hooks are added to the wire for non-ACP transports to dummy-implement.

**R5 — No capability matrix.** Limits negotiation is unchanged. No
hello capability declaration is added to replace the tag (Advisor rule:
negotiate only independently actionable optional behaviours, pinned per
binding). The first candidate optional behaviour (streaming look
subscribe) remains a future contract revision, not this re-freeze.

**R6 — Profiles directory + adapters registry.**
`profiles/<id>.toml`: filename stem is the profile id (rename = new
identity, per Cistella lesson). Fields: `adapter` (registration name,
required for supervised profiles), harness argv as command templates
(`initial-command`/`resume-command` preserved as standard fields —
the adapter's launch contract may rename them internally, the operator
schema does not churn), prompt-readiness where the transport needs it,
env layers (coder/bundle/session merge unchanged), and `[arguments]`
— adapter-specific keys validated at load against the registration's
declared argument keys (typed where the registry declares types;
unknown key refuses at load, per Nbspec regret lesson). Harness argv
and adapter options are separate namespaces; profile arguments can
never carry owner-reserved keys (target, binding, containment,
protocol flags) — reserved-key presence refuses at preflight.

**R7 — Registry is availability + launch identity, never session args.**
`adapters.toml` entries: `{ name, executable XOR builtin, protocol-major,
argument-keys }`. `builtin = "<name>"` resolves to the packaged sibling
binary by install-dir discovery (Cistella `discover_sibling` shape);
no PATH fallback for either form; external entries require absolute
paths and pass the existing load-time exists/executable check. Unknown
name, wrong slot (profile transport vs registration role mismatch), or
protocol-major skew refuse typed at preflight, naming the offending
name/path. Shipped-name shadowing policy is uniform: a registry entry
may not shadow a builtin name (Cistella asymmetry lesson).

**R8 — Preflight resolves the whole graph.** Member → profile ID →
adapter name → registration resolves once at load into an immutable
generation record (executable, argv, env, timeouts). No request-time
reread, no silent fallback on invalid references, no second transport
selector inferred independently of the profile/registration pairing.
Registry and profile inputs join the managed-publication activation
inventory; a launch-identity change reconciles hosting (retire/admit)
and never mutates a live binding.

**R9 — Legacy normalization, never silent spawning.** Existing
`coders.toml` `[[coders]]` entries and `member.coder` references
normalize at load into adapter-less execution profiles (in-process
drivers, byte-identical behavior). The same id defined in both
`coders.toml` and `profiles/` rejects as ambiguous. A legacy profile
can never acquire an adapter by normalization alone.

**R10 — Activation is a separate gate.** Cutover (supervised targets
suppress in-process transport startup; exactly one payload owner)
lands with the pipe-traffic follow-on and additionally gates on:
every may-daemonize fence path green (landed separately first),
migration test coverage, and cross-binary conformance including
skew/refusal matrix (tag-present refusal, unknown kind, missing
required fields, major skew). Until activation, supervised hosting
remains lifecycle-only and this change does not alter delivery paths.

## Risks / Trade-offs

- [Risk] Re-freeze churns ACP/Pty adapter slices' argv contracts
  (`--profile` arguments they just documented). → Mitigation: their
  slices are unmerged; the repacket wave updates contracts before any
  merge. The ACP contract's own note says prefix flags are
  supervisor-owned — removing one is a supervisor-side change.
- [Risk] Unified kind vocabulary invites fictitious structured kinds
  from terminal adapters. → Mitigation: honesty rule + conformance
  fixtures per binary; unknown-kind refusal bounds the blast radius
  to a typed failure, never silent misrender.
- [Risk] profiles/ + registry is more surface than `[coders.adapter]`.
  → Mitigation: it is the shape two sister projects converged on;
  availability/trust separation is the security-relevant split, and
  Nbspec's preflight lesson (resolve everything before launch) is
  adopted wholesale.
- [Risk] Filename-as-identity surprises (rename = new profile,
  seeded-copy drift). → Mitigation: no seeding in this design;
  profiles are operator-authored files, rename semantics documented
  in the lexicon.

## Migration Plan

No shipped wire exists to migrate. Operator config: `coders.toml`
continues to load via normalization (R9) with zero behavior change;
adopting `profiles/` + `adapters.toml` is opt-in per profile.
Rollback of the re-freeze itself is a document-only revert before any
adapter merges against it; after adapter merges, the repacket wave is
the unit of rollback.

## Open Questions

- Q1 (RESOLVED, operator ratification 2026-12-18): re-freeze v2 in
  place. The tag is retired; tag-present hellos refuse typed.
- Q2 (RESOLVED, operator ratification 2026-12-18): `entry_meta` is an
  opaque passthrough object now; typed fields arrive only when the
  management surface needs them.
- Q3 (adapter lanes): registration launch-contract declaration format
  (argument key types/defaults) — owned by ACP/Pty slices, validated
  by backend preflight against their declarations.
