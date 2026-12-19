## ADDED Requirements

### Requirement: Execution profiles and adapter registrations

Operator configuration SHALL consist of `profiles/<id>.toml` execution
profiles (filename stem is the profile id) and an `adapters.toml`
registry of named registrations. A registration SHALL name exactly
one launch source — an absolute `executable` path xor a `builtin`
shipped name — plus its protocol-major and declared argument keys.
A profile SHALL carry exactly one transport subtable (orthogonal to
the exactly-one-of-tmux/acp/pty rule) and MAY name one registration
via `adapter`, with namespaced `[arguments]` entries. Registry
entries SHALL NOT shadow a shipped builtin name; builtin names
resolve to packaged sibling binaries by install-dir discovery,
never PATH. Specs SHALL NOT name particular adapter executables.

#### Scenario: Profile parses with registration and arguments
- **WHEN** a profile file declares `adapter = "pty-main"` with `[arguments]` entries and a `[pty]` subtable
- **THEN** the validated profile carries the transport configuration, the registration name, and the arguments alongside each other

#### Scenario: Adapter-less profile keeps the in-process path
- **WHEN** a profile declares no `adapter`
- **THEN** delivery uses the in-process driver exactly as before (no behavior change)

### Requirement: Preflight resolution and legacy normalization

Load SHALL resolve member → profile ID → adapter name → trusted
registration into one immutable launch record (resolved executable,
validated arguments) before any spawn. Unknown registrations,
unknown or owner-reserved `[arguments]` keys, missing required
declared keys, protocol-major skew, and resolved paths that are
missing or non-executable SHALL refuse at load with typed errors
naming the offending name/path/key. Existing `coders.toml` entries
and `member.coder` references SHALL normalize into adapter-less
profiles with byte-identical in-process behavior; normalization
SHALL NEVER assign an adapter. The same id defined in both
`coders.toml` and `profiles/` SHALL refuse as ambiguous.

#### Scenario: Unknown registration refuses naming it
- **WHEN** a profile names a registration absent from `adapters.toml`
- **THEN** loading refuses typed, naming the missing registration (never a PATH fallback)

#### Scenario: Reserved argument key refuses
- **WHEN** a profile `[arguments]` table carries an owner-reserved key (target, binding, containment, protocol, or executable selection)
- **THEN** preflight refuses naming the reserved key

#### Scenario: Legacy coder loads unchanged
- **WHEN** a bundle loads a pre-existing coders.toml with no profiles/ directory
- **THEN** members resolve to adapter-less profiles and delivery uses the in-process drivers exactly as before

#### Scenario: Dual definition refuses
- **WHEN** one id exists in both coders.toml and profiles/
- **THEN** load refuses naming the ambiguous id

### Requirement: Supervisor-routed delivery for supervised profiles

Targets whose profile carries a registration SHALL NOT launch
an adapter process before activation (superseded at activation
by `add-supervisor-pipe-activation`, which flips generation
build to the exclusive wire branch): until that flip landed
such a target SHALL be served by its in-process driver exactly
as an adapter-less target is. Registry, preflight, and
the Transports-owned constructor remain available, and the
lifecycle host is exercised only through isolated tests. At
activation the target SHALL be served through supervisor-managed
generations: the relay SHALL construct the launch via the
constructor fed by the preflight launch record, bind through the
versioned handshake, gate every replacement generation on a
positive out-of-band cessation proof, and persist resume through
the supervisor store — with in-process transport startup
suppressed for that target (exactly one payload owner, never
both). Launch identity SHALL derive from the trusted
registration, never from hello text.

#### Scenario: Pre-activation builds in-process only, never shadow-spawns
- **WHEN** a send addresses a target whose profile names a registration before activation
- **THEN** exactly one payload owner serves it (the in-process driver) and no adapter process is launched for it

#### Scenario: At activation, replacement waits for fence proof
- **WHEN** a bound generation must be replaced (respawn, retire)
- **THEN** no replacement generation publishes until the supervisor observes cessation of the superseded generation (negative fence fails stopped, never certifies)

### Requirement: Transports own adapter construction mapping

The transports module SHALL expose one per-target constructor from
the preflight launch record plus merged operator configuration to
`AdapterSupervisorConfig`: ACP implements the acp mapping, Pty
implements the pty+tmux mappings. The relay SHALL call the
constructor and SHALL NOT import adapter-side construction. Args
combine supervisor-added target/executable flags with the validated
profile arguments and mapping bodies' argv; env merges the
coder/bundle/session layers; timeout bounds come from relay
delivery configuration. The dispatcher SHALL set
`payload_sweep_required` for tmux/pty kinds after mapping
composition, so no builder composition can drop it.

#### Scenario: Constructor feeds the supervisor
- **WHEN** the relay launches a supervised target
- **THEN** the supervisor config carries the resolved executable, the validated profile arguments, merged env, and relay timeout knobs (no adapter-side types cross the boundary)

#### Scenario: Sweep flag survives composition
- **WHEN** a tmux/pty mapping builds the launch config through its builder
- **THEN** the resulting config carries `payload_sweep_required = true`

### Requirement: Typed launch and wire failures reach senders

Launch and wire failures SHALL surface to senders as typed terminal
outcomes through the existing non-delivery receipt path (never
silent drops, never unwired panics): spawn refusal, bind refusal,
handshake timeout, and wire failures alike. A launch that fails before
any child wire exists SHALL originate the typed failure locally
in supervisor shape.

#### Scenario: Dead executable path fails typed at first use
- **WHEN** a configured adapter executable fails to spawn at delivery time (race with uninstall after a passing load check)
- **THEN** the sender receives a typed launch failure naming the target (not a hang, not a bare I/O error)

### Requirement: Payload sweep as cleanup evidence, never certification, for daemonizing deployments

The supervisor SHALL NOT certify Positive for may-daemonize
deployments (tmux, pty) on sweep evidence: a ppid-chain sweep can
kill every candidate it captured, but it cannot prove the full
effect set — a helper may have launched a payload and exited
between scans, reparenting it beyond any later walk while the
root stays alive. The supervisor SHALL enumerate the candidate
payload set by ppid-chain walk rooted at the adapter pid BEFORE
the first fence signal (assemble-time capture retained and
unioned thereafter), SHALL SIGKILL each live candidate by direct
pid (never the group), post-order, with identity pinned through
the signal, and SHALL use sweep quiet only as cleanup evidence.
Every such fence resolves the downgrade (FailedStop plus the
unswept set recorded) until owner-held containment through
reparenting exists at the activation gate.

#### Scenario: Known daemonized payload is swept, verdict still downgrades
- **WHEN** a tmux-server payload setsids out of the group and closes inherited fds while the leader is reaped
- **THEN** the sweep SIGKILLs the captured daemon by pid (cleanup evidence) and the fence still withholds Positive (FailedStop; recovery is operator cleanup plus restart)

#### Scenario: Post-bind intermediate payload is never certified over
- **WHEN** a tracked helper launches an fd-less separate-group fixture after binding and exits, reparenting it to init while the adapter root stays alive
- **THEN** retirement returns Negative with the fixture left live for operator cleanup (no Positive while any payload may live unaccounted)

#### Scenario: Sweep bound expiry fails closed
- **WHEN** the quiet window never completes within the teardown bound
- **THEN** the verdict resolves Uncertain and the slot fails stopped (no Positive, no silent retry)

### Requirement: Downgrade with restart recovery where sweep cannot prove

The supervisor SHALL withhold Positive where the sweep is
unavailable (no process enumeration) or inconclusive, record
FailedStop plus a typed event naming the unswept payload set, and
SHALL NOT certify the old generation on any later evidence under
the same supervisor: recovery is operator cleanup plus supervisor
restart (fresh currency makes no claim about the orphan).
Unreachable SHALL NOT count as ceased; a negative fence SHALL
fail stop.

#### Scenario: Unsweepable platform fails stopped with a typed event
- **WHEN** a may-daemonize target fences on a platform without payload enumeration
- **THEN** the slot lands FailedStop with a typed unswept-payload event instead of a Positive, and stays there until operator cleanup and restart
