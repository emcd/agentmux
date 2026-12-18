## Why

v0.11.0 is held until real adapters land. The supervisor owns the full adapter lifecycle (spawn, bind, fence, retire, resume) but no production transport constructs it, operators have no way to name adapter executables, and delivery still spawns coder processes through in-process drivers. This change puts real targets behind supervisor-managed adapter processes, on the operator configuration model ratified with the wire re-freeze (`refreeze-adapter-wire-v2`): execution profiles in `profiles/<id>.toml` naming trusted adapter registrations in `adapters.toml`.

## What Changes

- Execution profiles + adapter registrations (operator configuration):
  - `profiles/<id>.toml` — one file per execution profile (filename stem is the id), carrying the transport subtable and harness argv templates exactly as a `[[coders]]` entry does today, plus an optional `adapter` naming a registration and namespaced `[arguments]` validated at load against the registration's declared argument keys. Presence of `adapter` opts the profile's targets into the supervisor route; absence keeps today's in-process drivers untouched.
  - `adapters.toml` — flat registry: name → `{ executable = "<absolute path>" }` xor `{ builtin = "<shipped-name>" }`, plus declared argument keys and protocol-major. Shipped names resolve to packaged sibling binaries by install-dir discovery, never PATH; a registry entry may not shadow a shipped name. Availability only — no per-session arguments live in the registry.
  - Resolution chain member → profile ID → adapter name → trusted registration, preflight-resolved at load into one immutable launch record per supervised member. Owner-reserved argument keys (target, binding, containment, protocol flags) refuse at preflight. Legacy `coders.toml` + `member.coder` normalize into adapter-less profiles with byte-identical in-process behavior — never silently opted into spawning adapters; the same id defined in both `coders.toml` and `profiles/` refuses as ambiguous.
- Transports own a per-target `build_supervisor_config` constructor fed by the preflight launch record (ACP implements the acp mapping, Pty the pty+tmux mappings); relay calls it and owns routing, fence/resume wiring, and typed launch/wire failure surfacing to senders. The dispatcher's mapping composition sets `payload_sweep_required` for tmux/pty kinds unconditionally after composition, so builder composition can never drop it.
- Fence hardening for daemonizing payloads (tmux/pty) — landed separately on master: ppid-chain sweep runs as cleanup evidence only and may-daemonize fences never certify Positive (FailedStop + unswept record + restart recovery) until owner-held containment through reparenting exists at the activation gate. Cooperative deployments keep the four-conjunct rule untouched.
- Load-time fail-fast preflight: unknown registration, reserved argument key, unknown argument key, dual definition, missing/non-executable resolved path, protocol-major skew — typed config refusal naming the offending name/path. No silent fallbacks, no PATH fallback.
- Out of scope (unchanged): supervisor-pipe traffic (named follow-on), the activation flip to exactly one payload/delivery owner (gated with it), dropping in-process drivers (follows the rail), restart cleanup of prior-lifetime orphaned adapters. Specs name no particular adapter executables; ACP/Pty/Tmux adapter binaries land in their own lane proposals.

## Capabilities

### New Capabilities

- `supervised-adapter-delivery`: operator configuration of execution profiles and adapter registrations, preflight resolution into immutable launch records, and supervisor-routed delivery for supervised targets (spawn/bind through the supervisor, fence-gated replacement, resume-store continuity, typed launch/wire failures surfaced to senders).

### Modified Capabilities

- None. No existing spec pins coder transport subtable shapes or delivery driver selection; the profile/registration pairing is orthogonal to the exactly-one-of-tmux/acp/pty transport rule (the profile carries the transport, the registration names the process) and the routing change adds a branch without altering existing routes' requirements. The superseded `[coders.<id>.adapter]` Option A shape was never merged and never ships.

## Impact

- `src/configuration/` (profiles/ + adapters.toml loaders, legacy normalization, preflight launch records, source inventory).
- `src/relay/delivery/dispatch/` (supervisor-routed branch per target).
- Transports module (one dispatcher + ACP/Pty mapping implementations).
- Supervisor: no fence product changes (landed separately); wire re-freeze retires profile pinning and the `--profile` launch flag under `refreeze-adapter-wire-v2`.
- Operators: new opt-in config surface (`profiles/`, `adapters.toml`); existing `coders.toml` keeps working unchanged via normalization.
