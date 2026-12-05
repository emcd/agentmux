## MODIFIED Requirements

### Requirement: Policy Admission Snapshot

Authorization policy governing whether an entry may be admitted SHALL be
evaluated **once, at admission**. The admission decision SHALL NOT be
re-evaluated at `peek` or `ack` time.

A policy change SHALL be **prospective only**: it governs entries admitted
after the change and has no effect on entries already sitting in a mailbox,
whether or not they have been peeked.

Admission is evaluated against the current published configuration
snapshot and generation under shared serialization: the admission span
reads the snapshot in force at admission time, never a stale preparation.
A publication that supersedes a pending (not finally admitted) entry
marks it stale by generation; dequeue revalidates it under the same
protocol and rejects it once through its original typed
response/reply continuation only when validity actually lapsed.
Generation mismatch alone is not a rejection reason. No later
publication sweeps, purges, or policy-re-authorizes committed entries;
ordinary hosting teardown on a valid transition still applies, and
committed entries are never replayed into replacement targets.

#### Scenario: An admitted entry survives a later policy tightening

- **GIVEN** an entry was admitted under a policy that permitted it
- **WHEN** the bundle's authorization policy changes to forbid that class of
  entry
- **THEN** the already-admitted entry remains `queued` and deliverable
- **AND** it is not purged, blocked, or re-authorized on account of the
  policy change

#### Scenario: A policy change governs only future admissions

- **WHEN** a bundle's authorization policy changes
- **THEN** a new send request is evaluated against the policy in effect at
  final admission
- **AND** no previously admitted mailbox entry is re-evaluated

#### Scenario: Sweep never terminalizes mailbox members

- **WHEN** a publication commits while admitted entries sit in a mailbox
- **THEN** the sweep does not terminalize, purge, or re-authorize them
- **AND** member terminalization stays with the guard and acknowledgment
  evidence order under the frozen transport clauses

#### Scenario: Pending entry revalidated after publication

- **WHEN** a publication supersedes the snapshot a pending entry prepared
  against
- **AND** the entry reaches final admission afterwards
- **THEN** it is evaluated against the current snapshot and generation
- **AND** it is rejected once through its original continuation only if
  validity lapsed under the new snapshot

#### Scenario: Committed entry survives publication

- **WHEN** an entry was committed before a publication
- **THEN** the publication does not revoke, purge, or re-authorize it
- **AND** it proceeds under the authorization ordering in force at its
  admission
- **AND** this promises no survival through a valid hosting
  transition's ordinary target teardown, nor replay into replacement
  targets
