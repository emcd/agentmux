## ADDED Requirements

### Requirement: Adapter-owned resolver types replace the relay close-over

The ACP adapter tree SHALL NOT import `crate::transports`, `crate::relay`, `crate::mcp`, `crate::tmux`, or `crate::pty`. Choice resolution inside the adapter SHALL close over adapter-owned resolver types whose outcome taxonomy is field-for-field the frozen `ChoiceMade` taxonomy (Chosen with option and decider; Cancelled with decider, namespaced reason code, optional reason; the five reason codes including `busy_already_pending`). A mapping test SHALL assert taxonomy equivalence without shared types.

#### Scenario: New tree carries no relay import

- **WHEN** the delivery-protocol boundary lint runs over the new adapter tree
- **THEN** any import of relay, MCP, transport, tmux, pty, or in-process ACP transport modules fails the gate

#### Scenario: Cancelled taxonomy crosses without shared types

- **WHEN** the relay resolves a choice as Cancelled with a reason code
- **THEN** the adapter-side outcome carries exactly the same code and decider shape through adapter-owned types, asserted by the mapping test

### Requirement: Stub-agent test hook shares the launch path

The adapter SHALL accept its agent child command through the same launch flags in test and production (mirroring the reference `--executable` pattern), so a scripted ACP-agent stub and a real agent are indistinguishable to the adapter. The stub SHALL live in the conformance tree under QA ownership; every stub script SHALL cite its requirement and capability with narrow Limit wording.

#### Scenario: Stub child drives a real adapter path

- **WHEN** a scripted stub permission arrives mid-turn
- **THEN** the adapter raises a genuine `requestChoice` frame and resolves the turn on the wire outcome, masking no adapter obligation
