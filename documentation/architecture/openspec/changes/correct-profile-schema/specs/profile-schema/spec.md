## ADDED Requirements

### Requirement: Corrected profile schema

An execution profile SHALL consist of an adapter registration name, a generic `[arguments]` table validated against the registration's declared keys, and `[[environment]]` layers, at format-version 2. The relay SHALL NOT define transport subtables (`[tmux]`/`[acp]`/`[pty]`) in profiles and SHALL refuse a retired subtable, a version-1 profile, or a missing registration with an actionable migration error. No dual parser SHALL be retained.

#### Scenario: Retired subtable refuses with migration guidance
- **WHEN** a profile carries a `[tmux]` subtable
- **THEN** load fails naming the retired shape and directing the operator to move its fields into `[arguments]` as declared registration keys

### Requirement: Registration contracts are trusted declarations

A registration SHALL declare its argument keys, required keys, per-key template kinds, any conditional fresh/resume bindings, optional arguments, required `payload-format`, and payload-sweep policy (absent fails closed to may-daemonize). The relay SHALL NOT infer dialect, framing, or containment from registration names or session kinds.

#### Scenario: Undeclared payload format refuses
- **WHEN** a registration omits `payload-format`
- **THEN** registry load refuses naming the missing contract

### Requirement: Arguments render once per member

At bundle-member resolution the relay SHALL compile a per-member launch record: conditional sources select by native-session-handle presence before expansion, then each effective argument renders by its declared kind — scalar raw substitution within one argv value, command placement/quoting grammar, or literal passthrough — single-pass with substituted bytes never rescanned. Launch SHALL consume the resolved pairs verbatim and SHALL NOT re-expand. Unknown or missing active placeholders SHALL refuse with session and argument-key attribution.

#### Scenario: Two sessions sharing one profile compile different records
- **WHEN** two sessions reference one template-bearing profile
- **THEN** each member's launch record carries its own expanded values, a fresh member takes the fresh source, a resume member takes the resume source, and literal-kind brace text passes through byte-for-byte

#### Scenario: Bypass-render mutant is caught
- **WHEN** rendering is skipped so literal `{{...}}` placeholders would reach adapter argv
- **THEN** the expanded-argv acceptance pin fails

### Requirement: Generic adapter target and arguments-only launch

A profile-resolved member SHALL carry the generic adapter target. Launch argv SHALL consist exactly of the compiled `--key value` pairs, once each, with no relay-side kind composition and no last-wins overrides. Every adapter election SHALL install the bounded pending queue. List SHALL report transport `adapter` with the registration identity where authorized.

#### Scenario: Third-party registration works without relay dialect knowledge
- **WHEN** a registration declares only its own keys, template kinds, and payload format
- **THEN** a profile naming it launches through the generic path with no relay-side adapter-specific parsing

### Requirement: Payload environment channel

The merged member environment SHALL reach the payload on the reserved `AGENTMUX_PAYLOAD_ENV_JSON` channel as a JSON object, SHALL NOT be templated, SHALL NOT be placed in CLI arguments or logs, and SHALL be consumed and stripped by shipped adapters before spawning payloads.

#### Scenario: Payload sees the merged environment
- **WHEN** a supervised member's profile declares an environment entry
- **THEN** the payload process observes it, and the channel variable itself is absent from the payload environment

### Requirement: Startup disposition inscriptions and inventory

Every attempted member SHALL leave one durable `relay.startup.member` inscription with its terminal disposition (elected, adopted, ready, failed, blocked, aborted) and typed cause on failure. Each startup/reconcile pass SHALL close with a `relay.startup.inventory` record reconciling ready + failed + held + deferred against the configured membership; any gap SHALL also emit `relay.startup.inventory_mismatch`.

#### Scenario: A member that does not serve is always accounted
- **WHEN** a supervised bring-up fails, is held, or is blocked by custody
- **THEN** the inscription log names the member, its disposition, and the typed cause without log forensics

### Requirement: Opt-in journal mirror

With `--journal-sink`, startup-family inscriptions SHALL mirror as native journal datagrams. Mirror failure SHALL be bounded (counted, reported once into the durable log) and SHALL never gate startup or replace the authoritative inscriptions.

#### Scenario: Sink absent stays observable and harmless
- **WHEN** the journal socket is absent at configure time
- **THEN** the relay inscribes `relay.journal_sink.unhealthy`, keeps serving, and list remains answerable
