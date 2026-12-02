# mcp-tool-surface Specification

## Purpose
The MCP tool inventory and the per-tool request/response contracts surfaced to
MCP clients, including the credential-administration meta-tools, whose CLI
counterparts are specified here rather than in `cli-surface`. Each advertised
tool carries its own requirement; this Purpose does not enumerate them, and the
authoritative inventory is the set of advertisement requirements below together
with the exact-set assertion in the tool-catalog integration test. What the spec
governs in common across those tools: tool-set stability, admitting no temporary
aliases and no advertisement of a shape a rename has superseded; canonical error
taxonomy passthrough, where a validation decidable without privileged state
precedes authorization denials while one requiring a protected lookup follows
them, so that a denial discloses nothing; list namespace selectors; sender
identity inferred from MCP association, with caller-supplied identity fields
rejected; and `relay_unavailable` fallback semantics when the bundle relay is
unreachable.
## Requirements
### Requirement: Advertise MCP list meta-tool

MCP tool inventory SHALL advertise top-level meta-tool `list`. The
relocked pre-stable MCP surface uses `list.principals` with no
compatibility alias for the prior `list.sessions` shape, so the prior
shape SHALL NOT be advertised.

#### Scenario: Advertise relocked list meta-tool

- **WHEN** an MCP client enumerates available tools
- **THEN** tool inventory includes `list`
- **AND** does not include `list.sessions`

### Requirement: Advertise MCP send tool

MCP tool inventory SHALL advertise top-level tool `send`.

#### Scenario: Include send in tool inventory

- **WHEN** an MCP client requests the tool catalog
- **THEN** catalog includes `send`

### Requirement: MCP Help Tool

The system SHALL expose a read-only MCP tool named `help` that returns
tool/command discovery metadata and JSON argument schemas.

`help` SHALL support query modes:

- no query (or `query="agentmux"`) returns namespace-level tool inventory
- `query="list"` returns list meta-tool command catalog
- `query="list.principals"` returns exact `list` command argument schema and
  invoke shape, including optional `namespace` and `relay`
- `query="list.namespaces"` returns exact `list` command argument schema and
  invoke shape, including optional `relay`
- `query="list.relays"` returns exact empty argument schema and invoke shape
- `query="list.decisions"` returns exact `list` command argument schema and
  invoke shape for listing pending decisions
- `query="send"` or `query="look"` or `query="raww"` returns exact tool
  argument schemas and invoke shapes
- `query="choose"` returns the `choose` tool argument schema and invoke shape

Unknown help queries SHALL fail fast with `validation_invalid_params`.

#### Scenario: Return namespace inventory with no query

- **WHEN** an MCP client calls `help` without `query`
- **THEN** the response includes namespace-level tool inventory
- **AND** includes `list`, `help`, `look`, `send`, `raww`, and `choose`

#### Scenario: Return list meta-tool command catalog

- **WHEN** an MCP client calls `help` with `query="list"`
- **THEN** the response lists supported `list` commands
- **AND** includes `list.principals`
- **AND** includes `list.namespaces`
- **AND** includes `list.relays`
- **AND** includes `list.decisions`

#### Scenario: Return list.principals argument schema

- **WHEN** an MCP client calls `help` with `query="list.principals"`
- **THEN** the response includes JSON schema for command-scoped `args`
- **AND** the schema includes optional string fields `namespace` and `relay`
- **AND** includes canonical invoke shape with top-level tool `list`
- **AND** includes `command="principals"`

#### Scenario: Return list.namespaces argument schema

- **WHEN** an MCP client calls `help` with `query="list.namespaces"`
- **THEN** the response includes JSON schema for command-scoped `args`
- **AND** the schema includes optional string field `relay`
- **AND** includes canonical invoke shape with top-level tool `list`
- **AND** includes `command="namespaces"`

#### Scenario: Return list.relays argument schema

- **WHEN** an MCP client calls `help` with `query="list.relays"`
- **THEN** the command-scoped `args` schema contains no properties
- **AND** includes canonical invoke shape with top-level tool `list`
- **AND** includes `command="relays"`

#### Scenario: Return list.decisions argument schema

- **WHEN** an MCP client calls `help` with `query="list.decisions"`
- **THEN** the response includes JSON schema for command-scoped `args`
- **AND** includes canonical invoke shape with top-level tool `list`
- **AND** includes `command="decisions"`

#### Scenario: Return choose tool argument schema

- **WHEN** an MCP client calls `help` with `query="choose"`
- **THEN** the response includes JSON argument schema for the `choose` tool
- **AND** includes canonical invoke shape

#### Scenario: Advertise help tool

- **WHEN** an MCP client enumerates available tools
- **THEN** the system includes `help`

### Requirement: Manual Bundle Configuration

The system SHALL treat bundle definitions as operator-managed configuration
and SHALL NOT expose MCP tools that mutate bundle configuration.

#### Scenario: Exclude configuration mutation tools from MCP surface

- **WHEN** an MCP client enumerates available tools
- **THEN** tool list excludes bundle mutation operations

### Requirement: Recipient Listing Contract

`list` with `command="principals"` SHALL return bundle principal listing
payloads.

Successful responses SHALL always use the aggregate shape, regardless of the
`namespace` selector:

- `schema_version`
- `bundles[]` (array of canonical bundle objects)

A relay-wide `GLOBAL` bundle view SHALL always be appended to `bundles[]` as the
final entry, regardless of the requested `namespace` (so a home-bundle or
named-bundle request returns the resolved bundle followed by the `GLOBAL` view;
a `namespace="GLOBAL"` request returns only the `GLOBAL` view).

Each `bundles[]` entry SHALL include:

- `id`
- `state` (`up`|`down`)
- `startup_health` (`healthy`|`degraded`) (required when `state=up`;
  omitted when `state=down`)
- `state_reason_code` (required when `state=down`; omitted when `state=up`)
- `state_reason` (optional)
- `startup_failure_count` (required integer)
- `recent_startup_failures` (required array; may be empty)
- `principals[]`

Each `principals[]` entry SHALL include:

- `id`
- `name` (optional)
- `transport` (a session type as specified by `Session Type Taxonomy`)

Each `recent_startup_failures[]` entry SHALL include:

- `session_id`
- `transport` (a session type as specified by `Session Type Taxonomy`)
- `code`
- `reason`
- `timestamp`
- `sequence`
- optional `details`

If requester identity is valid and policy denies relay-handled list access, MCP
SHALL return `authorization_forbidden` and SHALL NOT return a successful list
payload.

#### Scenario: Include startup health and startup-failure fields in successful list payload

- **WHEN** `list` with `command="principals"` succeeds for one bundle
- **THEN** each `bundles[]` entry includes required startup health/state fields
- **AND** includes required startup failure history fields

#### Scenario: Append GLOBAL view regardless of selector

- **WHEN** `list` with `command="principals"` succeeds for a single bundle
- **THEN** the response `bundles[]` includes the resolved bundle
- **AND** appends a final `GLOBAL` bundle view

#### Scenario: Omit startup health for down state

- **WHEN** a `bundles[]` entry state is `down`
- **THEN** that entry omits `startup_health`
- **AND** includes required `state_reason_code`

#### Scenario: Deny list request with authorization_forbidden

- **WHEN** requester identity is valid
- **AND** policy denies list visibility for requester
- **THEN** MCP returns `authorization_forbidden`
- **AND** does not return successful `bundles[]` output

### Requirement: Send Target Selection

Send target identifiers SHALL be:

- bundle member session id
- UI session id (where UI routing is supported)

Configured session `name` values and display-name aliases are not canonical send
target identifiers and SHALL NOT be relay-routed.

If one token matches both a bundle member `session_id` and UI session id, the
bundle member `session_id` interpretation SHALL win.

`send` SHALL NOT accept any transport-scoped timeout override payload field.
Delivery patience is relay configuration, not a per-call or per-coder surface:
the `[delivery]` keys in `relay.toml` (see the `runtime-bootstrap` capability's
`Relay Configuration File` requirement) are the only timeout surfaces.

This mirrors the `cli-surface` capability's `Send Timeout Override Flags by
Transport` requirement, and deletes the same per-coder timeout keys this
requirement previously enumerated — `[coders.<id>.acp].prime-timeout-ms`,
`[coders.<id>.pty].prime-timeout-ms`, `[coders.<id>.tmux].prime-timeout-ms`, and
`[coders.<id>.tmux].readiness-timeout-ms` — because how long a delivery may wait
is a property of the relay's patience rather than of any coder.

Adding a delivery-patience key SHALL NOT be read as licence to add a per-call
override for it. The no-per-call-override property is the invariant this
requirement states; the enumeration of keys is incidental to it and SHALL be kept
current, so that "the only timeout surfaces" remains a true statement rather than
a stale one. The enumeration SHALL be reconciled against the authoritative
descriptor lists in the `addressing-routing` capability's `Bundle Membership
Configuration` requirement and the `runtime-bootstrap` capability's `Relay
Configuration File` requirement, rather than extended only with the key a change
happens to introduce.

The pre-existing `quiescence_timeout_ms` payload field was retired by the
`tmux-wedge-detection` proposal; the pre-existing `acp_turn_timeout_ms` payload
field was retired by `establish-delivery-commit-contract`. Both fields are
rejected by the MCP server as unknown. Alpha defaults apply: the rejection is a
generic unknown-field error; the server is NOT required to name a replacement.
Operators who hit the rejection consult the changelog.

`send` SHALL fail fast on a transport-incompatible timeout field with
`validation_invalid_timeout_field_for_transport`. With no transport-scoped
timeout override fields, this validation class is reserved for a future
per-call override, if one is ever reintroduced.

`send` authorization scope SHALL follow requester policy control:

- `home`
- `all`

#### Scenario: Reject non-canonical configured-name token for explicit send target

- **WHEN** `send` targets a configured session `name` token
- **THEN** the tool returns `validation_unknown_target`

#### Scenario: Resolve overlap token as bundle member session_id

- **WHEN** one explicit target token matches both bundle member `session_id` and
  UI session id
- **THEN** the token is interpreted as bundle member `session_id`

#### Scenario: Reject retired tmux timeout payload field

- **WHEN** `send` request payload includes `quiescence_timeout_ms` (a field
  that does not exist)
- **THEN** the tool rejects the field as unknown

#### Scenario: Reject retired ACP timeout payload field

- **WHEN** `send` request payload includes `acp_turn_timeout_ms` (a field
  that does not exist)
- **THEN** the tool rejects the field as unknown

#### Scenario: No payload field bounds how long a delivery waits

- **WHEN** a caller wants to change how long a delivery waits for a target to
  become ready
- **THEN** no payload field and no configuration key offers that control,
  because the wait is unbounded by design
- **AND** `send` accepts no per-call timeout override of any kind

### Requirement: Sender Identity Inference

`send` SHALL infer sender identity from the MCP server's configured session
association and SHALL NOT require a sender identity in request payloads.

Association/socket-driven requester identity SHALL be authoritative for
principal identity.
Caller-supplied sender-like payload fields SHALL NOT override that principal.

#### Scenario: Infer sender session identity

- **WHEN** a caller invokes `send`
- **THEN** the system resolves sender identity from MCP server association
- **AND** uses that sender session identity for delivery metadata

#### Scenario: Reject send on unassociated server

- **WHEN** the MCP server instance has no bundle+session association
- **THEN** the system rejects the `send` request with
  `validation_unassociated_server`

### Requirement: Send Response Contract

`send` SHALL return a response containing:

- `schema_version`
- `request_id` (when provided by caller)
- `requester_session`
- `sender_display_name` (optional)
- `results` (per-target entries)

`bundle_name` is retired from send responses; bundle context is recoverable
from the `requester_session` suffix.

Each per-target result SHALL include:

- `target_session`
- `message_id`
- `outcome` = `queued`

#### Scenario: Return accepted outcome for send request

- **WHEN** a caller invokes `send`
- **THEN** per-target outcomes are `queued`

#### Scenario: Return empty results for zero effective recipients

- **WHEN** a caller invokes `send`
- **AND** effective target resolution yields zero recipients
- **THEN** the response includes `results=[]`

### Requirement: Error Object Contract

Tool failures SHALL return a structured error object with:

- `code`
- `message`
- `details` (optional object)

The system SHALL use stable machine-readable error codes.

For `authorization_forbidden`, `details` SHALL include:

- required:
  - `capability`
  - `requester_session`
  - `bundle_name`
  - `reason`
- optional:
  - `target_session`
  - `targets`
  - `policy_rule_id`

A validation failure that is decidable without privileged state SHALL be
returned before authorization denials. This covers request schema and field
format, mutually exclusive options, association state, and any check resolvable
from the request together with the requester's own authenticated identity.

A validation that is decidable only by reading a store or resource the
authorization denial protects SHALL follow authorization instead. Returning such
a failure to an unauthorized caller would disclose whether the named resource
exists, which is precisely what the denial withholds; an unauthorized caller
SHALL receive `authorization_forbidden` whether or not the referenced resource
exists. Where a tool's own requirement names which of its checks are
store-backed, that classification governs for that tool.

Every relay-backed tool (`list` principals/namespaces/relays/decisions, `send`,
`look`, `raww`, `choose`, `updown`, `new`, `change`, `drop`) requires the MCP
server to be associated with a bundle and session. A call on an unassociated
server (one that holds no relay stream) SHALL be rejected before any relay
contact with a validation-shaped error coded `validation_unassociated_server`,
whose `details` SHALL carry a canonical `reason` of `unassociated_server` and a
`remedy` naming the command that starts an associated server. `help` is the sole
association-independent tool and SHALL remain callable regardless of
association.

#### Scenario: Reject relay-backed tool on unassociated server

- **WHEN** any relay-backed tool is invoked on an MCP server with no
  bundle+session association
- **THEN** the tool returns error code `validation_unassociated_server`
- **AND** `details` include `reason = "unassociated_server"` and a `remedy`
  string

#### Scenario: Unknown bundle error

- **WHEN** a caller references a bundle that does not exist
- **THEN** the tool returns error code `validation_unknown_bundle`
- **AND** includes a human-readable message

#### Scenario: Unknown target error

- **WHEN** `send` targets a token that is not a canonical send target identifier
- **THEN** the tool returns error code `validation_unknown_target`
- **AND** includes a human-readable message

#### Scenario: Return canonical authorization denial schema

- **WHEN** request is valid/resolved but denied by policy
- **THEN** the tool returns `authorization_forbidden`
- **AND** details include the required denial fields

#### Scenario: Locally decidable validation precedes an authorization denial

- **WHEN** an unauthorized caller submits a request that also fails a validation
  decidable from the request and the caller's own identity
- **THEN** the tool returns the validation error rather than
  `authorization_forbidden`

#### Scenario: Store-backed existence check follows authorization

- **WHEN** an unauthorized caller references a resource whose existence is
  readable only from a store the denial protects
- **THEN** the tool returns `authorization_forbidden`
- **AND** does not reveal whether the referenced resource exists

### Requirement: MCP Schema Versioning

All successful responses for relay tools SHALL include `schema_version`.

#### Scenario: Include schema version in success response

- **WHEN** any relay MCP tool succeeds
- **THEN** the response includes `schema_version`

### Requirement: MCP Inspection Naming Exception

The system SHALL expose inspection through MCP tool name `look`.
This SHALL be treated as an explicit and stable exception to delivery tool
naming, where `send` remains reserved for delivery operations.

#### Scenario: Keep inspection separate from send-family semantics

- **WHEN** an MCP client performs session inspection
- **THEN** the client invokes tool `look`
- **AND** inspection is not modeled as an extension of delivery tool `send`

### Requirement: MCP Look Tool

The system SHALL expose a read-only MCP inspection tool named `look`.

`look` SHALL support:

- `target_session` (required session identifier; MAY be a peer-qualified
  `<session>@<bundle>` id to inspect a session in a peer bundle)
- `lines` (optional positive integer)

A bare `target_session` is qualified to the MCP server's bound bundle before the
relay call; a target that already carries an `@<bundle>` suffix is forwarded
verbatim (so a peer-bundle target reaches that bundle). A `look` call on an
unassociated server is rejected with `validation_unassociated_server` (per the
Error Object Contract) before qualification runs. Cross-bundle resolution and
authorization are performed by the relay and surfaced unchanged.

#### Scenario: Advertise look tool

- **WHEN** an MCP client enumerates available tools
- **THEN** the system includes `look`

#### Scenario: Reject invalid lines in look request

- **WHEN** a caller provides `lines` outside valid range
- **THEN** the tool returns `validation_invalid_lines`

#### Scenario: Inspect peer bundle session via qualified target

- **WHEN** a caller provides `target_session = "<session>@<peer-bundle>"`
  naming a bundle other than the associated bundle
- **THEN** the tool forwards the target and returns the relay's peer-bundle
  snapshot when the requester is authorized at `look = all`

#### Scenario: Reject unknown bundle

- **WHEN** the target names a bundle that is not configured on the relay
- **THEN** the tool returns `validation_unknown_bundle`

#### Scenario: Reject unknown target

- **WHEN** caller requests inspection for a session that is not a member of the
  resolved bundle
- **THEN** tool returns `validation_unknown_target`

### Requirement: MCP Look Response Contract

Successful `look` responses SHALL include:

- `schema_version`
- `requester_session`
- `target_session`
- `captured_at`
- `snapshot_format` (`lines` | `structured_entries_v1`)

`bundle_name` is retired from look responses; bundle context is recoverable
from the `target_session` suffix.

When `snapshot_format = "lines"`, MCP responses SHALL include:
- `snapshot_lines` (`string[]`)

When `snapshot_format = "structured_entries_v1"`, MCP responses SHALL include:
- `snapshot_entries` (`object[]`)

For ACP look targets, MCP successful responses SHALL preserve relay-authored
additive freshness fields unchanged:

- `freshness` (`fresh` | `stale`) (required)
- `snapshot_source` (`live_buffer` | `none`) (required)
- `stale_reason_code` (required when `freshness=stale`; absent otherwise)
- `snapshot_age_ms` (optional; omitted when relay omits)

`snapshot_format` determines payload variant; clients SHALL NOT infer variant
from transport heuristics.

#### Scenario: Preserve canonical tmux look payload unchanged

- **WHEN** `look` succeeds for tmux target
- **THEN** MCP returns `snapshot_format="lines"`
- **AND** includes canonical `snapshot_lines` payload
- **AND** ACP additive freshness fields are omitted

#### Scenario: Preserve structured-entries look payload unchanged

- **WHEN** `look` succeeds for an ACP-backed target
- **THEN** MCP returns `snapshot_format="structured_entries_v1"`
- **AND** preserves `snapshot_entries` ordering and values unchanged

### Requirement: MCP Authorization Adapter Boundary

MCP SHALL remain a request validator/adapter and SHALL perform no independent
authorization decisioning.
Relay SHALL remain the centralized authorization decision point.

#### Scenario: Propagate relay authorization denial unchanged

- **WHEN** relay returns `authorization_forbidden`
- **THEN** MCP returns the same code and details schema to caller
- **AND** MCP does not synthesize a custom authorization decision

### Requirement: MCP Control-to-Capability Mapping

MCP tool operations SHALL map to these canonical capability labels for
authorization outcomes:

- `list` -> `list.read`
- `send` -> `send.deliver`
- `look` -> `look.inspect`

#### Scenario: Preserve look capability label in denial payload

- **WHEN** `look` is denied by relay policy
- **THEN** MCP denial details include `capability = "look.inspect"`

### Requirement: MCP ACP Look Success Passthrough

For ACP-backed look targets, MCP SHALL propagate relay-authored successful look
payloads unchanged.

MCP SHALL NOT synthesize ACP-specific adapter payloads for look results.
MCP SHALL NOT parse or reinterpret ACP `snapshot_entries` content.

#### Scenario: Preserve ACP snapshot entries without transformation

- **WHEN** caller invokes MCP `look` for ACP-backed target session
- **THEN** MCP returns successful look payload
- **AND** preserves ACP `snapshot_entries` ordering and values unchanged

#### Scenario: Preserve empty ACP structured snapshot payload unchanged

- **WHEN** relay returns successful ACP look payload with `snapshot_entries = []`
- **THEN** MCP propagates `snapshot_entries = []` unchanged

### Requirement: MCP List Sessions Selectors

`list` request parameters for principals listing SHALL be:

- `command` (required, equal to `"principals"`)
- `args` (optional object)
  - `namespace` (optional string)
  - `relay` (optional string; switches to foreign semantics when present)

When `relay` is absent, `namespace` SHALL retain its existing meanings:

- omitted or null selects the associated/home bundle (default)
- a bundle name selects that specific bundle
- `"GLOBAL"` selects relay-wide principals
- `"*"` performs adapter-owned fan-out across all local namespaces

`"*"` SHALL be the only fan-out token; no `"ALL"` alias SHALL be accepted.
`"EXTERNAL"` and `"RELAY"` SHALL NOT be valid `list` selectors. The prior
`bundle_name` and `all` selectors remain removed with no compatibility alias.

When `relay` is present, `namespace` SHALL be required and SHALL name one
concrete namespace. Omitted namespace and `"*"` SHALL be rejected with
`validation_invalid_params`. Empty/whitespace namespace and empty/whitespace or
`"*"` relay selectors SHALL also be rejected with `validation_invalid_params`.

#### Scenario: Reject missing or unsupported list command

- **WHEN** caller omits `command` or provides an unsupported list command
- **THEN** MCP rejects request with `validation_invalid_params`

#### Scenario: Resolve home bundle when namespace omitted

- **WHEN** caller omits both `relay` and `namespace`
- **THEN** MCP resolves the associated/home bundle

#### Scenario: Select relay-wide principals with GLOBAL namespace

- **WHEN** caller provides no `relay` and `namespace="GLOBAL"`
- **THEN** MCP lists relay-wide principals

#### Scenario: Fan out across all namespaces with star token

- **WHEN** caller supplies no `relay` and `namespace="*"`
- **THEN** MCP performs adapter-owned fan-out across all local namespaces

#### Scenario: Reject ALL alias as fan-out token

- **WHEN** caller provides `namespace="ALL"`
- **THEN** MCP rejects request with `validation_invalid_params`

#### Scenario: Relay selector activates foreign validation

- **WHEN** caller supplies `relay`
- **THEN** MCP requires one concrete foreign namespace

#### Scenario: Reject malformed foreign selectors

- **WHEN** caller supplies an empty/whitespace or `"*"` relay selector
- **OR** supplies an empty/whitespace foreign namespace
- **THEN** MCP rejects request with `validation_invalid_params`

### Requirement: MCP List Sessions All-Mode Aggregation

All `list` `command="principals"` responses SHALL use the aggregate `bundles[]`
shape (see the Recipient Listing Contract); the `namespace` selector varies only
which bundles populate the array before the always-appended `GLOBAL` view.

When `namespace="*"`, MCP SHALL perform adapter-owned fanout in lexicographic
bundle-id order, populating `bundles[]` with every configured bundle followed by
the `GLOBAL` view.

Relay all-bundle list requests are not used; the relay accepts only a single
resolved namespace (a bundle name or `GLOBAL`) and never receives `"*"`.

On first `authorization_forbidden` during fanout, MCP SHALL:

- stop fanout immediately,
- query no further bundles,
- return canonical non-aggregate error output.

#### Scenario: Fail fast on first authorization denial in all-mode

- **WHEN** `namespace="*"` fanout encounters first `authorization_forbidden`
- **THEN** MCP stops fanout and returns non-aggregate error response

### Requirement: MCP List Sessions Unreachable Relay Fallback

MCP SHALL apply deterministic fallback behavior when a bundle relay is
unreachable.

When bundle relay is unreachable, MCP MAY synthesize canonical list payload only
for associated/home bundle using configuration + runtime reachability evidence.

If unreachable target is not associated/home bundle, MCP SHALL return
`relay_unavailable` and SHALL NOT synthesize cross-bundle payload.

In single-bundle mode, authorized home-bundle fallback SHALL return the canonical
aggregate `bundles[]` shape: the synthesized home bundle followed by the
always-appended `GLOBAL` view (itself synthesized as an empty `down` bundle when
the relay is unreachable).

In `namespace="*"` mode, encountering unreachable non-home bundle SHALL fail with
`relay_unavailable` and terminate fanout.

Home-bundle fallback startup-failure fields
(`startup_failure_count`, `recent_startup_failures`) SHALL be treated as
best-effort synthesized values from available local runtime state. When local
runtime failure history is unavailable, MCP SHALL return:

- `startup_failure_count=0`
- `recent_startup_failures=[]`

#### Scenario: Synthesize canonical home-bundle payload on unreachable relay

- **WHEN** caller requests associated/home bundle
- **AND** bundle relay is unreachable
- **THEN** MCP returns the home `bundles[]` entry with `state=down`
- **AND** includes required startup failure fields

#### Scenario: Default fallback startup-failure fields when local history is unavailable

- **WHEN** home-bundle fallback is synthesized
- **AND** local runtime startup-failure history cannot be read
- **THEN** MCP returns `startup_failure_count=0`
- **AND** returns `recent_startup_failures=[]`

#### Scenario: Reject non-home unreachable fallback synthesis

- **WHEN** target bundle is not associated/home bundle
- **AND** bundle relay is unreachable
- **THEN** MCP returns `relay_unavailable`

### Requirement: MCP Meta-Tool Command Enum Schemas

MCP meta-tool input schemas SHALL expose enum constraints for their top-level
`command` fields:

- `list.command`: `principals`, `namespaces`, `relays`, `decisions`
- `updown.command`: `up`, `down`
- `new.command`: `peer`
- `change.command`: `psk`, `scope`

The constraints SHALL render as flat string enums in advertised MCP tool input
schemas. Missing commands, unsupported values, and unknown fields SHALL continue
to use the existing validation taxonomy.

#### Scenario: Advertise list command enum

- **WHEN** an MCP client enumerates tools
- **THEN** the `list.command` schema is a string enum containing `principals`,
  `namespaces`, `relays`, and `decisions`

#### Scenario: Advertise administrative command enums

- **WHEN** an MCP client enumerates tools
- **THEN** `updown.command` is constrained to `up` and `down`
- **AND** `new.command` is constrained to `peer`
- **AND** `change.command` is constrained to `psk` and `scope`

#### Scenario: Preserve unknown command rejection

- **WHEN** a caller supplies a command outside the advertised enum
- **THEN** MCP rejects it with the existing invalid-params taxonomy

### Requirement: MCP Relay Discovery

MCP `list` with `command="relays"` SHALL enumerate the local relay's configured
outbound peer aliases. Its command-scoped `args` object SHALL accept no fields.

Successful response SHALL contain `schema_version` and `relays[]`. Each relay
entry SHALL contain only `alias`. Entries SHALL be sorted lexicographically.
Listing SHALL NOT dial peers or expose addresses, `connect-as` identities,
credential paths, or credentials.

#### Scenario: List configured relay aliases

- **WHEN** a caller invokes `list` with `command="relays"`
- **THEN** MCP returns sorted `relays[]` entries containing local peer aliases
- **AND** opens no peer connection

#### Scenario: List no configured relays

- **WHEN** the local relay has no configured `[[peers]]`
- **THEN** `list.relays` succeeds with `relays=[]`

### Requirement: MCP Namespace Discovery

MCP `list` with `command="namespaces"` SHALL enumerate namespaces on the local
relay or on one configured foreign relay.

Command-scoped arguments SHALL contain optional `relay`, the origin-local
`[[peers]].alias`. When omitted, discovery is local. Successful responses SHALL
contain `schema_version` and sorted unique `namespaces[]`; foreign responses SHALL
also contain the selected `relay`, while local responses SHALL omit it.
An empty/whitespace or `"*"` relay selector SHALL be rejected with
`validation_invalid_params`.

Local results SHALL follow the requester's `list` authorization. Foreign results
SHALL contain only namespaces returned by the authenticated peer relay after its
ingress filtering.

#### Scenario: Discover local namespaces

- **WHEN** a caller invokes `list.namespaces` without `relay`
- **THEN** MCP returns locally visible namespace identifiers
- **AND** omits `relay` from the response

#### Scenario: Discover foreign namespaces

- **WHEN** a caller invokes `list.namespaces` with `relay="west"`
- **THEN** MCP returns namespace identifiers authored by peer `west`
- **AND** returns `relay="west"`

#### Scenario: Foreign namespace discovery denied by peer

- **WHEN** peer `west` has no ingress scope permitting discovery
- **THEN** MCP propagates `authorization_forbidden`

#### Scenario: Reject malformed namespace relay selector

- **WHEN** a caller invokes `list.namespaces` with an empty/whitespace or `"*"`
  relay selector
- **THEN** MCP rejects the request with `validation_invalid_params`

### Requirement: MCP Cross-Relay Principal Discovery

`list` with `command="principals"` SHALL accept optional `args.relay` in addition
to `args.namespace`.

When `relay` is absent, existing local namespace behavior SHALL remain unchanged.
When `relay` is present, `namespace` SHALL be required and SHALL name one concrete
namespace; omitted namespace, `"*"`, and unsupported reserved namespace tokens
SHALL be rejected with `validation_invalid_params` before relay submission.

Foreign success responses SHALL contain `schema_version`, the selected `relay`,
and `bundles[]`. Each bundle SHALL be peer-authored, retain its foreign id, and
use the canonical listed bundle shape. Scope-filtered subsets SHALL carry
`principals_partial=true`; complete listings SHALL omit that field. MCP SHALL NOT
synthesize peer contents from local configuration.

#### Scenario: Discover principals in a foreign namespace

- **WHEN** a caller invokes `list.principals` with `relay="west"` and
  `namespace="myapp"`
- **THEN** MCP returns peer-authored principals from namespace `myapp`
- **AND** returns `relay="west"`

#### Scenario: Reject foreign principals without concrete namespace

- **WHEN** a caller supplies `relay` with omitted namespace or namespace `"*"`
- **THEN** MCP rejects the request with `validation_invalid_params`
- **AND** does not submit it to the relay

#### Scenario: Preserve peer authorization denial

- **WHEN** the receiving peer denies principal discovery
- **THEN** MCP propagates `authorization_forbidden`

#### Scenario: Preserve partial visibility marker

- **WHEN** a peer returns a principal-scoped subset of a namespace
- **THEN** MCP preserves `principals_partial=true` on that bundle

### Requirement: Advertise MCP raww tool

MCP tool inventory SHALL advertise top-level tool `raww` for direct single-
target raw writes.

#### Scenario: Include raww in tool inventory

- **WHEN** MCP client requests tool catalog
- **THEN** catalog includes `raww`

### Requirement: MCP raww request contract

MCP `raww` request fields SHALL be:
- `target_session` (required)
- `text` (required)
- `no_enter` (optional boolean, default `false`)
- `request_id` (optional)

A bare `target_session` SHALL be qualified to the MCP server's bound bundle
before the relay call; a target that already carries an `@<namespace>` suffix is
forwarded verbatim. A `raww` call on an unassociated server SHALL be rejected
with `validation_unassociated_server` (per the Error Object Contract) before
qualification runs. Routing context for `raww` SHALL then be inferred from the
target's `@<namespace>` suffix. No explicit `namespace` parameter is accepted.

`raww` requests SHALL reject caller-supplied sender-like identity fields with
`validation_invalid_params`.

#### Scenario: Reject sender-like field in raww request

- **WHEN** caller submits `raww` request containing sender-like field
- **THEN** MCP rejects request with `validation_invalid_params`

### Requirement: MCP raww sender authority

MCP raww sender identity SHALL be association-derived from MCP server context
and SHALL NOT be caller-overridable.

#### Scenario: Use association-derived sender for raww

- **WHEN** caller invokes MCP `raww`
- **THEN** MCP resolves sender principal from associated session context
- **AND** uses that principal for relay authorization/evaluation

### Requirement: MCP raww relay passthrough taxonomy

MCP raww SHALL preserve canonical relay codes and payload semantics for
validation and authorization failures, including:
- `validation_unknown_target`
- `validation_unsupported_namespace`
- `validation_invalid_params`
- `authorization_forbidden`

For denied raww requests, denial details SHALL preserve
`capability = "raww.write"`.

#### Scenario: Preserve raww denial capability label

- **WHEN** relay denies raww by policy
- **THEN** MCP returns `authorization_forbidden`
- **AND** denial details include `capability = "raww.write"`

### Requirement: MCP raww success payload contract

MCP raww success responses SHALL preserve relay queued payload contract.

Required success fields:
- `status` (value `queued`)
- `target_session`
- `transport`

Optional fields:
- `request_id`
- `message_id`

#### Scenario: Return queued status for raww dispatch

- **WHEN** relay returns successful raww response
- **THEN** MCP returns `status = "queued"` with required fields intact

### Requirement: MCP list decisions request contract

MCP `list` with `command="decisions"` SHALL return pending ACP choice requests
for the associated bundle.

No `bundle_name` field is accepted; bundle scope is derived from the associated
connection context. No additional positional arguments are accepted; unknown
fields SHALL be rejected with `validation_invalid_params`.

Successful response SHALL include:

- `schema_version`
- `pending_requests[]` ordered by enqueue `sequence` ascending

Each entry in `pending_requests[]` SHALL include:

- `message_id`
- `choice_request_id`
- `target_session`
- `requested_kind`
- `requested_details` (including ACP option metadata)
- `enqueued_at`

These fields mirror the `choices.requested` relay event payload.

#### Scenario: List pending choice requests for associated bundle

- **WHEN** caller invokes `list` with `command="decisions"`
- **AND** the MCP stream principal has `client_class=operator` (or `ui`) and
  `choose` capability
- **THEN** MCP returns `pending_requests[]` ordered by `sequence`
- **AND** each entry contains the required field set

#### Scenario: Reject decisions list from principal without choose capability

- **WHEN** caller invokes `list` with `command="decisions"`
- **AND** the MCP stream principal lacks `choose` capability
- **THEN** MCP returns `authorization_forbidden`
- **AND** denial details include `capability = "choose"`

### Requirement: Advertise MCP choose tool

MCP tool inventory SHALL advertise top-level tool `choose`. `grant` was
renamed to `choose` and SHALL NOT be advertised as an alias for it.

#### Scenario: Include choose in tool inventory

- **WHEN** an MCP client requests the tool catalog
- **THEN** catalog includes `choose`
- **AND** does not include `grant`

### Requirement: MCP choose request contract

MCP `choose` SHALL submit an ACP-native decision on a pending choice request.

Request argument schema:

- `choice_request_id` (required, non-empty string)
- `outcome` (required, value `selected` or `cancelled`)
- `option_id` (required when `outcome="selected"`, forbidden when
  `outcome="cancelled"`)

No `bundle_name` field is accepted. Bundle scope is derived from the associated
connection context.

The following payload fields SHALL be rejected with `validation_invalid_params`:

- `decided_by`
- `ui_session_id`
- `operator_session_id`
- any other caller-supplied sender-like identity field

Unknown fields SHALL be rejected with `validation_invalid_params`.

Successful response SHALL preserve the relay decision payload contract:

- `schema_version`
- `status`
- `choice_request_id`
- `outcome`
- optional `decided_by` (relay-derived, association-bound; present when the
  relay supplies it, omitted otherwise per the relay contract's
  skip-serializing semantics)
- optional `reason_code`, `reason`

#### Scenario: Choose with explicit option id

- **WHEN** caller invokes `choose` with `outcome="selected"` and explicit
  `option_id`
- **AND** the MCP stream principal has `client_class=operator` (or `ui`) and
  `choose` capability
- **THEN** MCP forwards the decision to relay using the supplied `option_id`
- **AND** returns the relay decision response unchanged

#### Scenario: Cancel a pending choice request

- **WHEN** caller invokes `choose` with `outcome="cancelled"` and no `option_id`
- **THEN** MCP forwards the decision to relay
- **AND** returns the relay decision response with cancelled outcome

#### Scenario: Reject selected without option_id

- **WHEN** caller invokes `choose` with `outcome="selected"` and missing
  `option_id`
- **THEN** MCP rejects with `validation_invalid_params`

#### Scenario: Reject cancelled with option_id

- **WHEN** caller invokes `choose` with `outcome="cancelled"` and any
  `option_id` value
- **THEN** MCP rejects with `validation_invalid_params`

#### Scenario: Reject payload-supplied sender identity field

- **WHEN** caller invokes `choose` with payload containing `decided_by`,
  `ui_session_id`, or `operator_session_id`
- **THEN** MCP rejects with `validation_invalid_params`

### Requirement: MCP choose sender authority

MCP choice decision sender identity SHALL be association-derived from the MCP
server stream registration context and SHALL NOT be caller-overridable.

`decided_by` in the relay decision response is relay-derived from the
associated principal session id; MCP SHALL pass this field through unchanged
and SHALL NOT mint or transform actor identity.

#### Scenario: Use association-derived sender for choice decisions

- **WHEN** caller invokes MCP `choose`
- **THEN** MCP resolves sender principal from associated session context
- **AND** uses that principal for relay authorization/evaluation
- **AND** echoes relay `decided_by` unchanged in the response

### Requirement: MCP choose relay passthrough taxonomy

MCP `list decisions` and `choose` SHALL preserve canonical relay codes and
payload semantics for validation, authorization, and runtime failures,
including:

- `validation_invalid_params`
- `authorization_forbidden`
- `runtime_choices_request_already_resolved`
- `runtime_choices_queue_full`
- `runtime_choices_queue_unavailable`

For denied `choose` requests, denial details SHALL preserve
`capability = "choose"`.

#### Scenario: Preserve choice denial capability label

- **WHEN** relay denies `choose` by policy
- **THEN** MCP returns `authorization_forbidden`
- **AND** denial details include `capability = "choose"`

#### Scenario: Preserve already-resolved code

- **WHEN** relay rejects `choose` because the target request was already
  resolved
- **THEN** MCP returns `runtime_choices_request_already_resolved` unchanged

#### Scenario: Preserve queue-unavailable code

- **WHEN** relay rejects a `list decisions` or `choose` request because the
  persisted queue state is unavailable
- **THEN** MCP returns `runtime_choices_queue_unavailable` unchanged

### Requirement: MCP Updown Tool

The system SHALL expose a meta-tool `updown` that administers the associated
bundle's runtime state. `updown` SHALL require `command`:

- `command="up"` requests hosting the associated bundle runtime.
- `command="down"` requests unhosting the associated bundle runtime.

`updown` SHALL address only the MCP server's associated bundle; cross-bundle
administration is out of scope. The deciding principal SHALL be the caller
session carried by the MCP server's Hello-established relay connection, and the
relay SHALL authorize it against the `updown` policy control (deny by default).

#### Scenario: Advertise updown tool

- **WHEN** an MCP client enumerates available tools
- **THEN** the system includes `updown`

#### Scenario: Reject missing updown command selector

- **WHEN** a caller invokes `updown` without `command="up"` or `command="down"`
- **THEN** the tool returns `validation_invalid_params`

#### Scenario: Preserve updown authorization denial capability label

- **WHEN** the relay denies an `updown` request by policy
- **THEN** the tool returns `authorization_forbidden`
- **AND** denial details preserve `capability = "updown"`

### Requirement: MCP Updown Success Payload Contract

Successful `updown` responses SHALL preserve the relay bundle-transition payload
unchanged:

- `schema_version`
- `action`
- `bundles`
- `changed_bundle_count`
- `skipped_bundle_count`
- `failed_bundle_count`
- `changed_any`

#### Scenario: Return bundle-transition payload for updown

- **WHEN** an `updown` request succeeds
- **THEN** the response includes the required bundle-transition fields

### Requirement: MCP New Tool

The system SHALL expose a meta-tool `new` that registers a principal credential.
`new` SHALL require `command="peer"`.

`new peer` request `args` SHALL be:

- `principal_id` (required, `<id>@<namespace>`)
- `scope` (optional string)
- `output_path` (optional, absolute path)
- `write_to_config` (optional, boolean)

`output_path` and `write_to_config` SHALL be mutually exclusive; a request
supplying both SHALL be rejected with `validation_invalid_params` before any
relay request is issued.

For a relay principal, `scope` SHALL use the `relay-identity` capability's
`Peer Ingress Scope Grammar`: `*` or comma-separated concrete namespaces,
with empty/absent scope granting no rights. The CLI SHALL use the same grammar
through `new peer <principal_id> --scope SCOPE`. Application scope semantics
SHALL remain unchanged. CLI, MCP and the relay SHALL validate peer scope with
the same grammar; adapters SHALL reject malformed input before relay submission
and the relay SHALL validate independently before mutation. Errors SHALL use
`validation_invalid_params` with the scope field identified.

Peer scope is not a policy tier. For a single namespace equal to `none`, `self`,
`home`, or `all`, the response SHALL carry the diagnostic
`advisory_scope_resembles_policy_tier` and the relay SHALL register it anyway.
Those strings are legal namespace names, so the diagnostic SHALL NOT fail the
request; `all` names a namespace, while `*` grants wildcard reach. A scope
merely resolving to nothing SHALL NOT produce the advisory.

Diagnostics SHALL travel in the response payload, not relay process output.
Each SHALL carry a code and human-readable message. MCP SHALL preserve them in
its structured result; CLI SHALL render each to its own stderr and still exit
zero on success.

The relay SHALL generate the PSK, persist only its SHA-256 hash, and route the
raw value to one of three destinations:

- Response (default): return the raw PSK once in the response.
- Path (`output_path`): write the PSK there and omit it from the response. The
  path MUST be absolute, its parent MUST exist, and its target MUST NOT be a
  symlink. Failure of these preconditions SHALL return
  `validation_invalid_output_path`.
- Config (`write_to_config`): write to the relay-owned canonical credential
  path and omit the PSK from the response. This is available only to session
  principals. Relay, user or application principals SHALL receive
  `validation_config_destination_unsupported`. Before deriving any path the
  relay SHALL reject principal components that violate the session-id or
  bundle-name grammar (including traversal-only `.`/`..` and path separators,
  while permitting dotted bundle names) with `validation_invalid_principal_id`.

The relay SHALL validate and stage the destination before store mutation; a
rejected or failed destination SHALL NOT register the principal. Registration
SHALL require the connection principal's relay-wide `new.peer=all` control;
`home` is insufficient. Scope-update authority SHALL NOT substitute for it.

#### Scenario: Advertise new tool

- **WHEN** an MCP client enumerates available tools
- **THEN** the inventory includes `new`

#### Scenario: Mint PSK for a new peer principal

- **WHEN** a caller invokes `new` with `command="peer"` and a principal id
- **THEN** the relay registers the principal and returns the minted PSK
- **AND** omits the PSK from the response for output_path or write_to_config

#### Scenario: Warn on a scope drawn from the policy-tier vocabulary

- **WHEN** a caller registers scope `none`, `self`, `home`, or `all`
- **THEN** the response carries `advisory_scope_resembles_policy_tier`
- **AND** registers the principal with that namespace scope successfully

#### Scenario: MCP caller receives the scope diagnostic

- **WHEN** MCP registration produces the scope advisory
- **THEN** the structured result carries its code and message

#### Scenario: CLI renders the scope diagnostic to stderr

- **WHEN** CLI registration produces the scope advisory
- **THEN** CLI renders it to stderr and exits zero

#### Scenario: Register an unresolvable scope without a diagnostic

- **WHEN** a caller registers a scope naming a namespace not currently present
- **THEN** registration succeeds without the vocabulary-collision diagnostic

#### Scenario: Reject config destination for a non-session principal

- **WHEN** a caller requests write_to_config for a non-session principal
- **THEN** the relay returns `validation_config_destination_unsupported`
- **AND** does not register the principal

#### Scenario: Reject mutually exclusive credential destinations

- **WHEN** a caller supplies output_path and write_to_config together
- **THEN** the adapter returns `validation_invalid_params`
- **AND** no relay request is issued

#### Scenario: Provision wildcard and namespace sets through CLI and MCP

- **WHEN** CLI uses `new peer west@RELAY --scope 'alpha,beta'` or MCP supplies
  equivalent string scope
- **THEN** both register the same canonical namespace set
- **AND** `--scope '*'` or MCP `scope="*"` grants all addressable namespaces,
  including GLOBAL and future addressable namespace types

### Requirement: MCP New Success Payload Contract

Successful `new` responses SHALL include:

- `schema_version`
- `principal_id`
- `principal_type`
- `config_snippet`
- `psk` (present only when the credential destination was Response)
- `written_path` (present only when the PSK was written to a file — the caller
  path for a Path destination, or the relay-owned canonical path for Config)
- `diagnostics` (present only when the request produced one or more advisories;
  each entry carries a `code` and a `message`)

#### Scenario: Return minted credential payload for new peer

- **WHEN** a `new` `command="peer"` request succeeds
- **THEN** the response includes the required credential fields

#### Scenario: Omit diagnostics when the request raised none

- **WHEN** a `new` `command="peer"` request succeeds without raising an advisory
- **THEN** the response carries no `diagnostics` entries

### Requirement: MCP Change Tool

The system SHALL expose a meta-tool `change` with `command="psk"` for credential
rotation and `command="scope"` for in-place peer scope replacement. The latter
SHALL follow `MCP Scope Update Contract`. This requirement's remaining
credential lifecycle obligations apply to `command="psk"` only.

`change psk` request `args` SHALL be:

- `principal_id` (required, `<id>@<namespace>`)
- `output_path` (optional, absolute path)
- `write_to_config` (optional, boolean)

`output_path` and `write_to_config` SHALL be mutually exclusive; a request
supplying both SHALL be rejected with `validation_invalid_params` before any
relay request is issued.

The relay SHALL generate a new PSK for the existing principal and apply the same
credential-destination selector as `new peer` (Response by default, Path for
output_path, Config for write_to_config), with identical session-only Config
derivation, path preconditions, and safe-segment validation. It SHALL stage and
commit the destination before revoking live connections holding the prior
credential, other than the requesting connection (the self-rotation exemption
covers only that stream; a transient self-rotation holds no claim and exempts
nothing — see approved decision 0006). A rejected or failed destination SHALL
NOT rotate the PSK or revoke any connection. Rotation is relay-wide and SHALL
require `change.psk=all`; home SHALL be insufficient.

Rotation SHALL preserve the latest committed scope, expiry, type and unrelated
metadata, serialized against concurrent scope updates. Rotation rights SHALL
NOT grant scope administration. Rotation replaces a credential while the
principal persists, so it is not revocation under `relay-identity`'s
`Revocation and Expiry Enforcement` requirement; its teardown obligations follow.

The relay SHALL tear down every claiming session authenticated with the prior credential
other than the requesting connection, except transient (non-claiming) sessions
per approved decision 0006 (a transient connection holds no registry claim and
follows that exception's entry re-verification, single-use, and idle rules
instead of this sweep). Before closing each it SHALL emit a
`runtime_identity_revoked` typed error frame. A bare connection drop without the
typed frame is not permitted, being indistinguishable from relay_unavailable.

The relay SHALL emit `identity.revoked` on the stream-event carrier to each
connected trusted-host stream whose scope covers the rotated principal. Each
event SHALL carry the principal_id and revocation timestamp.

The relay SHALL NOT tear down the requesting connection on self-rotation: it
awaits the response carrying the only new PSK copy with Response destination.
Tearing it down discards that response after the hash was committed. The relay
SHALL still emit identity.revoked to trusted hosts so their credential caches
are invalidated. Excluding only the requesting stream cannot leave another live
claiming session holding the old credential unrevoked: the registry admits at
most one claiming connection per principal_id, and a transient (non-claiming)
self-rotation holds no claim, so any coexisting claiming holder for the same
principal is still revoked (see approved decision 0006).

#### Scenario: Advertise change tool

- **WHEN** an MCP client enumerates available tools
- **THEN** the inventory includes `change`

#### Scenario: Rotate PSK for an existing principal

- **WHEN** a caller invokes change with command psk and a principal_id
- **THEN** the relay rotates its PSK and returns the new value
- **AND** omits it from the response when a file destination was selected

#### Scenario: Rejected destination leaves the credential unrotated

- **WHEN** a change psk request selects a rejected destination
- **THEN** the relay returns the corresponding validation error
- **AND** does not rotate the PSK or revoke any connection

#### Scenario: Self-rotation returns the rotated credential

- **WHEN** a principal authenticated with its own credential rotates its own
  PSK with Response destination
- **THEN** the relay returns the new PSK on that connection
- **AND** does not tear it down

#### Scenario: Rotation revokes another principal's live session

- **WHEN** a caller rotates a different principal with a live session
- **THEN** that session receives runtime_identity_revoked before closing

#### Scenario: Rotation fans out identity.revoked to trusted hosts

- **WHEN** a caller rotates a principal's PSK
- **THEN** each connected trusted host whose scope covers it receives
  identity.revoked with principal_id and revocation timestamp

#### Scenario: Self-rotation still notifies trusted hosts

- **WHEN** a principal rotates its own PSK
- **THEN** trusted-host streams within scope still receive identity.revoked
- **AND** the requester is not torn down

#### Scenario: Rotation never restores an obsolete grant

- **WHEN** a scope update and PSK rotation overlap
- **THEN** serialization preserves both successful mutations
- **AND** rotation cannot widen scope or overwrite it with a stale copy

### Requirement: MCP Change Success Payload Contract

Successful `change` responses with `command="psk"` SHALL include:

- `schema_version`
- `principal_id`
- `psk` (present only when the credential destination was Response)
- `written_path` (present only when the PSK was written to a file)

Success with `command="scope"` SHALL use `MCP Scope Update Contract`, not a
credential-bearing payload.

#### Scenario: Return rotated credential payload for change psk

- **WHEN** a `change` `command="psk"` request succeeds
- **THEN** the response includes the required rotated credential fields

### Requirement: MCP Scope Update Contract

The MCP `change` tool SHALL accept `command="scope"` with exactly required
`args.principal_id` (a peer `<id>@RELAY`) and `args.scope` (string). The CLI
equivalent SHALL be `agentmux change scope <principal_id> --scope SCOPE`, with
existing runtime-root, requester-selection and JSON-output conventions. Relay
`ChangeScope` SHALL carry those two fields and dispatch relay-wide, without
requiring a routing bundle.

Scope SHALL follow `Peer Ingress Scope Grammar`: an explicit empty string clears
rights, while omitted/null input is an invalid update. CLI/MCP SHALL validate
shape and grammar before relay submission; the relay SHALL independently validate
and enforce `Peer Scope Administration Authorization`. Invalid input SHALL
produce `validation_invalid_params` identifying the field. A missing target
record SHALL produce `validation_unknown_principal` after authorization. Only a
registered relay principal can be updated by this command.

The relay SHALL execute `Authoritative Peer Scope Updates` without generating,
returning or writing a PSK, modifying expiry/metadata, disconnecting the peer,
or changing other records. Success SHALL return `schema_version`, `principal_id`
and canonical `scope` (empty string for no rights). No-op replacement SHALL
succeed. Vocabulary diagnostics SHALL follow the New tool's existing
code/message and CLI stderr/MCP structured-result convention when applicable.
Relay authorization and pre-rename persistence failures SHALL propagate through
existing CLI/MCP error handling without claiming success or mutating the old
grant. Post-rename directory-sync failure is excepted: it SHALL propagate as
indeterminate-durability uncertainty carrying the effective replacement scope
while the replacement remains effective.

#### Scenario: Update through CLI or MCP without reissuing a credential

- **WHEN** an authorized caller uses `change scope west@RELAY --scope '*'` or
  MCP command scope with equivalent args
- **THEN** the relay commits the replacement and returns canonical `scope="*"`
- **AND** the PSK, identity, expiry, metadata and connection remain unchanged

#### Scenario: Clear requires an explicit input

- **WHEN** an authorized caller supplies empty scope to change scope
- **THEN** the response reports empty scope and subsequent ingress is denied
- **AND** omitting scope or supplying null is a validation error, not a clear

#### Scenario: Update cannot use a rotation-only permission

- **WHEN** a caller has change.psk=all but lacks change.scope=all
- **THEN** the update returns authorization_forbidden with capability change.scope
- **AND** the peer's record is untouched

#### Scenario: Unknown peer is reported only after authorization

- **WHEN** an authorized caller updates an unregistered peer
- **THEN** the relay returns validation_unknown_principal
- **AND** an unauthorized caller receives authorization denial instead

#### Scenario: Failed update before publication does not publish a grant

- **WHEN** the relay cannot persist a requested scope replacement before rename
- **THEN** CLI/MCP surfaces the failure and not a success payload
- **AND** the old record and effective grant remain unchanged

#### Scenario: Directory-sync failure reports indeterminate durability

- **WHEN** rename publication succeeds but parent-directory sync fails
- **THEN** CLI/MCP surfaces an indeterminate-durability error with the
  effective replacement scope, not success
- **AND** the replacement remains the effective grant

### Requirement: Scope Administration Help Discovery

MCP `help` SHALL advertise scope alongside psk in the `change` command catalog,
and `help change.scope` SHALL expose its exact argument schema and invoke shape.
The schema SHALL require principal_id and scope and disallow unknown fields.
`help new.peer` SHALL document the peer string grammar. CLI new/change help
SHALL match actual dispatch and describe wildcard, sets and explicit clearing.
Help SHALL explain that `*` includes GLOBAL and all future addressable namespace
types, and that change.scope permission is distinct from rotation permission.

#### Scenario: Discover the scope update without prior command knowledge

- **WHEN** a caller asks for change help
- **THEN** CLI and MCP expose both psk and scope commands
- **AND** MCP help change.scope returns its exact required-argument schema

#### Scenario: Discover wildcard consequences

- **WHEN** a caller reads new-peer or scope-update help
- **THEN** it documents sets, wildcard coverage of GLOBAL and future addressable
  types, explicit clearing, and separate update authorization

### Requirement: MCP Drop Tool

The system SHALL expose a meta-tool `drop` that deletes a principal from the
relay-wide principal store. `drop` SHALL require `command="peer"`.

`drop peer` request `args` SHALL be:

- `principal_id` (required, `<id>@<namespace>`)

The relay SHALL reject dropping the authenticated requester's own principal
with `validation_self_drop_forbidden` and SHALL mutate nothing. Dropping a
principal revokes every session bound to it, which for a self-drop
includes the connection carrying the request, so the requester would lose the
response to an operation that had already committed and could not tell a
committed drop from a failed one. An operator dropping their own principal
SHALL do so from a different authenticated principal.

This check is decidable without privileged state and SHALL therefore precede
authorization under the Error Object Contract: it compares the requested
`principal_id` against the requester's own authenticated identity and needs
neither the principal store nor the requester's grants. A caller dropping their
own id SHALL receive `validation_self_drop_forbidden` deterministically,
including when they hold no `drop.peer` grant.

The relay SHALL reject a `principal_id` that is not registered with
`validation_unknown_principal`, and SHALL NOT treat dropping an absent
principal as success. This check is store-backed and SHALL therefore follow
authorization under the Error Object Contract, so an unauthorized caller
receives `authorization_forbidden` whether or not the principal exists.

Dropping a principal SHALL delete its store record and then apply the revocation
behavior specified for an explicitly revoked principal: every relay session
bound to that principal is torn down after a `runtime_identity_revoked` typed
error frame, and trusted-host streams whose scope covers the principal receive
an `identity.revoked` event. The relay SHALL persist the store before revoking
anything; a failed persist SHALL revoke no connection, because the principal
still authenticates.

The relay SHALL NOT delete any credential file. A credential written at
registration authenticates nothing once the record is gone, and the relay
cannot know where an operator distributed it.

`drop` is a relay-wide operation: the relay SHALL authorize the connection
principal against an `all`-scoped `drop.peer` grant, and a bundle-relative
`home` grant SHALL be insufficient. The `drop.peer` grant SHALL be distinct
from `new.peer` and `change.psk`; neither SHALL confer the ability to drop.

#### Scenario: Advertise drop tool

- **WHEN** an MCP client enumerates available tools
- **THEN** the system includes `drop`

#### Scenario: Drop a registered principal

- **WHEN** a caller invokes `drop` with `command="peer"` and a registered
  `principal_id`
- **THEN** the relay deletes the principal's store record
- **AND** the principal's credential no longer authenticates

#### Scenario: Dropping a principal revokes its live sessions

- **WHEN** a principal with an active bound session is dropped
- **THEN** the relay emits a `runtime_identity_revoked` typed error frame to
  that session before closing it
- **AND** emits `identity.revoked` to trusted-host streams whose scope covers
  the principal

#### Scenario: Reject dropping an unregistered principal

- **WHEN** a caller invokes `drop` for a `principal_id` that is not registered
- **THEN** the relay returns `validation_unknown_principal`

#### Scenario: Reject self-drop

- **WHEN** a caller invokes `drop` for the principal it authenticated as
- **THEN** the relay returns `validation_self_drop_forbidden`
- **AND** does not delete the principal
- **AND** does not revoke any connection

#### Scenario: Self-drop is rejected ahead of an authorization denial

- **WHEN** a caller holding no `drop.peer` grant invokes `drop` for the
  principal it authenticated as
- **THEN** the relay returns `validation_self_drop_forbidden` rather than
  `authorization_forbidden`

#### Scenario: Unknown principal is not disclosed to an unauthorized caller

- **WHEN** a caller holding no `drop.peer` grant invokes `drop` for a
  `principal_id` that is not registered
- **THEN** the relay returns `authorization_forbidden` rather than
  `validation_unknown_principal`

#### Scenario: Reject dropping without the drop grant

- **WHEN** a caller holding `all`-scoped `new.peer` and `change.psk` grants but
  no `drop.peer` grant invokes `drop`
- **THEN** the relay returns `authorization_forbidden`
- **AND** does not delete the principal

#### Scenario: Dropping a principal leaves credential files in place

- **WHEN** a principal whose PSK was written to a file is dropped
- **THEN** the relay does not delete that file

### Requirement: MCP Drop Success Payload Contract

Successful `drop` responses SHALL include:

- `schema_version`
- `principal_id`
- `principal_type`
- `credential_path` (present only for **session** principals, reporting the
  relay-owned canonical credential file the operator may want to delete)

`credential_path` SHALL be omitted for relay, user, and application principals.
The relay owns a canonical credential location only for session principals; a
peer relay's credential lives under the *connecting* relay's state root, which
the dropping relay cannot observe. Reporting a path derived from the dropping
relay's own state root would name a file that is not the operator's credential,
so the relay SHALL report no path rather than a locally-derived one.

#### Scenario: Return drop payload for drop peer

- **WHEN** a `drop` `command="peer"` request succeeds
- **THEN** the response includes the required drop fields

#### Scenario: Report the canonical credential path for a dropped session

- **WHEN** a dropped principal is a session principal
- **THEN** the response reports its relay-owned canonical credential path

#### Scenario: Omit the credential path for a dropped peer relay

- **WHEN** a dropped principal is a relay, user, or application principal
- **THEN** the response omits `credential_path`
- **AND** reports no path derived from the dropping relay's state root
### Requirement: Retained Startup Fault Surfacing in Tool Responses

Every tool SHALL surface a retained startup fault as its own structured error
when it requires a resolved association, a loaded configuration, or relay
access, rather than returning a generic failure.

The reported cause SHALL identify what could not be resolved and the concrete
inputs involved, so the calling agent can report or repair the condition without
access to server logs. Tools that require none of those things SHALL continue to
succeed.

#### Scenario: Report the retained cause rather than a generic error

- **WHEN** the server holds a retained startup fault for an unconfigured bundle
- **AND** an agent invokes a relay-backed tool
- **THEN** the response is a structured error naming the unconfigured bundle and
  the configuration root that was consulted

#### Scenario: Association-independent tools still succeed

- **WHEN** the server holds a retained startup fault
- **AND** an agent invokes a tool that requires no association, configuration, or
  relay access
- **THEN** the tool succeeds

#### Scenario: Request validation precedes the readiness guard

- **WHEN** the server holds a retained startup fault
- **AND** an agent invokes a tool with arguments that fail the tool's own schema
- **THEN** the response reports the argument fault rather than the retained
  startup fault

### Requirement: MCP Link Tool

The system SHALL expose a meta-tool `link` that installs a peer credential into
the connected relay's relay-owned slot. `link` SHALL require `command="peer"`.

`link peer` request `args` SHALL be:

- `alias` (required, the destination relay's local peer alias)
- `psk` (required, the raw PSK issued by the opposite relay)

The relay SHALL require `<alias>@RELAY` registered as a relay principal and
SHALL write exactly `peers/<alias>.psk` with mode 0600, creating missing
relay-owned directories with mode 0700. Installation SHALL classify at commit
`new.peer=all`; slot present with byte-identical content SHALL require
`new.peer=all` OR `change.psk=all`; slot present with different content SHALL
require `change.psk=all`. `home` SHALL be insufficient. Installation with
identical alias and PSK content SHALL be an idempotent rewrite. An unsafe slot
component SHALL abort with `validation_invalid_credential_path` naming the
component.

The PSK SHALL travel to the install operation only as its explicit secret
argument in request memory and structured payloads. It SHALL NEVER be written to
logs, snippets, or diagnostics, and every `link` response SHALL omit it,
construction; operators choosing split operation explicitly accept that
exposure.

#### Scenario: Install a peer credential into the relay-owned slot

- **WHEN** a caller invokes `link` with `command="peer"`, a registered relay
  alias, and the issued PSK
- **THEN** the relay writes `peers/<alias>.psk` with mode 0600
- **AND** omits the PSK from the response

#### Scenario: Install requires the alias referent

- **WHEN** a caller installs for an alias with no registered `<alias>@RELAY`
  relay principal
- **THEN** the relay rejects the request with a validation error naming the
  alias
- **AND** writes no file

#### Scenario: Install authorization splits on slot state

- **WHEN** installation targets an absent slot without `new.peer=all`, a
  present-identical slot with neither control, or a present-different slot
  without `change.psk=all`
- **THEN** the relay rejects the installation
- **AND** the slot is left unmodified

#### Scenario: Same-authority retry after lost response succeeds

- **WHEN** a caller holding only `new.peer=all` completes an install whose
  response is lost, then retries the identical install
- **THEN** the relay classifies the slot as present-identical and succeeds
- **AND** the slot content is unchanged

#### Scenario: Install responses never carry the PSK

- **WHEN** a `link peer` request succeeds or fails
- **THEN** the response carries no PSK material in any field, diagnostic, or
  log-adjacent payload
