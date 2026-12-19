# Adapter Supervisor

Relay-side supervision for adapter child processes: spawn, bind,
fence, replace, and retire — with a proof obligation. A replacement
generation is admitted only after the superseded generation's
cessation is supervisor-observed out-of-band. Nothing here trusts
the adapter: verdicts come from the owner's own observation, never
from adapter declarations.

## Layout

| File | Owns |
|------|------|
| `owner.rs` | The supervisor: slot state machine, launch/bind, retire, admit, teardown. The only path that spends generations or publishes replacements. |
| `bound/` (`mod.rs` + `tests.rs`) | A bound generation: child, pipes, fence, cessation predicate. |
| `process/` (`mod.rs` + `tests.rs`) | Spawning (own process group, piped stdio, containment pipe) and out-of-band signaling with recorded outcomes. |
| `bind.rs` | Hello validation, limit resolution, envelope checks. |
| `generation.rs` | Instance-bound monotonic generation ledger. |
| `store.rs` | Per-generation immutable resume namespaces, explicit import, hydration. |
| `fence.rs` / `lifecycle.rs` / `watchdog.rs` / `pipe.rs` / `config.rs` / `failures.rs` | Fence primitive, lifecycle events, in-flight bounds, bounded pipe IO, config validation, typed failures. |

## What gets spawned

Exactly one thing: the configured adapter executable. The
operator names it through configuration, never inline: an
execution profile in `profiles/<id>.toml` may name an adapter
registration in `adapters.toml` (absolute executable, or a
builtin shipped sibling resolved by install-dir discovery —
never PATH), and load-time preflight resolves member → profile
→ registration into one immutable launch record. The transports
dispatcher's `build_supervisor_config` maps that record to an
`AdapterSupervisorConfig`: Pty/Tmux compose through the live
`adapter_backends::launch` builders (the dispatcher then sets
`payload_sweep_required` itself for both transports), ACP
through its provisional documented-argv mapping pending the ACP
lane's authoritative body. The supervisor adds the target and
executable flags itself and launches the child in its own
process group with piped stdio. The wire carries no profile
tag: launch identity comes from the trusted registration.

When a member's profile carries a registration, the delivery
worker hosts a supervised generation for its targets: launch
and bind at worker generation build, fence-gated retire/admit
across replacements on one supervisor instance (one resume
store), retire at worker stop. Since activation, delivery
traffic rides the supervisor pipe through the wire transport
exclusively — generation build constructs no in-process
transport for a supervised target (exactly one payload owner),
and launch/bind failures surface through the worker's
construction-failure path as typed errors.

The adapter binaries are separate lane deliverables:
`agentmux-adapter-pty` / `agentmux-adapter-tmux` (Pty lane,
landed) and `agentmux-adapter-acp` (ACP lane, pending). The
reference `agentmux-adapter` remains the non-shipped test
oracle. The `agentmux-poc-acp` / `agentmux-poc-pty` binaries
are standalone drivers/POCs and are never spawned by the
relay.

## Lifecycle

One slot per target, moved only by the owner:

`Idle → Starting → Live → Retiring → Retired → (admit) → Starting → Live …`

`FailedStop` is the fail-closed parking state: any teardown whose
cessation is unproven lands here and blocks ordinary launch. A
non-uncertain `FailedStop` (bound expired with clean but
incomplete observations) may still recover through a later
owner-controlled retire proof on the same handle — never a new
launch, never a caller verdict. An uncertainty-poisoned handle
can never produce a positive proof under the same supervisor:
same-supervisor recovery is impossible by construction (see
below); only out-of-band operator cleanup plus a supervisor
restart reopens the target. `Drop` on a handle terminates only —
it never moves a slot and never certifies anything.

Generations are issued monotonically per (instance, target), never
reused. The ledger counts *spent* numbers; the slot carries
*admission authority*. A failure proof (`RetiredAdapter`) is
owner-bound (target, generation, verdict, instance), unforgeable
(private fields, single constructor), and consumed atomically with
the `Retired → Starting` transition.

## Cessation predicate

Positive requires all four, observed by the owner. For
may-daemonize deployments (tmux/pty mappings set
`payload_sweep_required`) those four are never sufficient: a
payload that setsids out of the group and sheds every
inherited fd satisfies them while alive, no group signal can
reach it, and a ppid sweep can never prove the full effect
set (a helper may have launched a payload and exited between
scans). Those deployments capture the ppid-chain candidate
set before the first fence signal, SIGKILL live candidates by
direct pid (identity pinned through the signal) as cleanup
evidence, and always resolve the downgrade (FailedStop,
unswept set recorded on the retire proof) — certification
waits on owner-held containment through reparenting.
Enumeration failure downgrades permanently; unreachable never
counts as ceased:

1. Direct child exited (reaper error latches uncertain — it is
   never treated as pending).
2. Protocol stdout reached EOF (no tracked write end open).
3. Containment pipe reached EOF (an extra inherited write end
   every descendant holds unknowingly; only a deliberate
   close-everything escapee drops it — for sweep-required
   deployments the sweep still runs as cleanup evidence, but
   the verdict downgrades regardless).
4. The process group is empty (null-signal check).
5. Payload sweep quiet (sweep-required deployments only).

Any uncertain observation (read error, unmappable group state,
reaper error, or missing containment) latches per-handle: that
handle is permanently disqualified — it can never produce a
positive proof, in this or any later retire under the same
supervisor. This is distinct from a bounded negative attempt
(bound expired with clean but incomplete observations), which
parks the slot failed/stopped yet stays recoverable through a
fresh owner-controlled retire proof. Certification latches too,
and revokes PID signaling so no later call can touch a reused
group. Failed binds return the live handle itself
(`UncertainCleanup`) so the caller owns recovery via
retire-then-admit; dropping it wedges the target failed-closed.

## Descriptor lifetime: no inheritable window by construction

The containment rendezvous is a FIFO in a securely created
private directory (`0700`, unique per spawn, fail-if-exists with
retry), not a pipe pair, precisely to eliminate the inheritance
race: `mkfifo` creates an inode, not a file descriptor, so there
is never a bare inheritable end in any thread. The parent opens
its read end `O_CLOEXEC` atomically (std sets `CLOEXEC` on open)
and `O_NONBLOCK` (open never blocks) and records its filesystem
identity; the write end does not exist until the forked child
opens it post-fork in `pre_exec` — where the child is
single-threaded, so nothing else there can fork — with
`O_NONBLOCK` (never hangs, even with no reader), then dups it to
the fixed containment fd. The child fstats what it opened and
refuses the spawn unless device, inode, and fifo-ness match the
supervisor's end, so both opens are bound to the same object even
if the path were swapped mid-setup. A Drop-guarded setup owns the
directory from creation, so every failure path unlinks the fifo
and removes the directory — no setup error runs before cleanup
ownership exists, and no leak or stale rendezvous survives one.

No process-wide spawn lock is needed or wanted: with no bare fd
existing anywhere, there is nothing for another thread's fork to
pick up, and cross-subsystem locking would serialize unrelated
spawns (and wedge them behind unrelated waits). The unit tests
pin the pair semantics (CLOEXEC-from-birth, holder-blocks-EOF,
closed-EOF, exact identity match/mismatch, Drop cleanup, and a
readerless open that refuses immediately instead of hanging); the
concurrent-retirements integration test exercises overlapping
generations end to end.

Verification gap, carried explicitly: no test drives a real
forked child through a failing child-side setup (nonmatching
endpoint, missing reader with a live FIFO), because production
always holds a reader at spawn time and a swapped path cannot be
arranged deterministically. The helper logic those paths run is
unit-covered; a failing child setup surfaces as an ordinary
bounded spawn refusal.

## Resume continuity

Each generation persists into its own immutable namespace and never
mutates another's. One staged `(snapshot, source)` image is used
for both the handshake and the atomic publication import, so the
two can never disagree about which namespace continuity comes
from. The source is the last *published* namespace — the retired
process predecessor is slot authority, never resume evidence.
Cross-restart import is unsupported: a fresh instance id starts
with empty currency.

## Failure classification

What the supervisor guards against, and what it deliberately does not:

| Failure | Likelihood | Guard | Keep? |
|---|---|---|---|
| Child dies but descendant holds a pipe open | Common (any shell-out, background worker) | Stdout + containment EOF conjuncts | Yes — cheap, load-bearing |
| Concurrent launch / replacement races | Certain under load | Atomic check-and-reserve `Starting`; proof-consuming transition | Yes — real races, caught by tests |
| Stale or foreign proof admitted | Possible across restarts | Instance-bound, slot-matched, single-use proofs | Yes — small, load-bearing |
| Handshake vs. publication resume mismatch | Certain eventually | Single staged source used for both | Yes — was a real divergence |
| Spawn refusal wedging the slot | Certain (bad deploys) | Rollback to `Idle` / `Retired` (known absence, nothing to fence) | Yes — small |
| Uncertain teardown (signal outcome unknown, read error) | Rare | Uncertainty latch + `FailedStop` + handle return for recovery | Yes — defensive, contained |
| Deliberate detach (close-all-fds + leave the group) | Deliberate subversion only; indistinguishable from exit by pipe/group observation alone | For may-daemonize deployments the payload sweep (pre-signal capture, direct-pid kill) plus downgrade-on-unenumerable fails closed; cooperative deployments rely on the adapter contract prohibition | Sweep surfaces the collateral (daemonizing payloads are normal for tmux/pty, not subversion); prevention (seccomp) was built and removed as over-engineering; see history note |
| x86-32 ABI confusion, arch-specific filter bugs | Only exists with a syscall filter | None (no filter) | N/A |
| Effects delegated outside the OS process set (files, external RPCs, third-party work still running) | Normal operation | Outcome machinery (single-commit authority, superseded rejection, unknown outcomes), never the replacement gate | Documented as out of scope for the gate |

The cutoff line: the supervisor enforces what it can observe
(processes, pipes). It does not police adapter internals, and it
does not retract completed external effects.

## Effect-class ownership

| Effect class | Owner | Mechanism |
|---|---|---|
| Live in-group descendant processes | Supervisor | Group kill reaches every in-group member; containment EOF observes every tracked write-end holder |
| Holders of tracked write ends to supervisor-provided pipes | Supervisor | EOF conjuncts: a live holder blocks certification (a fail-closed wedge, never a false proof) |
| Fds the adapter opens itself, held by live processes | Supervisor, via the holder process | Group check covers the holder |
| Completed external effects (files, sent RPCs) | Application / outcome layer | No retraction; idempotent resume, unknown outcomes |
| Accepted-elsewhere work still running at replacement time | Application / outcome layer + adapter contract | Superseded-generation rejection of late results; prohibition below |
| Deliberately breaching adapter (full detach: close-all + leave group) | Out of scope for cooperative deployments; supervisor-owned sweep for may-daemonize deployments | Cooperative: classified as contract breach, never certified safe. Sweep-required: captured pre-signal and killed by direct pid, or downgraded (FailedStop + unswept set recorded) when enumeration cannot prove the set |

## Trust boundary

Enforced: group signals reach every in-group descendant process,
and pipe EOF observes every holder of a tracked write end to the
supervisor-provided pipes. An escaped descendant that still holds
a tracked write end is not signaled — it blocks certification via
the missing EOF instead, and the slot stays failed/stopped for
owner recovery, which succeeds when the holder exits or is
reaped out-of-band by the operator. A fully detached escapee
(closed every tracked write end AND left the group) defeats the
four conjuncts by construction; for may-daemonize deployments
the payload sweep runs as cleanup evidence and the fence
downgrades (FailedStop plus the unswept set) instead of ever
certifying Positive on ppid evidence alone — a helper may have
launched a payload and exited between scans, reparenting it
beyond any later walk, so sweep quiet can never prove the full
effect set. It is classified as contract breach
when the deployment is cooperative — never as certified safe
replacement, and never as a tested runtime observation. Spawn
refuses when the containment pipe cannot be installed. Not
covered: effects already delegated outside the OS process set are
neither observed nor retracted at retirement, and late results
from superseded generations are rejected (not awaited) while
unknown outcomes are never blindly retried — the gate stops a
second live driver, it does not unwind the first driver's
external footprint, and it is not proof that delegated work has
stopped. Externally held resources are never auto-released.
Uncertain observations fail closed (`FailedStop`), never
certify. Certification additionally revokes PID signaling: after
a positive verdict, `terminate`/`kill` short-circuit without
syscalls, so a stale numeric PGID can never reach a reused
group — including across reap.

## Restart behavior (unimplemented slice — called out explicitly)

A fresh supervisor instance starts with empty currency (a new
instance id): stale generations are never readable, foreign
proofs are rejected, and no traffic flows under an orphan's
generation. What this slice does NOT do is the frozen contract's
restart-cleanup requirement — out-of-band termination of prior
adapter processes left running by a previous supervisor
lifetime, then relaunch, never re-bind. Fresh ledger currency
implies nothing about process cleanup and is not claimed as
such: that requirement is unimplemented and unverified here.
Operators must ensure old adapter processes are dead before a
new supervisor takes the same target, until restart cleanup is
implemented and tested. The frozen no-adoption / restart-orphan
clause is unchanged by this slice and by the cooperative
decision.

## Adapter author guide

The supervisor fences out-of-band and never negotiates shutdown,
so adapters must be written to die cleanly:

- On SIGTERM: stop accepting new work, flush what you can, and
  exit promptly. The supervisor waits only a bounded grace, then
  escalates to SIGKILL.
- Do not detach: no setsid/setpgid daemons, no double-fork
  runaways. Detachment is prohibited by the adapter contract. A
  descendant that keeps a tracked write end open wedges your
  target failed/stopped (the EOF stays missing) until it exits —
  that wedge is the supervisor working as designed. A full
  detach (close everything AND leave the group) is worse: on
  cooperative deployments the supervisor cannot see it at all,
  and any certification that follows is a contract breach, not
  proof your old generation stopped. On may-daemonize
  deployments (tmux/pty) the supervisor instead sweeps captured
  payloads by direct pid before certifying, and downgrades to
  failed/stopped when it cannot enumerate them.
- Clean up your resources on every exit path: close what you
  opened, reap what you spawned. Leaked descendants block
  replacement until they exit — the supervisor will kill the
  group, but orphaned grandchildren outside it wedge your target.
- Do not delegate generation-owned work to processes outside
  your group that outlive you: late results tagged with a
  superseded generation are rejected, and unknown outcomes are
  never retried blindly. Make downstream effects idempotent.
- Persist resume state early and often through `persist_state`;
  hydration serves the last published image to your replacement.

## Platform notes

Unix with process groups and POSIX pipes. Spawn refuses with a
typed permanent fault when the containment pipe cannot be
installed. XNU (macOS) answers `EPERM` — not `ESRCH` — for a
`killpg` against a group whose members are all unreaped
zombies, where Linux reports the group present; the fence
reads that `EPERM` as group-exists (never as cessation) and a
real group signal that draws `EPERM` stays honestly
`Uncertain`, so the zombie-until-reaped shape holds on both.
History: a Linux-only seccomp detach filter existed
briefly to make escape impossible; it was removed as
over-engineering in favor of observation plus this guide — the
full filter, its synthetic-ABI policy tests, and the rationale
are preserved in the project notebook for reconsideration if a
deployment ever faces a genuinely adversarial adapter.
