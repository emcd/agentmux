## Why

The frozen wire carries a vestigial `adapter_profile` tag (`acp`|`generic`) that bundles three unrelated concerns — look entry-kind vocabulary, choice correlation shape, and adapter-internal ACP lifecycle ordering — into one binding-wide dialect declaration. The supervisor needs none of it: fence, watchdog, and resume are profile-agnostic, choice already routes on binding+correlation, and the ACP lifecycle runs inside the ACP adapter. Meanwhile the operator-facing vocabulary has drifted: "profile" means the wire tag to the supervisor, a `coders.toml` execution recipe to the operator, and a driver+arguments bundle in sister projects (Nbspec, Cistella). Nothing on this wire has shipped, so retiring the tag and unifying the vocabulary now costs a re-freeze; shipping it costs external adapter authors a meaningless declaration forever.

## What Changes

- **Retire `adapter_profile`** from `adapter.handshakeHello` (surgical pre-release re-freeze of v2; no dual parse, no permissive mode). The supervisor derives no dialect from anything; launch identity comes from the trusted registration (below).
- **One closed look entry-kind vocabulary** for every sender — `text`, `user`, `agent`, `cognition`, `invocation`, `update` — with identical semantics. Kinds are encapsulated per-response (each entry self-describes); producers emit only kinds they genuinely have; unknown kinds refuse typed. No capability matrix is added to replace the tag.
- **Generic choice correlation**: `requestChoice` routes on binding + `correlation_id` only. `acp_request_id` leaves the wire; the ACP adapter maps correlation to its native ACP id locally. Native audit linkage, if an adapter needs it, rides the existing opaque `details` value and never routes.
- **ACP lifecycle stays adapter-internal** (initialize, session select/persist, prompt gate, prime-waits, single-flight) with its conformance tests in the ACP slice. The wire exposes only neutral lifecycle events, exactly as today. No dummy successes: an optional producer emits nothing; an unsupported operation refuses typed; a required feature absent refuses bind.
- **Execution profiles + adapter registrations** (operator configuration):
  - `profiles/<id>.toml` — one file per execution profile (filename stem is the id), replacing `[[coders]]` entries as the canonical recipe shape: adapter registration name, harness argv (initial/resume command templates preserved as standard fields), env layers, working-directory rules, prompt-readiness where the transport needs it, and namespaced adapter-specific `[arguments]` validated against the registration's declared argument keys at load.
  - `adapters.toml` — flat registry: name → `{ executable = "<absolute path>" }` xor `{ builtin = "<shipped-name>" }`, plus declared argument keys. Shipped names resolve to packaged sibling binaries by install-dir discovery, never PATH; external paths are operator-trusted and load-checked. Availability only — no per-session arguments live in the registry.
  - Resolution chain member → profile ID → adapter name → trusted registration, preflight-resolved into one immutable generation before launch. Owner-supplied flags (target, binding, containment, protocol) can never be overridden by profile arguments. Registry/profile changes enter the managed-publication inventory; launch changes reconcile hosting, never mutate a live binding.
  - Legacy `coders.toml` + `member.coder` preserved by explicit normalization into adapter-less profiles (in-process drivers unchanged, never silently opted into spawning adapters). Ambiguous dual definitions (same id in both) reject.
- **Activation gate** (separate from this re-freeze): exactly one payload/delivery owner per supervised target — the deterministic flip that suppresses in-process transport startup for supervised targets lands with the supervisor-pipe traffic follow-on, not beside it (no shadow spawn). Every may-daemonize fence path, migration coverage, and cross-binary conformance (including skew/refusal matrix) gate cutover.
- **BREAKING (pre-release re-freeze)**: removing a required hello field and unifying kind vocabulary supersedes the prior frozen v2 text in `add-agent-adapter-contract`. No external adapter has shipped against it; internal reference adapter, supervisor, and conformance fixtures move in lockstep in the repacket wave.

## Capabilities

### New Capabilities

- `adapter-wire-refreeze`: the re-frozen v2 wire vocabulary (tag retirement, unified look kinds, generic choice correlation, adapter-internal ACP lifecycle) plus the execution-profile/adapter-registration configuration model and its legacy migration rules.

### Modified Capabilities

- None in the main spec tree. The delta amends the still-unarchived `add-agent-adapter-contract` capability specs (adapter-wire-schema, adapter-choice-rpc, adapter-look-poll, adapter-lifecycle-handshake, adapter-supervision) and the unmerged `add-supervised-adapter-delivery` config/launch proposal; those files are edited in the repacket wave after ratification, under this change's tasks.

## Impact

- Wire: `add-agent-adapter-contract` specs (5 files), reference adapter + conformance matrix, supervisor bind/config (tag pinning and `--profile` launch flag retire), ACP/Pty/Tmux adapter slices (argv contracts drop profile arguments).
- Config: new `profiles/` loader + `adapters.toml` registry in `src/configuration/` alongside legacy `coders.toml` normalization; managed-publication inventory gains registry/profile inputs.
- Delivery: activation flip (single payload owner) is gated to the pipe-traffic follow-on; this change lands vocabulary + config + preflight only.
- The separable supervisor fence hardening is unaffected (protocol-independent, lands first under coordinator sequencing).
