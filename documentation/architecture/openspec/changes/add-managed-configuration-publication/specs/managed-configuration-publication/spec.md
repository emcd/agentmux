## ADDED Requirements

### Requirement: Effective at Publication

Hot authority in external configuration edits SHALL become effective
at successful serialized runtime publication, NOT at file
write/rename and NOT at the last reread a test happened to observe;
runtime-reconciled hosting applies online from the published
snapshot, and restart-only fields become desired at publication and
effective at restart — desired bytes are never called effective at
runtime. Managed administrative configuration writes SHALL NOT
report apply-success until their publication commits; an
already-effective healthy no-change acknowledgement is not
apply-success — it names the existing generation — and it is determined
under the same serialization as any commit. Desired-only and mixed
hot/restart-only writes are acknowledged with their activation split
stated (which fields are effective, which are desired-until-restart);
an unchanged desired-but-not-applied replay SHALL NOT be acknowledged
as healthy or already-effective.

#### Scenario: Edit has no effect before publication commits

- **WHEN** an operator saves a bundle file
- **AND** the runtime has not yet published the resulting candidate
- **THEN** admissions continue under the previously published snapshot

#### Scenario: Apply reports success only after commit

- **WHEN** a managed administrative write completes
- **THEN** the reported success implies the write's own publication
  committed (a generation exists where that write's hot
  bytes, provenance, and scope are effective; restart-only fields
  are desired-until-restart; runtime-reconciled hosting is accepted
  pending online application)
- **AND** publication acknowledgement (effective / desired /
  reconciliation-pending) is distinct from completion (observed
  applied)
- **AND** success does not claim no later publication has superseded it

#### Scenario: Managed no-op acknowledges without publishing

- **WHEN** a managed write's automatic candidate is digest-identical to
  the healthy published candidate for the intended write's
  bytes, provenance, and scope
- **THEN** no new generation is published
- **AND** the acknowledgement names the existing generation as a
  committed no-change

#### Scenario: Superseded-before-capture is named, not borrowed

- **WHEN** two writes coalesce so only the second write's bytes are
  captured, and the first write's intended input never becomes a
  built candidate
- **THEN** the first write is not acknowledged on the second write's
  generation
- **AND** its outcome is reported as superseded-before-capture,
  requiring re-issue
- **AND** once the intended candidate is captured — and a fortiori
  once published — a later racing write never relabels that capture
  superseded-before-capture

#### Scenario: Committed-then-overtaken keeps its commit-scoped ack

- **WHEN** a managed write's own publication commits
- **AND** a newer publication overtakes it afterwards
- **THEN** its acknowledgement stays commit-scoped to its own
  generation
- **AND** the later publication never rewrites that outcome

#### Scenario: Captured-but-discarded reports uncommitted, never borrows

- **WHEN** a managed write's intended candidate is captured but its
  build is overtaken, discarded, and recaptured without that write
- **THEN** the write is reported as uncommitted with an explicit
  superseded-after-capture result (or a retry) attributable to its
  own input
- **AND** it is never acknowledged on another write's generation

#### Scenario: Repeated failed managed attempt republishes failure

- **WHEN** a managed replay's candidate is digest-identical to a
  published failed scope
- **THEN** the run publishes the failed status anew with a new
  generation naming the existing failure
- **AND** the acknowledgement reports the committed failure, never
  apply-success

#### Scenario: Unrelated failure does not poison a healthy no-op

- **WHEN** a managed write's scope is digest-identical to the healthy
  published candidate for that scope
- **AND** an unrelated scope carries failed status
- **THEN** no new generation is published for the healthy scope
- **AND** the acknowledgement names the existing generation as a
  committed no-change for that scope, not a failure

#### Scenario: Desired-only write states its split

- **WHEN** a managed write changes only restart-only fields
- **AND** its publication commits
- **THEN** the acknowledgement states the fields are
  desired-until-restart, not effective
- **AND** it does not claim runtime effectiveness for desired bytes

#### Scenario: Mixed hot and restart-only write states both

- **WHEN** a managed write changes hot authority and restart-only
  fields together
- **AND** its publication commits
- **THEN** the acknowledgement states which fields are effective and
  which are desired-until-restart

#### Scenario: Unchanged desired-but-not-applied replay is not healthy

- **WHEN** a managed write replays bytes identical to a published
  desired-but-not-applied restart-only value
- **THEN** the acknowledgement does not report healthy or
  already-effective
- **AND** it restates the desired-until-restart split

#### Scenario: Managed write into failed scope acknowledges failure

- **WHEN** a managed write's candidate publishes failed status for its
  scope
- **THEN** the acknowledgement reports the committed failure with the
  scope, cause, and failed generation
- **AND** it does not rely on a watcher duplicate that never publishes

### Requirement: Immutable Published Snapshot and Generation Epoch

One configuration authority per runtime SHALL hold the effective snapshot:
resolved layers/source provenance, bundles and coder dependencies,
membership, compiled policy controls, users/operator configuration, and
relay-relevant settings. The snapshot SHALL be immutable once published.
Each publication SHALL advance an instance-bound monotonic generation
epoch; restoring old bytes SHALL NOT resurrect an old authority
generation.

#### Scenario: Same bytes republished advance the generation

- **WHEN** identical configuration bytes are published again later
  through a forced run
- **THEN** the generation epoch advances
- **AND** the earlier generation never authorizes a new admission

#### Scenario: Automatic duplicate is a no-op

- **WHEN** an automatic run captures bytes, provenance, and failure
  status identical to the published candidate, healthy or failed
- **THEN** no new generation is published
- **AND** the existing generation (or existing failed generation) is
  reported

#### Scenario: Provenance change over identical bytes commits

- **WHEN** an earlier layer shadows a bundle with byte-identical content
- **THEN** the candidate differs in provenance and commits a new
  generation

#### Scenario: Managed-write acknowledgement is commit-scoped

- **WHEN** a managed administrative write reports success
- **THEN** its publication committed (a generation exists where its
  hot bytes, provenance, and scope are effective, with restart-only
  fields desired and runtime-reconciled hosting pending as stated)
- **AND** publication acknowledgement is distinct from completion
  (observed applied)
- **AND** success does not claim no later publication has superseded it

#### Scenario: Snapshot contents are fixed at publication

- **WHEN** a snapshot is published at generation N
- **THEN** no later file edit alters that snapshot
- **AND** admissions under generation N observe identical configuration

### Requirement: Capture Validate Compile Pipeline

Candidates SHALL be built off the admission path: capture source bytes,
resolve the dependency closure, parse and validate cross-references,
derive the effective snapshot and change set. The publisher SHALL NOT
reopen a file halfway through consuming a captured candidate. Layered
semantics SHALL be preserved: first-layer-wins whole-file replacement,
union-by-bundle-id, optional-file absence, and no fallback through
malformed/unreadable earlier layers. Content digests SHALL identify
identical inputs together with source provenance and failure status;
digest-identical automatic candidates SHALL NOT publish a new
generation when the published candidate is healthy, while forced
runs SHALL always commit and provenance changes over identical
bytes SHALL always commit. A managed replay or forced run
digest-identical to a published failed scope SHALL publish the
failed status anew, naming the existing failure, and SHALL NOT
report apply-success; an automatic verification pass identical to
the published failed scope SHALL report the existing failed
generation with no new publication. Healthy and failed are
per-scope: an unrelated failed scope SHALL NOT turn a healthy
managed no-op into failed and SHALL NOT force a phantom
publication. The pipeline SHALL
be single-flight with the commit checked against the base generation:
a build overtaken by a newer publication SHALL be discarded and
recaptured, never committed over it. Each delivered notification,
periodic pass, and manual trigger SHALL enqueue one pipeline run; raw
filesystem events MAY be debounced into one notification, but
delivered runs SHALL NOT be batched.

#### Scenario: Malformed earlier layer blocks fallback

- **WHEN** an earlier layer holds a malformed file for an identifier
- **THEN** the candidate is invalid for that identifier
- **AND** no later layer's file supplies it by fallback

#### Scenario: Identical content suppresses duplicate publication

- **WHEN** captured bytes, provenance, and failure status digest-identical
  to the published candidate arrive through an automatic run
- **THEN** no new generation is published
- **AND** a failed-identical automatic result reports the existing
  failed generation without fresh sweep or inscription churn

#### Scenario: Overtaken build never overwrites

- **WHEN** a newer publication commits while a candidate build is in
  flight
- **THEN** the older build is discarded and recaptured
- **AND** it is never committed over the newer generation

### Requirement: Serialized Publication Barrier

Publication SHALL acquire the exclusive side of the per-runtime
admission/publication barrier. Final operation admission SHALL hold
the shared side continuously from reading the current snapshot
through the visible committed insertion — mailbox enqueue for
delivery, the authoritative state record for non-mailbox outcomes
(registration record, session admission record), the fixed filtered
result for read-only discovery (no persistent record required) —
and that insertion
completing under the span is the linearization point. There is no
directed pause: no reservation exists outside the span, nothing
becomes Committed by naming a fix before visibility, and queued
success SHALL be emitted only after the visible insertion completes
under the span. Under that span admission SHALL revalidate the
principal's live credential/registration binding and current
kind-specific authority and resolve and recheck the entire route
against the snapshot. A pause while holding the shared side blocks
the exclusive writer: the holder resolves first (inserts or rolls
back), releases, and only then does the writer commit. Admission
touching fenced authority cannot commit while fenced: it SHALL drop
guards before waiting or retrying, then recheck under a new span.
Capacity is checked and consumed atomically under
the span; unavailable capacity denies admission with no hold. A
failed insertion commits nothing: the entry stays Pending and
follows the typed-refusal path. Preparation MAY use older snapshots
for work avoidance, never as a grant. No path SHALL grant authority
by comparing a generation outside the span and committing after
unlocking. No file IO, process teardown/spawn, network calls, or
queue scanning SHALL run under the barrier; bounded enqueue and
registration-record insertion are the visible commit itself, not
scanning. Inner store/registry locks SHALL NOT be held while waiting
on the barrier. All authority-changing writes — scope updates,
credential mint/rotate/revoke, registration changes, and
configuration publications — SHALL commit
through
the exclusive side of the same barrier (or an equivalent guarded
generation-checked commit against the current generation, where the
generation check and the commit are one atomic step with no
validate-then-unlock gap), so the shared admission span and every
authority write are mutually ordered. Shutdown initiation is
gate-first and never waits for the exclusive side: the stop gate
SHALL publish immediately through an atomic gate that final
admission checks under the span, so entries arriving after the gate
cannot win admission and refuse once admitted to a span for their
typed refusal (pre-span fast refusal is permitted; the in-span gate
check is mandatory for attempts that enter a span), while exclusive admission-barrier release and
ordinary drain and teardown outside the barrier follow afterwards.
A paused span-holder that won the gate is not cancelled
for it; barrier completion is not drain. Commits whose durability spans
a deferred memory publication (notably scope replacement effective
on durable rename even when directory sync fails, per the frozen
`relay-identity` seam) SHALL use a separate mutation-in-progress
fence, because the barrier admits no file I/O: install the fence at
a short exclusive commit naming the affected authority, release the
barrier, perform the durable I/O outside it, then resolve and clear
the fence under short serialization — never holding any guard
across disk I/O. Admission touching fenced authority cannot commit
while the fence stands: it SHALL drop guards before waiting or
retrying, then recheck under a new span after resolution. Already
admitted work and unrelated scopes are unaffected and keep their
ordering. A durable failure before the effective point restores the
prior authority and clears the fence with no replacement published
(pre-rename failure); a durable success at the effective point
publishes the replacement and clears the fence even when follow-on
sync fails (post-rename effective), with the sync error reported as
indeterminate durability carrying the effective authority. The
concrete fencing primitive stays a design choice so long as it
provides install-before-attempt, no-hold-across-I/O,
drop-guards-then-recheck, and resolve-and-clear semantics.
Durable writers SHALL hold one owner per conflict domain from the
authoritative read and authorization through durable resolution and
the matching memory publication: no successor SHALL commit on an old
base, replace or clear another owner's fence, or publish memory out
of durable commit order. The baseline persists a whole-store image,
so disjoint principals are conflicting durable writers within that
image unless the implementation proves an equivalent merge or
ordering. The existing store-domain writer serialization is
preserved, or an equivalent protocol across socket, runtime, and
store writers — including compensation paths — with its ordering
against the barrier defined such that no store-lock/barrier cycle
can form. The writer lease or transaction is distinct from the
admission/publication guard: only the guard is forbidden across I/O,
and unrelated admissions outside fenced authority SHALL NOT wait on
a lease. Resolution SHALL be read from the actual effective record,
including the compensation path's own publication point where
compensation applies; where the effective record cannot be
determined the outcome SHALL fail closed. Every fence SHALL resolve
or explicitly fail; no fence SHALL stand unresolved indefinitely.
The uniform visible-insertion rule governs an admin request's own
admission — the authorization to act, with no I/O under the
barrier — never its durable effect, which lands at the request's
publication commit named by its acknowledgement.
Live bindings carry their last-committed generation; an admission
that prepared under a binding superseded before its span SHALL read
the new state under the span and revalidate-or-deny, never grant on
the stale binding. File-backed identity loading SHALL NOT move
under the barrier; live credential, scope, registration, and
shutdown state are consulted from memory-resident state that only
exclusive commits mutate. The frozen ordering and terminalization
clauses (`relay-identity` scope-update ordering, transport
terminalization bounds) stand unchanged; sweep effects are confined
to pending entries through their typed continuations and are
distinct from ordinary teardown and terminalization.

#### Scenario: Admission during publication uses one snapshot

- **WHEN** an operation is admitted while a publication commits
- **THEN** it is evaluated wholly against either the prior or the
  replacement snapshot
- **AND** never a mixture of the two

#### Scenario: Preparation never grants

- **WHEN** work was prepared against an older snapshot
- **THEN** final admission re-evaluates against the current snapshot
- **AND** stale preparation is discarded or replanned, never honored

#### Scenario: Scope update wins before insertion

- **WHEN** work was prepared under a scope covering a target
- **AND** a scope narrowing commits through the exclusive side before
  the admission's shared span begins
- **THEN** the admission reads the new state under its span and denies
  the now-out-of-scope target
- **AND** the stale preparation grants nothing

#### Scenario: Admission wins before scope update

- **WHEN** an admission's visible insertion completes under the span
  before a scope narrowing commits
- **THEN** the entry is Committed and may execute after the update
- **AND** the update does not retroactively cancel it

#### Scenario: Credential rotation during admission denies stale binding

- **WHEN** work was prepared under a credential binding
- **AND** the credential rotates through an exclusive commit before
  the admission's shared span begins
- **THEN** the admission reads the rotated binding under its span
- **AND** revalidates-or-denies instead of granting on the old
  credential

#### Scenario: Shared span blocks the exclusive writer

- **WHEN** an admission pauses while holding the shared side
- **THEN** the exclusive writer cannot commit until the span releases
- **AND** the holder inserts or rolls back before release

#### Scenario: Read-only discovery fixes its filtered result

- **WHEN** a read-only discovery completes final admission
- **THEN** its fixed filtered result is authoritative as of the span
- **AND** no persistent record is required for that guarantee

#### Scenario: Shutdown gate refuses later admission while holder resolves

- **WHEN** an admission pauses while holding the shared span, having
  already passed the gate
- **AND** shutdown publishes the stop gate
- **THEN** a later admission may fast-refuse pre-span, and its
  in-span gate check — mandatory for attempts that enter a span —
  refuses
- **AND** the in-span gate observation orders the holder's admission
  against the stop, while visible insertion still orders against
  snapshot and scope publication
- **AND** the earlier holder resolves (inserts or rolls back) before
  release
- **AND** exclusive barrier release and ordinary drain and teardown
  outside the barrier follow, without cancelling a holder that
  already won the gate

#### Scenario: Overlapping rotation then scope keep one order

- **WHEN** a credential rotation and a scope update target the same
  record, rotation durably committing first
- **AND** the scope update chains on the rotation's committed base and
  commits before a waiting admission's readmission
- **AND** an admission touching that record waits on the fences
- **THEN** memory publishes in durable commit order
- **AND** the waiting admission rechecks after both resolve and is
  evaluated under the combined result

#### Scenario: Waiter between two fences observes the first record

- **WHEN** a credential rotation durably commits and clears its fence
- **AND** a scope update's fence is still pending
- **AND** a waiting admission reacquires between the fences
- **THEN** the admission is evaluated under the first committed
  record alone
- **AND** the combined result applies only when the second
  fence/commit wins before readmission

#### Scenario: Overlapping scope then failed rotation fails closed or restores

- **WHEN** a scope update and a credential rotation target the same
  record, scope durably committing first
- **AND** the rotation then fails before its effective point
- **AND** an admission touching that record waits on the fences
- **THEN** the scope replacement stands and the rotation restores the
  prior credential binding, preserving the preceding scope change
- **AND** no writer replaces or clears the other's fence, and no
  memory publishes out of durable commit order
- **AND** the waiting admission is evaluated under the resolved
  combination

#### Scenario: Indeterminable effective record fails closed

- **WHEN** a fenced durable write completes but the actual effective
  record cannot be determined
- **THEN** the outcome fails closed rather than restoring or
  publishing on assumption
- **AND** this indeterminacy outcome is distinct from a proven
  pre-rename failure, which restores the prior record

#### Scenario: Admin request admission is not its durable effect

- **WHEN** an authorized admin request is admitted under the span
- **THEN** its admission authorizes the act with no I/O under the
  barrier
- **AND** its durable effect lands at its publication commit, which
  its acknowledgement names
- **AND** admission alone, without a publication, commits nothing:
  the acknowledgement distinguishes admitted-awaiting-effect from
  committed, and never implies every admitted attempt committed

#### Scenario: Non-mailbox outcome fixes its authoritative record

- **WHEN** a non-mailbox operation completes final admission
- **THEN** its authoritative state record (registration record,
  session admission record) is written under the same span
- **AND** success is emitted only after that write completes

#### Scenario: Admission during a rename fence drops guards and rechecks

- **WHEN** a scope replacement installs its mutation-in-progress fence
- **AND** an admission touching the affected authority arrives before
  resolution
- **THEN** the admission drops guards before waiting or retrying
- **AND** rechecks under a new span after the fence clears
- **AND** it never commits under the old authority once the durable
  attempt has begun

#### Scenario: Fence never held across disk I/O

- **WHEN** a fenced durable attempt performs rename and directory sync
- **THEN** no barrier guard is held across that I/O
- **AND** admissions touching other authorities proceed normally

#### Scenario: Pre-rename failure restores old authority

- **WHEN** a fenced scope replacement fails before the effective rename
  point
- **THEN** the prior authority is restored and the fence clears with no
  replacement published
- **AND** subsequent admissions use the prior authority

#### Scenario: Directory-sync failure keeps the replacement effective

- **WHEN** a scope rename succeeds but directory sync fails
- **THEN** the replacement is the effective authority
- **AND** the caller receives the indeterminate-durability error
  carrying the effective replacement scope
- **AND** subsequent admissions use the replacement, not the old grant

### Requirement: Pending-Only Sweep

Publication SHALL sweep pending (not finally admitted) operations: each
swept entry is revalidated once through the original typed
response/reply continuation and rejected only when validity actually
lapsed; generation mismatch alone SHALL NOT reject. Lifecycle states
are normative: Pending is prepared but not finally admitted;
Committed means the visible insertion completed under the span at a
generation; Running is
execution started; Terminal is finished through write-once
terminalization. Sweep and dequeue SHALL share one ownership
discipline: a still-valid pending entry commits exactly once at final
admission; a lapsed pending entry is rejected exactly once through its
original continuation; an entry is rejected or committed, never both.
A terminal rejection SHALL be fixed and its sole ownership claimed
under the current span — or an equivalent atomic
generation/live-binding-checked transition against the then-current
snapshot — with the typed continuation delivered outside the span;
the sweep SHALL NOT perform work on the exclusive publication path.
Revalidation MAY repeat across spans; a terminal rejection SHALL NOT
be re-decided. A repair published before the claim wins and the
entry revalidates; a claim fixed under a current denial stands
terminal through later repairs.
Committed, running, and terminal work SHALL NOT be revoked, purged,
or re-authorized by a sweep. Sweep effects are confined to pending
entries and SHALL NOT terminalize mailbox members or substitute for
ordinary teardown.

#### Scenario: Still-valid pending entry commits once

- **WHEN** a publication marks a pending entry stale by generation
- **AND** the entry is still valid under the current snapshot
- **THEN** final admission commits it exactly once
- **AND** the sweep does not also reject it

#### Scenario: Lapsed pending entry rejected once through its continuation

- **WHEN** a publication removes the namespace a pending entry targeted
- **AND** the entry reaches final admission afterwards
- **THEN** it is rejected exactly once with its original typed response

#### Scenario: Repair published before the claim wins

- **WHEN** a sweep observes denial at generation G
- **AND** a repair publishes at G+1 before the rejection is claimed
- **THEN** the entry revalidates under the current snapshot
- **AND** it commits if valid, with no terminal rejection recorded

#### Scenario: Denial current at the claim stands terminal

- **WHEN** a rejection is fixed and claimed under a current denial
- **AND** a repair publishes afterwards
- **THEN** the terminal rejection stands and the continuation is
  delivered once
- **AND** the later repair does not revive the entry

#### Scenario: Committed work survives publication

- **WHEN** an operation committed before a publication narrows policy
- **THEN** the publication does not revoke or re-authorize it
- **AND** this promises no survival through a valid hosting
  transition's ordinary target teardown, nor replay into replacement
  targets

### Requirement: Authority Failure Status

Malformed or unreadable authority configuration SHALL publish explicit
failed/unavailable status for the affected scope, denying new dependent
admissions until repaired; already-admitted sessions SHALL NOT be torn
down by the failure, and failure status alone SHALL NOT evict running
targets. Normative scope classes: per-bundle or provenance faults deny
new admissions of the affected bundle only; shared coder or policy
dependency faults deny new admissions of dependent bundles only;
users/operator authority faults deny new session and user admissions;
foundational relay-settings faults deny new admissions depending on
those settings under a conservative enclosing scope; presentation-only
faults SHALL NOT enter the authorization path. When a broken source
prevents enumeration of its own dependents, the publisher SHALL fail
the smallest enclosing scope whose dependency closure provably covers
the affected set. When the broken source is foundational — governing
every new admission — or the unreadable effective layer leaves the
affected set unresolvable, the conservative outcome is fail-closed:
all dependent admissions are denied, explicitly, even when that set
happens to be every operation. Admissions whose dependency closure
provably excludes the failed scope SHALL still progress; the failed
status and its denials SHALL install atomically at the publication
commit. Host and
catalog definitions remain available for cleanup through
diagnostics-only paths that cannot grant admission; a concrete typed
refusal SHALL carry a stable code with scope, cause, and failed
generation in its details, evaluated with failure-status precedence
before any last-good data, and last-good data SHALL NOT be consulted
for grants. Every failure publication SHALL
emit a machine-readable inscription event naming the scope, the cause,
and the failed generation. The configuration check SHALL report
published failure status (runtime truth) the way it reports validation
errors today, and SHALL report currently-invalid disk bytes differing
from the published snapshot as unpublished-invalid, distinct from
published-failed. When the relay or its published status is
unreachable, the check SHALL report status-unavailable and SHALL NOT
claim runtime health from disk alone; a disk-only check reports disk
validity only, never runtime health. A repaired disk under a still-failed
runtime SHALL be reported as published-failed with the repaired disk
noted as unpublished, never as healthy. The check reads the
instance- and root-bound current publication of the local runtime;
it SHALL NOT infer runtime status from logs or disk, and this
contract implies no new wire surface. An invalid replacement
SHALL preserve running sessions and SHALL NOT be treated as a
remove/reload teardown: valid removal follows existing lifecycle
teardown, valid repair clears the status on the next publication.
Last-good data SHALL be retained for diagnostics/cleanup and SHALL NOT
serve as an invisible fallback grant. Pure presentation failures SHALL NOT become
relay-wide authorization outages. Restart-only (no-watch) operation
SHALL publish at startup with the same commit semantics rather than
restoring per-request disk reads.

#### Scenario: Unreadable authority denies new admissions

- **WHEN** authority configuration for a scope becomes unreadable
- **THEN** new admissions depending on that scope are denied with a
  typed failure
- **AND** already-committed work is unaffected

#### Scenario: Failure status clears on repair

- **WHEN** the authority configuration is repaired and a publication
  commits
- **THEN** dependent admissions are evaluated normally again

#### Scenario: Failure is observable without polling admissions

- **WHEN** a failure publication commits
- **THEN** an inscription event names the scope, the cause, and the
  failed generation
- **AND** the configuration check reports the published failed scope

#### Scenario: Check distinguishes unpublished-invalid disk

- **WHEN** the published snapshot is healthy
- **AND** current disk bytes are invalid and differ from it
- **THEN** the configuration check reports unpublished-invalid disk,
  distinct from published-failed status

#### Scenario: Invalid replacement preserves running sessions

- **WHEN** a published bundle is replaced by malformed bytes
- **THEN** the affected scope publishes failed status
- **AND** running sessions are preserved (no remove/reload teardown)
- **AND** new dependent admissions are denied until a valid repair
  publishes

#### Scenario: Independent scopes progress during a scoped failure

- **WHEN** one bundle's source is malformed
- **THEN** admissions whose dependency closure provably excludes the
  failed scope evaluate normally
- **AND** only the affected scope denies new admissions

#### Scenario: Foundational breakage fails closed explicitly

- **WHEN** a broken foundational source governs every new admission
- **THEN** all dependent admissions are denied with the typed refusal
- **AND** the denial names the enclosing scope, cause, and failed
  generation rather than implying partial availability

#### Scenario: Refusal carries stable failure precedence

- **WHEN** a dependent admission is evaluated under a published failed
  scope
- **THEN** the refusal carries its stable code with scope, cause, and
  failed generation
- **AND** last-good data is not consulted for the grant

#### Scenario: Offline check reports unavailable, never healthy

- **WHEN** the relay or its published status is unreachable
- **THEN** the configuration check reports status-unavailable
- **AND** it does not claim runtime health from disk alone

#### Scenario: Repaired disk under failed runtime stays failed

- **WHEN** disk bytes are repaired but the runtime still publishes
  failed status
- **THEN** the configuration check reports published-failed
- **AND** notes the repaired disk as unpublished rather than healthy

### Requirement: Manual Republication Trigger

The relay SHALL offer an operator trigger (SIGHUP) that forces a complete re-reconciliation from current disk bytes: re-capture,
re-validate, and republish as one ordinary publication, or publish the
failure status when the bytes are still bad. The trigger SHALL join the
ordinary pipeline queue with the same ordered commit, barrier, and
sweep — never a side channel — and SHALL be honored in restart-only
(no-watch) operation where automatic triggers are ignored. A forced run
SHALL always commit, even over identical bytes. A repealed bad change that
leaves no watcher event SHALL still be picked up this way. Restart-only
operation SHALL use the same trigger as its reload path short of
restart.

#### Scenario: Repealed bad change recovered via manual trigger

- **WHEN** an invalidating change is reverted without producing a
  watcher event the relay acts on
- **AND** the operator fires the manual trigger
- **THEN** the relay re-captures, re-validates, and republishes
- **AND** a still-bad configuration publishes failure status instead

#### Scenario: No-watch reload without restart

- **WHEN** the relay runs with watching disabled
- **AND** the operator fires the manual trigger after editing files
- **THEN** the relay republishes from current disk bytes
- **AND** admissions evaluate under the new snapshot

### Requirement: Reconciler Consumes the Snapshot

The reconciler SHALL consume the same published snapshot that admission
uses; it SHALL NOT reread newer disk bytes during startup or reload.
Publishing a changed or removed bundle SHALL atomically close admission
to the affected old hosting generation and invalidate affected
registration bindings at the publication commit; asynchronous
reconciliation then stops or rebuilds under existing lifecycle rules.
Reconciliation completions SHALL be checked against the revision of the
affected hosting definition and dependency transition, not the bare
global generation: a startup overtaken only by an unrelated or
policy-only publication SHALL still complete under its own definition
revision, while a startup overtaken by a newer valid definition for
the same bundle SHALL NOT mark the older definition ready. A startup overtaken by a newer hosting or dependency revision for
the same definition SHALL NOT have its side effects adopted as the
newer generation: stale processes,
registrations, or handles SHALL be fenced, drained, or otherwise
isolated before any reuse, and only the newer definition's own
completion marks readiness. A startup overtaken only by a
policy-only or otherwise unrelated publication still completes
normally under its own definition revision. Failure
status alone SHALL NOT evict running targets: published failure
preserving running sessions is distinct from a valid hosting
transition's ordinary terminalization, which still tears down old
targets under existing lifecycle rules. Committed entries are
unaffected by later publications in that no sweep or policy change
re-authorizes, purges, or cancels them; that is no promise of
surviving target teardown on a valid hosting transition, and
committed entries are never replayed into replacement targets.
Each snapshot field SHALL carry an activation classification with
three classes: hot authority is effective at publication;
runtime-reconciled hosting (per-bundle builds, target restarts and
rebuilds) is applied online by the reconciler consuming the
published snapshot; restart-only fields (listeners, outbound
managers, credential enforcement mechanics) are desired at
publication and applied at restart. Published status SHALL show
desired-versus-applied with an explicit restart-required marker. A
publication SHALL NOT attest that restart-only effects took place,
start an alternate authority path, or admit against a new desired
definition using an old runtime: admission evaluates restart-only
fields from the applied values until restart, validates
cross-references against the applied-plus-hot view, and applies
failure precedence on that view; newer hot authority SHALL NOT
assume unapplied prerequisites.
Policy-only changes
SHALL need no target restart. Hold SHALL NOT become Run because a file
changed. A newer coder definition SHALL invalidate dependent bundles
even when their own file fingerprint is unchanged.

#### Scenario: Reload closes admission before rebuild

- **WHEN** a changed bundle is published
- **THEN** new admissions against the old hosting generation stop
- **AND** reconciliation rebuilds under the new revision

#### Scenario: Policy-only change restarts nothing

- **WHEN** a publication changes only policy controls
- **THEN** no target is restarted
- **AND** new admissions evaluate under the new controls

#### Scenario: Policy-only publication during startup strands nothing

- **WHEN** a bundle startup is running under its definition revision
- **AND** a policy-only publication commits before it completes
- **THEN** the startup still completes under its own definition revision
- **AND** no restart is forced by the unrelated publication

#### Scenario: Newer hosting definition supersedes an old startup

- **WHEN** a bundle startup began under an older valid definition
- **AND** a newer valid definition for the same bundle publishes before
  the startup completes
- **THEN** the stale completion does not mark the older definition
  ready
- **AND** the next attempt runs under the newer definition

#### Scenario: Failure status alone evicts nothing

- **WHEN** a scope publishes failed status
- **THEN** running targets stand
- **AND** only a valid removal or replacement publication drives
  lifecycle teardown

#### Scenario: Restart-bound admission uses applied values

- **WHEN** a publication changes a restart-only field
- **AND** the runtime has not restarted
- **THEN** admission evaluates that field from the applied values
- **AND** published status marks the new values desired with
  restart-required
- **AND** cross-references and failure precedence resolve against
  the applied-plus-hot view, never assuming unapplied prerequisites

#### Scenario: Runtime-reconciled hosting applies online

- **WHEN** a publication changes per-bundle hosting definitions
- **THEN** the reconciler applies them online from the published
  snapshot without restart
- **AND** restart-only fields in the same publication stay
  desired-until-restart

#### Scenario: Publication attests nothing restart-bound

- **WHEN** a forced or changed publication commits over restart-bound
  fields
- **THEN** it does not attest those effects took place
- **AND** no alternate authority path starts before restart

#### Scenario: Stale startup side effects are isolated, not adopted

- **WHEN** a startup is overtaken by a newer hosting or dependency
  revision for the same definition
- **THEN** its processes, registrations, or handles are fenced,
  drained, or isolated before any reuse
- **AND** only the newer definition's own completion marks readiness
