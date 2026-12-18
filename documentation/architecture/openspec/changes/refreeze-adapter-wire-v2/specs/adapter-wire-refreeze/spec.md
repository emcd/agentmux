## ADDED Requirements

### Requirement: Wire profile tag retired in re-frozen v2

The re-frozen v2 wire SHALL NOT carry an adapter profile/dialect
declaration: `adapter.handshakeHello` SHALL NOT include
`adapter_profile`, and a hello carrying it SHALL refuse as a typed
framing failure. No permissive dual parse exists. `protocol_major`
remains 2 with the existing minor-window negotiation.

#### Scenario: Hello without profile binds
- **WHEN** an adapter completes the re-frozen handshake with no profile field
- **THEN** bind proceeds on version/limits negotiation alone (the supervisor pins launch identity from the trusted registration, never from hello text)

#### Scenario: Hello with retired tag refuses
- **WHEN** a hello carries `adapter_profile`
- **THEN** binding refuses typed and the child is terminated (never a permissive fallback)

### Requirement: One closed look entry-kind vocabulary

Every look response entry SHALL carry `kind` from the single closed
vocabulary {text, user, agent, cognition, invocation, update} with
identical semantics for every sender. Producers SHALL emit only kinds
they genuinely hold; fictitious kinds are conformance failures.
Unknown kinds SHALL refuse as typed framing failures. Kind-specific
structured data rides `entry_meta` as an opaque object.

#### Scenario: Terminal adapter emits text only
- **WHEN** a pty/tmux adapter answers look with rendered terminal lines
- **THEN** entries carry kind `text` and bind/validate identically to any other sender (no dialect declaration anywhere)

#### Scenario: Structured kinds without a tag
- **WHEN** an ACP adapter answers look with user/agent/invocation entries
- **THEN** the same response shape validates with no profile negotiated (kinds are per-entry data, not binding state)

### Requirement: Generic choice correlation

`adapter.requestChoice` SHALL route on the binding triple plus
`correlation_id` only. Native request identifiers (including ACP ids)
SHALL NOT appear as wire routing fields; the adapter SHALL map
correlation to native ids locally. Audit linkage MAY ride the opaque
`details` value and SHALL never route or authorize.

#### Scenario: Choice without native id on the wire
- **WHEN** an ACP adapter raises a choice for its agent
- **THEN** the relay correlates on binding+correlation_id while the adapter alone holds the native id mapping

### Requirement: ACP lifecycle contained in the ACP adapter

The ordered ACP lifecycle SHALL run inside the ACP adapter only:
initialize, session select/persist, prompt-capability gate,
prime-waits, and single-flight. The wire SHALL expose only neutral
lifecycle events, and non-ACP adapters SHALL NOT be required to
implement, dummy, or acknowledge ACP lifecycle steps.

#### Scenario: Terminal adapter lifecycle is neutral
- **WHEN** a tmux/pty adapter reports ready/degraded/failed
- **THEN** the supervisor acts on the neutral events with no ACP lifecycle semantics inferred

### Requirement: Execution profiles and adapter registrations

Operator configuration SHALL consist of `profiles/<id>.toml`
execution profiles (filename stem is the id) and an `adapters.toml`
registry of named registrations (absolute executable path xor
builtin shipped name, declared argument keys, protocol major).
A profile SHALL name its adapter registration and carry harness argv
templates, env layers, and namespaced `[arguments]` validated at
load against the registration's declared keys. Owner-reserved keys
(target, binding, containment, protocol flags) SHALL refuse.

#### Scenario: Profile resolves through the registry
- **WHEN** a member references profile `alpha` naming registration `pty-main`
- **THEN** preflight resolves the whole chain into one immutable launch record before any spawn

#### Scenario: Unknown registration refuses naming it
- **WHEN** a profile names a registration absent from `adapters.toml`
- **THEN** load/preflight refuses typed, naming the missing registration (never a PATH fallback)

### Requirement: Legacy coder normalization without silent spawning

Existing `coders.toml` entries and `member.coder` references SHALL
normalize into adapter-less execution profiles with byte-identical
in-process driver behavior. The same id defined in both `coders.toml`
and `profiles/` SHALL reject as ambiguous. Normalization SHALL NEVER
assign an adapter to a legacy profile.

#### Scenario: Legacy coder loads unchanged
- **WHEN** a bundle loads a pre-existing coders.toml with no profiles/ directory
- **THEN** members resolve to adapter-less profiles and delivery uses the in-process drivers exactly as before

#### Scenario: Dual definition refuses
- **WHEN** one id exists in both coders.toml and profiles/
- **THEN** load refuses naming the ambiguous id

### Requirement: Single payload owner at activation

Cutover SHALL flip deterministically: a supervised target's payload
SHALL be owned by exactly one delivery owner at a time (adapter
instance xor in-process transport), gated on the supervisor-pipe
traffic follow-on, the may-daemonize fence paths, migration
coverage, and cross-binary conformance including the skew/refusal
matrix.

#### Scenario: No shadow spawn at activation
- **WHEN** a supervised target activates
- **THEN** the in-process transport startup is suppressed for that target (one payload/delivery owner, never both live)
