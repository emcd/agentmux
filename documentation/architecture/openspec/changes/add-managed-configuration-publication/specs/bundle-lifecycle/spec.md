## MODIFIED Requirements

### Requirement: Dynamic Bundle File Watching

The relay host SHALL watch the effective bundles configuration for filesystem
changes when resolved relay configuration leaves `watch-bundles` absent or
`true`. The watcher SHALL observe the bundles directory of **every** configuration
layer, and SHALL reconcile against the **effective union** produced by the shared
effective-file lookup, in which an entry in an earlier layer shadows an entry of
the same bundle identifier in a later layer.

The watcher SHALL use a debounced reconcile-on-change model: on any debounced
notification the relay re-scans every layer, recomputes the effective union, and
reconciles the loaded bundle set against it. Debounce window SHALL be short
enough for interactive use (~200ms); debounce is a hint that reduces
torn-read exposure but guarantees nothing. Every captured candidate is
validated whole: malformed or inconsistent captures publish scoped
failure, never a valid union — and a syntactically valid intermediate
write is indistinguishable from intent, so no detection of one is
promised. Debounce provides no multi-file atomicity: each delivered
arrival publishes in turn, and an inconsistent combination publishes
scoped failure rather than a valid union.

Notification SHALL NOT be the only trigger. Filesystem notification is
best-effort on every supported platform: a backend may drop events under load,
and a debouncer may cancel events against each other before delivering them, so
a change can produce no notification at all. The relay SHALL therefore also
reconcile on a recurring interval, short enough that a change whose notification
was lost is picked up without operator intervention. A reconciliation the
interval triggers SHALL be indistinguishable in effect from one a notification
triggers, both re-scanning every layer and reconciling against the effective
union.

Reconciliation SHALL be driven by change in the **effective** bundle set, not by
the physical file event:

- A new effective bundle: relay SHALL load and start the bundle runtime,
  equivalent to `bundle up`. Validation errors on the new file are recorded as
  startup failures; the relay continues serving other bundles unchanged.
- A file appearing in a layer that shadows a bundle currently supplied by a later
  layer SHALL be a **reload** of that bundle, not an unload followed by an
  unrelated load.
- A file being deleted while a file of the same identifier remains in a later
  layer SHALL be a **reload** onto the revealed definition, and SHALL NOT unload
  the bundle.
- An edit to a file that is currently shadowed by an entry in an earlier layer
  SHALL produce no effective change and SHALL NOT reload or disconnect sessions.
- A bundle disappearing from the effective union entirely: relay SHALL emit a
  typed error frame (`runtime_bundle_unloaded`) to every active session in that
  bundle, close all connections for that bundle, and unload the bundle from the
  runtime catalog. Principal store entries for the affected sessions SHALL be
  retained (the principal store is relay-level and not pruned on bundle unload).
- A modified effective definition: relay SHALL treat the change as a disappear
  followed by a new file: emit `runtime_bundle_reloaded`, disconnect all active
  sessions, then reload the bundle with the new configuration.

Reconciliation SHALL distinguish definitions by the physical file supplying them
as well as by content, so a file that is byte-identical to the one it shadows
still reloads. A bundle's relative path is the same in every layer — that is
what makes them the same identifier — so two layers may hold byte-identical
definitions differing only in which physical file supplies them. Content alone
therefore cannot tell a shadowing event from no event at all, and provenance
must participate in the comparison.

Reconciliation SHALL consume the published configuration snapshot: startup
and reload resolve bundle definitions from the snapshot revision current
when the transition was published, and SHALL NOT reread newer disk bytes
mid-operation. A file changing while a reload is in flight is picked up by
a later pass, not folded into the running operation.

Reconciliation completions SHALL be checked against the revision of the
affected hosting definition and dependency transition, not the bare
global generation: a startup overtaken only by an unrelated or
policy-only publication still completes under its own definition
revision, while a startup overtaken by a newer valid definition for the
same bundle does not mark the older definition ready. Failure status
alone SHALL NOT evict running bundles or sessions.

When resolved relay configuration sets `watch-bundles = false`, the relay SHALL
NOT start the bundle file watcher and SHALL ignore automatic bundle file add/remove/modify
events in any layer until relay restart; the manual republication trigger
(SIGHUP) SHALL still be honored and republishes bundles through the
ordinary pipeline.

#### Scenario: New bundle file detected at runtime

- **WHEN** a new bundle TOML file appears in the bundles directory of a layer
- **AND** no earlier layer shadows that identifier
- **AND** the relay is running with watching enabled by `relay.toml` or defaults
- **THEN** relay loads and starts the new bundle without restart
- **AND** subsequent connections to that bundle succeed

#### Scenario: A file appearing in an earlier layer shadows a loaded bundle

- **WHEN** a bundle file appears in a layer earlier than the one currently
  supplying a loaded bundle of the same identifier
- **THEN** relay reloads that bundle from the earlier layer's definition
- **AND** emits `runtime_bundle_reloaded` rather than `runtime_bundle_unloaded`

#### Scenario: Deletion reveals a later layer's definition

- **WHEN** a bundle file is deleted from the layer currently supplying it
- **AND** a file of the same identifier exists in a later layer
- **THEN** relay reloads that bundle from the revealed definition
- **AND** the bundle is not unloaded

#### Scenario: Edit to a shadowed file is inert

- **WHEN** a bundle file is modified
- **AND** an entry of the same identifier in an earlier layer shadows it
- **THEN** the effective definition is unchanged
- **AND** no reload or session disconnection occurs

#### Scenario: Byte-identical shadowing still reloads

- **WHEN** a bundle file appears in an earlier layer whose content is identical
  to the definition it shadows
- **THEN** relay reloads that bundle from the earlier layer
- **AND** deleting it again reloads from the revealed definition

#### Scenario: A change whose notification never arrives is still reconciled

- **WHEN** the effective bundle set changes
- **AND** no filesystem notification for that change is delivered to the relay
- **THEN** relay reconciles the change on the next recurring pass
- **AND** the resulting load, unload, or reload is the same as it would have been
  had the notification arrived

#### Scenario: Bundle removed from the effective union with active sessions

- **WHEN** a bundle's last remaining definition is removed from every layer
- **AND** one or more sessions are active in that bundle
- **THEN** relay emits `runtime_bundle_unloaded` to each active session before
  closing connections
- **AND** unloads the bundle from the runtime catalog

#### Scenario: Effective definition modified at runtime with active sessions

- **WHEN** the effective definition of a loaded bundle changes, whether by
  editing the file that currently supplies it in any layer
- **AND** one or more sessions are active in that bundle
- **THEN** relay emits `runtime_bundle_reloaded` to each active session before
  disconnect
- **AND** closes all connections
- **AND** reloads the bundle with the new configuration

#### Scenario: Watching disabled ignores every layer

- **WHEN** resolved relay configuration sets `watch-bundles = false`
- **THEN** no watcher is started for the bundles directory of any layer

#### Scenario: In-flight reload ignores a concurrent edit

- **WHEN** a reload of a bundle is running from its published snapshot
- **AND** the bundle file changes again before the reload completes
- **THEN** the running reload finishes from its snapshot without folding in
  the newer bytes
- **AND** a later reconciliation pass picks up the newer definition

#### Scenario: Stale startup cannot mark a newer definition ready

- **WHEN** a bundle startup began under an older snapshot revision
- **AND** a newer valid definition for the same bundle was published
  before the startup completed
- **THEN** the stale completion does not mark the bundle ready under the
  newer definition

#### Scenario: Policy-only publication strands no startup

- **WHEN** a bundle startup is running under its definition revision
- **AND** a policy-only publication commits before it completes
- **THEN** the startup still completes under its own definition revision
- **AND** no restart is forced by the unrelated publication

#### Scenario: Failure status alone evicts nothing

- **WHEN** a bundle scope publishes failed status
- **THEN** running bundles and sessions stand
- **AND** only a valid removal or replacement publication drives teardown

#### Scenario: Manual trigger republishes with watching disabled

- **WHEN** resolved relay configuration sets `watch-bundles = false`
- **AND** the operator fires the manual republication trigger after
  editing bundle files
- **THEN** the relay republishes through the ordinary pipeline
- **AND** admissions evaluate under the new snapshot
