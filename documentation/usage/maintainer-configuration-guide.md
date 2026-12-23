# Maintainer Configuration Guide

This guide describes a single maintainer's configuration root: what it holds,
what each file is for, and how layering, absolute paths, and the related
state root interact. It is the operator-facing entry point for someone
setting up or extending an Agentmux deployment; the
[operations guide](operations.md) covers runtime flags and runtime
artifacts, and `src/configuration/README.md` covers the implementation.
This guide is the bridge.

## Audience and scope

You are reading this because you maintain an Agentmux deployment and need
to know what to put under your configuration root. The guide assumes the
configuration lives outside any project checkout, in a directory you
manage yourself — a maintainer's paths, lane topology, and bundle
definitions belong with the operator, not in the tool repo. The tool
repo carries the tool's own configuration surface (starter templates
under `data/configuration/`) but no deployment configuration; every file
under your root is yours, and would not belong to a second maintainer.

If you are reading code instead, start at
[`src/configuration/README.md`](../../src/configuration/README.md) and
[`src/runtime/README.md`](../../src/runtime/README.md). They describe the
same layout from the other side of the wall.

## What a configuration root contains

A configuration root is an ordinary directory. It holds seven named TOML
files at the root, plus `bundles/` and `profiles/` subdirectories whose
contents are operator-defined. The schema is fixed; the contents
are yours.

```
coders.toml      # coder definitions                  (required unless profiles/ carries the bundle)
policies.toml    # authorization policy presets       (required)
adapters.toml    # adapter registrations              (optional; required when a profile names one)
relay.toml       # relay-wide settings and peers      (optional)
users.toml       # operator identities and policies   (optional)
ui.toml          # UI-surface defaults                (optional)
mcp.toml         # MCP server association             (optional)
bundles/         # one file per bundle
  *.toml
profiles/        # one execution profile per file (filename stem = profile id)
  *.toml
```

The file names are fixed. There is no environment variable or flag that
changes them — they are the loader's lookup keys, declared once in
[`src/configuration/mod.rs`](../../src/configuration/mod.rs).

The starter templates under `data/configuration/` are the canonical
shape for the scaffolded files (`coders.toml`, `policies.toml`,
`relay.toml`, `users.toml`, `ui.toml`, and the example
`bundles/example.toml`). They are written out to a defaulted layer on
first use (`src/runtime/starter.rs:104-126`); what you put in the file
from then on is your configuration, not theirs. `mcp.toml` is the one
exception — it is intentionally not scaffolded, since an MCP server
creates its association only when it needs to bind to a specific bundle
and session.

### `coders.toml` — coder definitions

A coder is the agent CLI a bundle session launches. Coders are reusable
across bundles: one `claude` coder entry is referenced by every bundle
that wants Claude. Coder entries are pure definitions — no policy, no
relay peer — and are not live-reloaded by themselves. The bundle
watcher fingerprints effective bundle files
(`src/relay/watcher.rs:181-263`); a `coders.toml` edit by itself
leaves loaded bundles unchanged. Coder definitions take effect on relay
startup or when a bundle is freshly loaded or reloaded after its own
file changes.

The starter template ships five entries: `claude`, `codex`, `gemini`,
`opencode` (Tmux), and `opencode-acp` (ACP stdio). Each `[[coders]]`
declares exactly one of `[coders.tmux]`, `[coders.acp]`, or
`[coders.pty]`; the validator rejects both or neither
(`src/configuration/loaders.rs:491-517`). The `[coders.pty]` table is
gated behind the `pty` Cargo feature and ships commented-out in the
starter template.

What lives in a coder entry:

- `id` — the bundle's `coder = "<id>"` reference.
- `[coders.tmux]` / `[coders.acp]` / `[coders.pty]` — the transport.
  The starter Tmux form carries `initial-command`, `resume-command`,
  `prompt-regex`, `prompt-inspect-lines`, and `prompt-idle-column`
  ([`src/configuration/raw.rs`](../../src/configuration/raw.rs)). No
  per-coder key bounds how long a delivery waits (see [How long a
  delivery can wait](#how-long-a-delivery-can-wait)).
- `[[coders.environment]]` — the base merge layer for a member's spawn
  environment, applied before the bundle and session layers
  ([`src/configuration/loaders.rs:543-559`](../../src/configuration/loaders.rs)
  applies the per-variable, most-specific-wins merge).

### `profiles/<id>.toml` — execution profiles, and `adapters.toml` — registrations

An execution profile (format-version 2) is the canonical launch
recipe: it names an adapter registration and carries generic
adapter arguments plus environment layers — no transport
subtables:

```toml
# profiles/alpha.toml
format-version = 2
adapter = "term-live"

[arguments]
initial-command = "run {{session-directory}} {{project-name}}"
resume-command = "run --resume {{coder-session-id}}"
directory = "{{session-directory}}"

[[environment]]
name = "LOG_LEVEL"
value = "info"
```

- `adapter = "<registration-name>"` is required: sessions
  referencing the profile (`profile = "<id>"`, mutually exclusive
  with `coder`) are supervised members served through that
  adapter. There is no adapter-less profile; use a `coders.toml`
  entry for a legacy in-process deployment.
- `[arguments]` — adapter-specific `key = "value"` pairs,
  validated at load against the registration's declared keys.
  Owner-reserved keys (target, binding, containment, protocol,
  executable selection) refuse at load and can never override
  supervisor-owned flags. Values may carry the standard template
  variables (`{{session-directory}}`, `{{project-name}}`,
  `{{bundle-name}}`, `{{bundle-session-id}}`,
  `{{coder-session-id}}`); they render once per member at
  resolution by the registration's declared template kind per key
  (`scalar` raw within one argv value, `command` with shell
  placement/quoting, `literal` opaque — the default).
- `[[environment]]` — the profile layer of the merged member
  environment (session > bundle > profile). Values are literal
  (never templated) and reach the payload on the supervisor's
  reserved channel, never as adapter argv.

Retired `[tmux]`/`[acp]`/`[pty]` profile subtables and
format-version 1 profiles refuse at load with migration
guidance: move the fields into `[arguments]` as keys the
registration declares, and bump `format-version` to 2.

Sessions reference a profile with `profile = "<id>"` instead of
`coder = "<id>"`. Legacy `coders.toml` entries keep working
unchanged on the isolated in-process route until their separate
retirement. The same id in both `coders.toml` and `profiles/`
refuses as ambiguous. A bundle using profiles may omit
`coders.toml` entirely.

`adapters.toml` is the flat registry profiles name into. Each
`[[adapters]]` entry declares exactly one launch source —
`executable = "/absolute/path"` or `builtin = "<shipped-name>"`
(resolved beside the running `agentmux` by install-dir
discovery — never PATH; a registry entry may not shadow a
shipped builtin name with an external path) — plus:

- `protocol-major` (must match the relay's wire major),
- `argument-keys` and `required-argument-keys` — the keys a
  profile may supply, and which it must,
- `payload-format = "mail"` or `"paste-text"` (required) — how
  mail payloads are framed for this adapter,
- `payload-sweep-required` (optional; absent fails closed to
  may-daemonize — cooperative deployments declare `false`
  explicitly),
- `argument-templates` — per-key template kinds (`scalar` /
  `command` / `literal`),
- `conditional-arguments` — generic fresh/resume bindings
  (`destination`, `fresh`, `resume` keys): the destination flag
  takes the resume source's rendered value when the member
  carries a native session handle, else the fresh source's,
- `optional-arguments` — declared keys omitted (not refused)
  when their rendering needs an unresolved native session
  handle.

A working terminal registration/profile pair:

```toml
# adapters.toml
format-version = 1

[[adapters]]
name = "term-live"
builtin = "agentmux-adapter-tmux"
protocol-major = 2
argument-keys = ["initial-command", "resume-command", "directory"]
required-argument-keys = ["initial-command"]
payload-format = "paste-text"

[adapters.argument-templates]
initial-command = "command"
resume-command = "command"
directory = "scalar"

[[adapters.conditional-arguments]]
destination = "initial-command"
fresh = "initial-command"
resume = "resume-command"
```

The registry holds availability and contracts only — no
per-session arguments live there. At load, member -> profile ->
registration preflight-resolves into the profile descriptor;
per member, arguments render once into a compiled launch
record. Unknown registrations, reserved or undeclared argument
keys, missing required keys, and unresolvable paths refuse by
name. Supervised members are served through their adapter
(single payload owner, eager election at bundle host; list
reports transport `adapter` with the registration identity).

### How long a delivery can wait

Chat delivery is async: `send` returns `queued` and the relay puts the
message in that target's mailbox. Nothing on the relay side waits for the
target after that. Each transport owns one serial delivery loop that
peeks its target's mailbox, decides what a single write can carry, writes
it, and acknowledges what the write proved.

**Quiescence observation is transport-owned.** The relay applies no
readiness gate of its own and reads no readiness level from any
transport, so an entry sitting unpeeked is a statement about the target
rather than evidence of a relay-side problem. There is no relay-side
waiting behavior to configure, tune, or look for. One relay-side
condition is the exception: when the relay gives up a target's delivery
generation, it resolves that target's mail even though the target is
perfectly reachable. There are two ways that happens and they differ in
what follows; both are described under `submission-timeout-ms` below.
Short of them, waiting is the target's business rather than the relay's.

**No setting bounds how long an entry waits for a reachable target to
peek and write it**, on any transport. Such a message waits without a
bound, and the only thing that ends that wait on the relay's initiative
is the relay giving up the target's delivery generation, below.
The per-coder prime and readiness timeout keys that used to appear here
have been removed: they bounded the wait by declaring a non-delivery,
which only Tmux could do soundly, and which reported a busy target as a
failed message rather than as a busy target.

**Continuously changing output can stop a transport's own quiescence
detection from ever succeeding.** A clock-style statusline, a progress
spinner, or any other source that redraws on its own gives a
prompt-matching transport no settled screen to match against. Such a
target is reachable and healthy; its messages simply wait, and they wait
without a duration bound rather than resolving on elapsed time. The
undelivered-mailbox inscriptions below are how an operator notices, and
the remedy is the coder's `prompt-regex`, `prompt-inspect-lines`, and
`prompt-idle-column` settings — or the offending output itself — rather
than a timeout, because there is no timeout to raise.

Reachability is a separate question from readiness, and it *is* bounded.
A target that cannot be reached at all — no tmux server, a dead ACP
child, a departed PTY — is not merely slow, and waiting will not fix it.
Once a target's own transport has observed it **continuously**
unreachable for `[delivery].unreachable-dwell-ms` (default `30000`), its
waiting messages resolve as `not_submitted` with reason code
`delivery_target_unreachable`, and a terminal-outcome receipt is sent to
the sender if that sender is still routable — see below. An
unreachability that ends inside the dwell costs nothing and starts the
dwell over. This key bounds continuous unreachability and nothing else:
it does not rescue a target that stays reachable and never consumes.

So: unreachable is bounded by the dwell; reachable-but-unconsumed is not
bounded at all. For the latter, what is bounded is the mailbox rather
than the wait. An entry leaves its target's mailbox on four ordinary
events — acknowledgment, a positively observed teardown of its
transport, continuous unreachability past the dwell, or graceful
shutdown — plus one deliberate exception: when the relay gives up a
target's delivery generation, everything that target's mailbox holds is
resolved, reachable or not, because nothing under that generation will
peek the mailbox again and the alternative is stranding those messages.
Short of that exception, a message queued for a target that stays
reachable but never peeks it or never writes it holds its admission
quota for as long as it waits, which may be forever. Per-target
admission quota caps how many such envelopes one target can hold, and
once that cap is reached further sends to it are rejected at the request
boundary rather than queued; that cap is what bounds the consequence.
The undelivered-mailbox
inscriptions — `relay.delivery.undelivered` on an interval, plus a
first-crossing `relay.delivery.undelivered.warning` per target — report
the depth and age of what is waiting, and are how both cases are
observed. All of these live in the `relay.toml` `[delivery]` table.

`submission-timeout-ms` is in that table too and is **not** a bound on
either wait. It bounds the relay's own supervised execution once a
submission is already underway: the clock starts when the relay accepts
a transport's declaration of the range it is about to write, so a unit
still outstanding past the bound means the executor supervising it has
run longer than it is allowed to. It says nothing about target health,
and it does not measure the wait to be peeked. The distinction it draws
is the one operators most often get wrong.

What elapsing does is start the generation fence rather than resolve
anything. No member is terminalized at that moment, and an
acknowledgment arriving during the fence's bounded observation windows
still settles its own members from what the write proved. Whatever is
still unresolved at the verdict resolves there, and a declared unit with
no acknowledgment behind it reports `submission_unknown` — meaning the
relay stopped supervising without learning the outcome, not that the
target failed and not that the message was refused.

A **positive** verdict established that the old generation had ceased,
so the relay tears it down and builds a replacement in place; only what
that generation had declared and left unacknowledged is resolved, and
delivery carries on under the replacement. If the replacement cannot be
built, the relay gives the target up instead: everything the mailbox
holds is resolved, and the worker's registration is released rather than
held — so the target is **not** fail-stopped, and a later send is
dispatched to a freshly elected worker rather than refused outright.

A **negative** verdict is the fail-stop case. The relay could not
establish that the old generation had ceased, so it must never elect a
replacement for that target: everything the mailbox holds is resolved,
the worker's registration is deliberately kept — that is what makes a
replacement unelectable — and every further send to it, chat and raw
alike, is refused rather than queued, with reason code
`delivery_target_fail_stopped`. Recovery is by operator action.

Both are cases where a reachable target's mail resolves without the
target having done anything, so the reason code is what tells them apart
and it is worth checking before acting. A fail-stopped target refuses
everything until an operator intervenes; a target given up because its
replacement could not be built is simply free to be tried again.

### What survives a relay crash

Nothing in the mailboxes does. They are in-memory and non-durable, so a
relay that dies unexpectedly takes its queued messages with it: they are
not recovered on restart, and their senders receive no terminal-outcome
receipt, because the process that would have issued one is gone.

Two bounds genuinely do not exist, and they are worth naming together.
The first is durability across a relay crash, which is this section. The
second is completeness of resolution for `queued` entries, which is the
section above restated: a `queued` entry carries no promise of ever
resolving while its target stays reachable and never consumes. Only the
four ordinary events listed there, or the relay giving up that target's
delivery generation, take one out of a mailbox, and none of those is
something a waiting sender can count on happening.

Every guarantee above — that a declared unit reaches a terminal
outcome, that a non-delivered outcome is resolved and recorded, that
admission quota is released when a member resolves — holds for a
**surviving relay process** and for **graceful shutdown**. Graceful
shutdown is handled: messages still waiting resolve `dropped_on_shutdown`
rather than vanishing. An abrupt death is not, and is not planned to be.
Durability would require persisting the queue, which is deliberately out
of scope.

**Receipts are best-effort, and this is true of every outcome above, not
just of shutdown.** A terminal-outcome receipt is delivered only if the
original sender's session is routable at the moment the outcome resolves.
If it is not, the receipt is dropped: the relay does not persist it, does
not queue it for later, and does not retry. The outcome itself is still
recorded, so an operator can always recover it from the inscriptions even
when no sender was there to be told. Read "the sender is told" throughout
this section as "the sender is told if reachable, and the inscriptions
record it either way".

### `policies.toml` — authorization policy presets

Authorization for relay operations (`list`, `look`, `send`, `raww`,
`choose`, `updown`) resolves against named policy presets. A preset
maps each control to one of `none`, `self`, `home`, or `all`. The
configured scope has to meet the operation's minimum.

The starter template ships two presets: `default` (conservative
same-bundle policy; `raww`, `choose`, `updown` left at their built-in
`none` by being omitted) and `operator` (cross-namespace inspection,
messaging, choice decisions, and lifecycle — every control explicitly
set). The `default` preset omits three controls rather than shadowing
them — an omitted control resolves to its built-in default, not an
override, so the safer omission is intentional. The starter file
comments the omitted `raww`/`choose`/`updown` lines so the omission is
self-documenting; `operator` is self-documenting by setting every
control explicitly.

What lives in the file:

- `format-version` — schema version, currently `1`.
- `default` — preset id to apply when a session omits `policy`.
- `[[policies]]` — one entry per preset; each carries `id`,
  `description`, and `[policies.controls]`.

`updown` is deny by default (`src/runtime/README.md:182-187`). A session
that does not grant `updown = "home"` cannot bring bundles up or down;
`agentmux up` and `agentmux down` will surface a typed
`authorization_forbidden` error.

Relay-wide credential administration (`new.peer`, `change.psk`,
`change.scope`, `drop.peer`) requires the `all` tier: these operations
mutate the relay-level principal store. `change.scope` replaces a peer
principal's ingress scope without rotating its credential; `link peer`
carries no separate control and authorizes each call it makes under
`new.peer` / `change.psk`. The full control inventory and the peer
ingress scope grammar live in
[authorization.md](authorization.md).

### `relay.toml` — relay-wide settings

This file is optional. A missing `relay.toml` resolves to all defaults,
so the starter template is a fully commented all-defaults file
(`data/configuration/relay.toml`). Keys live at the file root — do not
nest them under a `[relay]` table.

What lives in the file when present:

- `watch-bundles` — whether the relay watches the bundles configuration
  directory and reconciles running bundles when files change. Default
  `true`. Override precedence: `--no-watch` > `AGENTMUX_RELAY_WATCH_BUNDLES`
  env > this key.
- `require-session-credentials` — whether the relay enforces recognized
  session credentials on Hello. Default `false`. Precedence:
  `--require-credentials` > `AGENTMUX_RELAY_REQUIRE_SESSION_CREDENTIALS`
  env > this key.

  It also decides what a peer relay learns about who sent a cross-relay
  message. Attribution follows admission: a forwarded `Send`/`Raww` carries
  the `principal_id` the sender was admitted under, so with this at its
  default the peer is told the identity the session claimed, and with it
  `true` the peer is told an identity a credential verified. Note which way
  round that runs — cross-relay messages carry origin attribution in **both**
  modes, and the setting governs whether that identity was verified, not
  whether attribution happens. Leaving it at the default does not suppress
  attribution.
- `[choices].pending-max` — bounded depth of the per-bundle choices
  queue. Default `256`, range `1..=4096`. No CLI or env override.
- `[delivery]` — the relay's own delivery quotas, supervision bounds, and
  undelivered-mailbox reporting intervals: `submission-timeout-ms`,
  `fence-observation-timeout-ms`, `unreachable-dwell-ms`, the four
  admission quotas (`queued-envelopes-max`, `queued-bytes-max`,
  `queued-envelopes-per-target-max`, and `queued-bytes-per-target-max`),
  `undelivered-warning-ms`, and
  `undelivered-report-interval-ms`. What each does and does not bound is
  [How long a delivery can wait](#how-long-a-delivery-can-wait); read
  that before changing any of them, because none of these is the
  readiness timeout it is most often mistaken for.
- `[[peers]]` — outbound peer relay endpoints, each with `alias`,
  `address` (the peer's absolute Unix socket path), and `connect-as`.
  Raw peer PSKs are never stored here — they live owner-only under
  `<state-root>/peers/<alias>.psk` while the principal store keeps only
  hashes.

  `alias` is not a free-form label. It must be the identity **this** relay
  issued that peer, registered here with
  `agentmux new peer <alias>@RELAY --scope ...`. Startup and
  `agentmux check configuration` reject an alias that names no such
  registration. This is what lets a peer connecting inbound be named by the
  identity you gave it, rather than by a second name nothing relates back to it.

  `alias` and `connect-as` name opposite directions and are expected to differ:
  `alias` is what you call the peer, `connect-as` is what that peer calls you,
  and each side chooses its own. Do not try to make them match.

  Register every peer you list, including one you only ever send to. A peer you
  never hear from does not strictly need a name, but a missing registration
  cannot be told apart from a typo or an alias left stale by a re-registration,
  so it is refused rather than guessed at.

  **Upgrading an existing deployment**: if an `alias` does not already match the
  identity you issued that peer, change it and move
  `<state-root>/peers/<old>.psk` to `<state-root>/peers/<new>.psk` (or re-issue
  the credential). There is no automatic migration and cannot be one — the old
  alias and the issued identity have no recorded relationship, so nothing local
  can work out the new value. The relay fails with the missing path named rather
  than searching for the credential under its former name.

### `users.toml` — operator identities and policies

`users.toml` is the identity file: it names the people and embedded
agents who connect as `@GLOBAL` relay-wide principals. Each
`[[sessions]]` entry declares one principal with a canonical
`session@GLOBAL` id, an optional human-facing `name`, a `policy`
preset reference, and exactly one session-type subtable (`[sessions.ui]`
for TUI operators, `[sessions.pubsub]` for embedded agents).

This file is distinct from `ui.toml`: identity and policy here, surface
preferences there. A missing `users.toml` is fine; an MCP server that
needs an association sets one via `--bundle` / `--session-name`
instead.

The starter template ships one entry: `user@GLOBAL` mapped to the
`operator` policy with a `[sessions.ui]` subtable.

### `ui.toml` — UI-surface defaults

Read-only operational defaults for the interactive surfaces (TUI,
CLI), kept separate from `users.toml`. The starter template is a fully
commented all-defaults file; its two scalar keys are starter examples,
not the whole surface (a `[bindings]` group lives here too — see the
[TUI guide](tui.md#configuring-bindings)):

- `default-bundle` — the bundle the TUI browses by default, and the
  bundle one-shot `agentmux send` uses when `--bundle` is omitted.
  When unset, the TUI falls back to the first available bundle while
  `agentmux send` requires an explicit `--bundle`.
- `color-scheme` — the named built-in color scheme the TUI starts with
  (`default`, `contrast`, `solarized-dark`, `solarized-light`,
  `catppuccin-latte`, `catppuccin-mocha`, `tokyo-night`, `monokai`,
  `gruvbox-dark`, `gruvbox-light`; see the
  [TUI guide](tui.md#theming)). Omit for the default look. An unknown or
  blank name fails at TUI launch and at `agentmux check configuration`
  with the built-ins listed; other `ui.toml` readers skip only the name
  check (a non-string value still fails shared typed TOML parsing as
  malformed `ui.toml`). The Configuration picker (`F6`) can override the
  scheme for a session, or remember a pin in
  `<state-root>/ui-preferences.toml` (machine-written; a pin wins over
  this key at launch until reset from the picker).

A missing `ui.toml` resolves to no configured defaults. This file is
read-only: Agentmux never writes to it.

### `mcp.toml` — MCP server association

Not scaffolded. The operator creates this file when an MCP server
needs to bind to a specific bundle and session: it carries
`bundle_name` and `session_name`, which the MCP server reads at
startup (`src/runtime/association.rs:45-71`). Agentmux never writes
`mcp.toml`; missing files simply resolve through the remaining
precedence tiers. A missing `mcp.toml` does not prevent association;
MCP resolves identity through a four-tier precedence
(`src/runtime/association.rs:164-203`):

- **Bundle**: `--bundle` > injected `AGENTMUX_BUNDLE` > `mcp.toml` >
  `--default-bundle`. A supplied identity which does not resolve to a
  known member is a fault, not a fallback to a lower tier
  (`src/runtime/association.rs:142-145`).
- **Session**: `--session-name` > injected `AGENTMUX_SESSION` >
  `mcp.toml`. A working-directory match against declared member
  directories applies after the bundle resolves, as a separate inference
  step (`src/runtime/association.rs:240-266`,
  [`src/runtime/README.md:14-20`](../../src/runtime/README.md)).

### `bundles/<id>.toml` — one file per bundle

A bundle is a named set of sessions the relay starts together. Each
bundle lives in its own file under `bundles/`, named by the bundle
identifier. The starter template writes a commented-out
`bundles/example.toml` only when no bundles are present
(`src/runtime/starter.rs:115-126`); subsequent edits are yours.

What lives in a bundle file:

- `format-version` — schema version, currently `1`.
- `autostart` — whether the relay starts the bundle on its own
  startup. Default `false`.
- `project-name-from` — optional default project-name derivation rule
  for sessions without an override: `session-directory-basename` or
  `bundle-name`.
- `groups` — group identifiers for collective lifecycle operations
  (`agentmux up --group` / `agentmux down --group`).
- `[[sessions]]` — one entry per session. Each carries:
  - `id` — canonical routing identity.
  - `name` — optional human-facing label.
  - `directory` — the absolute path the session runs from. See
    [Bundle member `directory` semantics](#bundle-member-directory-semantics).
  - `project-name` — optional explicit project identity override;
    beats every derivation rule.
  - `project-name-from` — optional per-session derivation rule
    override; beats the bundle-level rule.
  - `policy` — optional policy preset reference; defaults to the
    `policies.toml` `default` preset.
  - `coder` — optional coder id from `coders.toml`.
  - `coder-session-id` — optional persistent agent session handle;
    ACP selects `session/load` vs `session/new` from it.
  - `[[sessions.environment]]` — the most-specific merge layer,
    overriding bundle and coder entries of the same name.
  - `[sessions.ui]` or `[sessions.pubsub]` — only on a session that
    is not coder-backed.

`{{project-name}}` resolves in precedence order: the session
`project-name` override; else the applicable `project-name-from` rule
(session-level beats bundle-level), where `session-directory-basename`
yields the final segment of the declared directory and `bundle-name`
yields the canonical bundle id; else the directory basename. Project
names admit ASCII alphanumerics plus `-`, `_`, and `.` (excluding the
exact `.` and `..`), with no length cap and no first-character rule, so
dotted and long bundle ids resolve as-is. Derived values are resolved
and validated only when the chosen command template actually uses
`{{project-name}}` — sessions that never mention it load exactly as
before, whatever their basename looks like. A session declaring both
its own `project-name` and `project-name-from` fails load as ambiguous
(a session value above a bundle-only rule simply wins).

A bundle definition only one layer defines is enumerated; a definition
shadowing one of the same identifier in a later layer is enumerated
once, at the path that supplied it
([`src/configuration/paths.rs:90-111`](../../src/configuration/paths.rs)).
A layer can shadow a bundle but cannot remove one — there is no
tombstone. Replacing a set wholesale means shadowing each member
individually.

## Where configuration is *not* stored

The tool repository holds no deployment configuration. Nothing under
`src/`, `data/configuration/`, or any other checked-in path is your
deployment; every file under a configuration root is maintainer-
specific.

This is the test, not a heuristic: would a second maintainer want the
file's contents? For every file under your root the answer is no.
`policies.toml` encodes your lane topology, `users.toml` names you,
`coders.toml` records the coder CLIs you have installed, and bundle
files carry your absolute worktree paths.

The starter templates under `data/configuration/` look like your
configuration but are not: they are scaffolded into your root on first
use (`src/runtime/starter.rs:104-126`) and then they are yours to edit
or replace. Reinstalling the tool does not overwrite them; the
hydration check skips a file that already exists
(`src/runtime/starter.rs:135-141`).

## Configuration root vs state root

The two roots resolve by different rules and answer different questions.
Operators conflate them because both are directories on disk and both
are passed to the same commands; the difference is what lives in each.

The **configuration** root holds your settings. Its resolution tiers
are:

1. `--configuration-directory PATH` (repeatable)
2. `AGENTMUX_CONFIGURATION_DIRECTORY` (colon-separated list)
3. `$XDG_CONFIG_HOME/agentmux`, else `~/.config/agentmux`

The **state** root holds where a relay lives — the relay socket, the
locks, the ready sentinel, the principal store, peer credentials, and
the per-bundle runtime directories. Its resolution tiers are:

1. `--state-directory PATH`
2. `AGENTMUX_STATE_DIRECTORY`
3. `$XDG_STATE_HOME/agentmux`
4. `~/.local/state/agentmux`

Both roots are normalized to absolute paths after resolution — the
**state** root, and every layer of the **configuration** list. A
relative layer supplied by flag or environment is absolutized against
the working directory of the process that resolved it, so it names one
directory rather than re-resolving under each child that inherits it
([`src/runtime/paths.rs`](../../src/runtime/paths.rs)).
Normalization is lexical, not canonicalizing: a symlinked layer stays
the path you named rather than becoming its target.
A blank `AGENTMUX_*` environment value is treated as absent and
resolution falls to the next tier
([`src/runtime/paths.rs:357-365`](../../src/runtime/paths.rs));
empty CLI values and empty elements in a non-blank layer list are
rejected
([`src/configuration/roots.rs:101-129`](../../src/configuration/roots.rs)).

One state root is one relay
([`src/runtime/README.md:77-83`](../../src/runtime/README.md)). Isolating
two deployments means naming two state roots and nothing else does it;
no identifier is inferred from your configuration, your build, or
where you launched from. Selecting a configuration root does not
identify or isolate a relay — `host relay` writes missing starter files
to a defaulted list (`src/runtime/starter.rs:92-128`), so the
configuration root is not read-only to the relay. State root is what
isolates a relay; two relays sharing one configuration root is fine.

Running two relays against one configuration root is fine. Running two
relays against one state root is a conflict. The relay stamps its own
state root into every member it spawns as `AGENTMUX_STATE_DIRECTORY`,
overwriting any operator-declared value. The single overwrite lives
on the spawn path:
[`src/relay/lifecycle.rs:101-108`](../../src/relay/lifecycle.rs)
(`stamp_hosted_bundle`) calls
[`src/configuration/loaders.rs:577-590`](../../src/configuration/loaders.rs)
(`inject_spawn_state_directory`). Routing the stamp through one
chokepoint means a member spawned by any of the three paths — first
startup, `up`/reconcile, or a lazy Pty delivery load — is pointed at
the same relay, and an operator-declared value being overwritten
breaks the rendezvous rather than expressing a preference.

## A worked minimal deployment

One bundle, one coder, one policy, one user. Files live at
`~/.config/agentmux/`. Commands run against the defaulted single layer.

### `coders.toml`

```toml
# One coder: codex, via Tmux.
format-version = 1

[[coders]]
id = 'codex'

[coders.tmux]
initial-command = 'codex'
resume-command = 'codex resume {{coder-session-id}}'
prompt-regex = '(?ms)^›.*\n\s*\n.*$'
prompt-inspect-lines = 3
prompt-idle-column = 2
```

Command templates render per session. The vocabulary is:

| Placeholder | Value |
|---|---|
| `{{coder-session-id}}` | The session's `coder-session-id`; required when it occurs. |
| `{{bundle-session-id}}` | The bare session id from the `[[sessions]]` table (not bundle-qualified); substituted raw. |
| `{{bundle-name}}` | The canonical bundle id from the bundle filename, validated against the shell-safe grammar at load; substituted raw. |
| `{{session-directory}}` | The session's declared `directory`, rendered as a single shell-quoted word so it arrives as one argument. May compose inside a larger unquoted word (see below). |
| `{{project-name}}` | The resolved project name for the session (explicit `project-name`, else the applicable `project-name-from` rule, else the directory basename); substituted raw. |

Placeholders are classified in the original template before substitution;
any other `{name}` or `{{name}}` fails load. This includes the formerly
supported single-brace `{coder-session-id}`: templates using it are
rejected as unknown placeholders and must be updated to
`{{coder-session-id}}`. `{{session-directory}}`
must occupy an unquoted word whose every literal affix character is
shell-literal-safe (ASCII letters and digits plus `-_.:/=,+@%`) and
whose every adjacent placeholder is a grammar-safe variable
(`{{bundle-session-id}}`, `{{bundle-name}}`, `{{project-name}}`, or
another quoted `{{session-directory}}` — never `{{coder-session-id}}`), so forms like
`--dir={{session-directory}}` and
`--mount {{project-name}}:{{session-directory}}` resolve with the
composed word arriving as one argument. A template placing it inside
single or double quotes, adjacent to a quote or escape, affixed with any
other character (glob, expansion, operator, comment, tilde, history, or
caret markers), or in a word that could form a shell assignment (for
example `A={{session-directory}}`) fails load. The previously required
standalone-word form still loads unchanged — composition only accepts
more placements, and every previously valid template renders
byte-identically. Rendering applies to tmux/pty `initial-command`/`resume-command`;
an ACP stdio `command` passes through verbatim and is never rendered.

### `policies.toml`

```toml
format-version = 1
default = 'operator'

[[policies]]
id = 'operator'
description = 'Operator policy with cross-namespace reach.'

[policies.controls]
choose = 'home'
list = 'all'
look = 'all'
raww = 'all'
send = 'all'
updown = 'home'

[policies.controls.new]
peer = 'all'

[policies.controls.change]
psk = 'all'
```

### `users.toml`

```toml
default-session = 'user@GLOBAL'

[[sessions]]
id = 'user@GLOBAL'
name = 'Operator'
policy = 'operator'

[sessions.ui]
```

### `ui.toml`

```toml
# All defaults. Uncomment to set a default bundle.
# default-bundle = 'work'

# Uncomment to select a built-in color scheme.
# color-scheme = 'default'
```

### `relay.toml`

Either present as the all-defaults starter template, or absent. Both
behave identically.

### `bundles/work.toml`

```toml
format-version = 1
autostart = true

[[sessions]]
id = 'agent-a'
name = 'Agent A'
directory = '/home/you/src/work/agent-a'
policy = 'operator'
coder = 'codex'
```

### Start it

```bash
agentmux host relay
```

The defaulted configuration root is `~/.config/agentmux`; the defaulted
state root is `~/.local/state/agentmux`. The relay reads `coders.toml`
and `policies.toml` from the configuration root, registers the
`work` bundle, and starts `agent-a` because `autostart = true`.

## A worked layering example

A shared base plus an R&D variant. The variant sits *ahead* of the base
because the first layer wins.

Layout:

```
~/config/agentmux/         # shared base
  coders.toml
  policies.toml
  users.toml
  bundles/work.toml

~/config/agentmux-rnd/     # R&D variant
  relay.toml               # one-off setting, overrides base
  bundles/scratch.toml     # one-off bundle, no counterpart in base
```

### Base layer

`~/config/agentmux/coders.toml`:

```toml
format-version = 1

[[coders]]
id = 'codex'

[coders.tmux]
initial-command = 'codex'
resume-command = 'codex resume {{coder-session-id}}'
prompt-regex = '(?ms)^›.*\n\s*\n.*$'
prompt-inspect-lines = 3
prompt-idle-column = 2
```

`~/config/agentmux/policies.toml`:

```toml
format-version = 1
default = 'default'

[[policies]]
id = 'default'
description = 'Conservative same-bundle policy.'

[policies.controls]
list = 'home'
look = 'home'
send = 'home'

[[policies]]
id = 'operator'
description = 'Operator policy with cross-namespace reach.'

[policies.controls]
choose = 'home'
list = 'all'
look = 'all'
raww = 'all'
send = 'all'
updown = 'home'
```

`~/config/agentmux/users.toml`:

```toml
default-session = 'user@GLOBAL'

[[sessions]]
id = 'user@GLOBAL'
name = 'Operator'
policy = 'operator'

[sessions.ui]
```

`~/config/agentmux/bundles/work.toml`:

```toml
format-version = 1
autostart = true

[[sessions]]
id = 'agent-a'
name = 'Agent A'
directory = '/home/you/src/work/agent-a'
policy = 'default'
coder = 'codex'
```

### R&D layer

`~/config/agentmux-rnd/relay.toml`:

```toml
# Disable live bundle reconciliation in the R&D relay; bundle
# edits take effect on the next restart, not mid-run.
watch-bundles = false
```

`~/config/agentmux-rnd/bundles/scratch.toml`:

```toml
format-version = 1

[[sessions]]
id = 'agent-scratch'
name = 'Scratch Agent'
directory = '/home/you/rnd/scratch'
policy = 'default'
coder = 'codex'
```

### Invocation

```bash
agentmux host relay \
  --configuration-directory ~/config/agentmux-rnd \
  --configuration-directory ~/config/agentmux
```

Resolution per file:

| File                       | Effective lookup                          |
|----------------------------|-------------------------------------------|
| `coders.toml`              | `~/config/agentmux/coders.toml` (base)    |
| `policies.toml`            | `~/config/agentmux/policies.toml` (base)  |
| `users.toml`               | `~/config/agentmux/users.toml` (base)     |
| `relay.toml`               | `~/config/agentmux-rnd/relay.toml` (R&D)  |
| `bundles/work.toml`        | `~/config/agentmux/bundles/work.toml`     |
| `bundles/scratch.toml`     | `~/config/agentmux-rnd/bundles/scratch.toml` |

`coders.toml`, `policies.toml`, and `users.toml` are not in the R&D
layer, so the lookup falls through to the base. `relay.toml` exists
only in the R&D layer and resolves there. `bundles/` directories
union by identifier (`src/configuration/paths.rs:90-111`); `work` and
`scratch` have distinct identifiers, so both are enumerated.

The relay reports the source of every file it actually loads, so an
edit that lands in the wrong layer is visible immediately. See
[Inspecting which layer won](#inspecting-which-layer-won).

### The environment form

The colon-separated form carries the same order:

```bash
export AGENTMUX_CONFIGURATION_DIRECTORY=~/config/agentmux-rnd:~/config/agentmux
agentmux host relay
```

A path containing `:` cannot be expressed here, and neither can one
that is not valid Unicode — the environment carries text. The
repeatable flag expresses either for your own invocation, but the relay
serializes the list into this same form to stamp it onto each
coder-backed member, so such a layer is a load-time fault for any
bundle with a member to stamp. The error names the layer and which of
the two faults it carries; nothing is substituted or split, because
either would hand the member a path naming a directory the relay never
read. Both stay usable where nothing needs the representation: a bundle
whose members are all coder-less, or a member declaring its own
`AGENTMUX_CONFIGURATION_DIRECTORY`.
Empty elements (leading, trailing, or doubled `:`)
are rejected rather than read as the working directory — reading a
layer from wherever a process was started is a privilege question, not
a convenience (`src/configuration/roots.rs:101-129`).

A supplied list is closed: no root outside it is consulted for any
file, so a typo is an error rather than a silent demotion to a
different deployment. Optional files (`users.toml`, `ui.toml`,
`mcp.toml`) stay optional — closedness governs *which roots are
searched*, not what absence means.

## Bundle member `directory` semantics

`directory` on a `[[sessions]]` entry is **absolute today**. The
loader does not rebase relative paths against any layer: relative
values resolve against the process working directory, which is rarely
what you want. A session running from `~/src/work/agent-a` should
declare it as `/home/you/src/work/agent-a`, not `~/src/work/agent-a`
or `src/work/agent-a`.

This is on the path-base question in `todos/runtime/20`: a per-member
or per-bundle rebase against the configuration layer that supplied
the file would let you write `bundles/work.toml` once and share it
across hosts with different home directories. Today it does not work
that way. Track that todo for the future resolution.

## A worked multi-session shared-worktree example

A single bundle typically hosts multiple sessions that work together
across one or more worktrees. The pattern below mirrors the
"coordinator + lane" topology: a `master` session owns the main
worktree and a `tui` session owns a lane within it, both backed by
the same coder so the operator can switch between them.

### `bundles/myproject.toml`

```toml
format-version = 1
groups = ['dev', 'login']

[[sessions]]
id = 'master'
name = 'GPT (Coordinator)'
directory = '/home/me/src/myproject'
coder = 'codex'
coder-session-id = '00000000-0000-0000-0000-000000000000'

[[sessions]]
id = 'tui'
name = 'GPT (Frontend Engineer)'
directory = '/home/me/src/WORKTREES/myproject/tui'
coder = 'codex'
```

The `groups` field names this bundle's lifecycle groups; `groups`
is bundle-level, not session-level. `agentmux up --group dev`
selects every configured bundle whose `groups` list contains `dev`
and transitions all sessions of each selected bundle, so a
single group tag drives collective lifecycle across multiple bundles
(`src/commands/shared.rs:283-297`). `agentmux down --group dev` tears
the same set back down. The starter `default` policy applies to
both sessions because each `[[sessions]]` entry omits `policy`.

The two sessions split their directories across the main worktree
and a sub-worktree: the `master` session runs from
`/home/me/src/myproject`, and the `tui` session runs from
`/home/me/src/WORKTREES/myproject/tui`. Both share the same
`codex` coder definition, so editing `coders.toml` once reaches
both. With `coder = 'codex'` resolving to the Tmux transport,
`coder-session-id` on `master` selects the Tmux coder's
`resume-command` template over `initial-command`
(`src/configuration/targets/session.rs`). The example's
`resume-command = 'codex resume {{coder-session-id}}'` substitutes the
UUID into the literal `codex resume 00000000-0000-0000-0000-000000000000`
that the relay invokes when it brings the session up. An ACP coder
takes the same field differently — ACP selects `session/load` versus
`session/new` from it — so the field carries per-transport semantics.

A worked example with two layer directories (`shared base + R&D
variant`) is in the layering section above; this section shows the
shape of a single bundle that hosts more than one session in a
multi-worktree project.

## Migrating from `overlay/`

The `overlay/` subdirectory convention is gone. A layer is now an
ordinary configuration root, named on the command line.

**This failure is silent.** An `overlay/` directory simply stops being
consulted; the base configuration below it is valid and loads cleanly,
so nothing errors — the deployment just runs on the files the overlay
used to override. The loader reports only files it actually loads, so
the disappearance is invisible without inspecting the filesystem
directly.

Move the directory to a sibling and name it as a layer ahead of the
base:

```bash
mv ~/config/agentmux/overlay ~/config/agentmux-local
agentmux check configuration \
  --configuration-directory ~/config/agentmux-local \
  --configuration-directory ~/config/agentmux
```

`agentmux check configuration` reports the physical file supplying
each artifact it resolves; see
[Inspecting which layer won](#inspecting-which-layer-won). Use the
report to confirm the moved files are the ones in effect.

## Inspecting which layer won

A shadowed file is present, valid, and entirely inert, which makes an
edit that does nothing the characteristic failure of a layered setup.
`agentmux check configuration` reports the physical file supplying
each artifact it resolves:

```console
$ agentmux check configuration
source coders.toml: /home/you/config/agentmux/coders.toml
source policies.toml: /home/you/config/agentmux/policies.toml
source relay.toml: /home/you/config/agentmux-rnd/relay.toml
source users.toml: /home/you/config/agentmux/users.toml
source bundles/scratch.toml: /home/you/config/agentmux-rnd/bundles/scratch.toml
source bundles/work.toml: /home/you/config/agentmux/bundles/work.toml
ok: scratch
ok: work
checked 2 bundle configuration(s): all valid
```

If the file you edited is not on that list, some earlier layer is
shadowing it. Only artifacts a layer actually supplies are reported,
so an absent optional file simply has no line. The report is written
before validation runs, so it is complete even on a run that fails;
success output goes to stdout, failures to stderr. Pass
`-q`/`--quiet` to suppress the success output — the source report,
the per-bundle lines, and the summary — leaving the exit code and any
failure report.

## Quick reference

### Root resolution tiers

| Tier | Configuration                          | State                       |
|------|----------------------------------------|-----------------------------|
| 1    | `--configuration-directory PATH` (×N)  | `--state-directory PATH`    |
| 2    | `AGENTMUX_CONFIGURATION_DIRECTORY`     | `AGENTMUX_STATE_DIRECTORY`  |
| 3    | `$XDG_CONFIG_HOME/agentmux`            | `$XDG_STATE_HOME/agentmux`  |
| 4    | `~/.config/agentmux`                   | `~/.local/state/agentmux`   |

### Conventions at a glance

| Concern            | Answer                                            |
|--------------------|---------------------------------------------------|
| Layer separator    | `:` (matches `PATH`/`LD_LIBRARY_PATH` conventions)|
| Layer ordering     | first layer wins (search-path semantics, not merge)|
| Bundle directories | union by identifier (no merge, no tombstone)      |
| Schema version key | `format-version = N` (coders, bundles, policies)  |
| `directory` field  | absolute path today; relative resolves against cwd |
| Starter hydration  | applies only to a defaulted list (single layer)   |
| Bundles directory  | `<config-root>/bundles/<id>.toml`                 |
| Inscriptions       | `<state-root>/inscriptions` by default            |
| Relay socket       | `<state-root>/relay.sock`                         |

For runtime flags and runtime artifacts (sockets, locks, ready
sentinel, systemd unit), see the
[operations guide](operations.md). For the implementation details of
the layer list and the lookup, see
[`src/configuration/README.md`](../../src/configuration/README.md) and
[`src/runtime/README.md`](../../src/runtime/README.md).
