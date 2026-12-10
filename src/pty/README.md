# src/pty/

Pty transport: libghostty-vt-backed delivery with portable-pty child process
management. Compiled only when the `pty` Cargo feature is enabled; the default
`cargo build` does NOT pull libghostty-vt or portable-pty and does NOT invoke
Zig.

Eager startup is implemented: bring-up elects the target's delivery worker
through the shared registry election, and the child is spawned inside the
elected worker's first generation build. Two ordering rules keep that
construction honest, both owned by the relay side:

- Reader-first startup: the reader thread spawns before the worker thread,
  so no worker-thread terminal publish can precede a construction error
  that is still being recorded.
- Record-before-mirror: on synchronous startup failure the transport
  reports locally only; the relay wrapper records the construction error
  first and publishes the registry `Unavailable` afterwards, so a prime
  wait never observes `Unavailable` with a cause still in flight.

Work-in-progress: respawn-monitor follow-ups (restart after `Unavailable`
is rejected pending a teardown-then-restart path; `Recovering` transitions
are not emitted).

Build-time prerequisites (Zig 0.15.x on PATH, optional outbound network access
for the vendored ghostty clone) and the upstream escape hatches
(`GHOSTTY_SOURCE_DIR`, `GHOSTTY_ZIG_SYSTEM_DIR`, `libghostty-vt-sys/pkg-config`)
are documented in `documentation/development/README.md` Zig-free Pty Builds.

## Module layout

- `command` — tokenization helpers for the per-coder `initial_command`.
- `delivery` — `PtyDeliveryWriter`, this transport's half of the shared
  delivery-loop executor. The worker thread is the only one that can apply
  bytes to the libghostty-vt terminal (the terminal is `!Send + !Sync`), so the
  terminal lives there and the loop comes to it. Readiness is evaluated against
  that terminal directly rather than through the snapshot channel, because this
  thread is the one that would answer such a request. Every entry is its own
  packing unit — one entry per plan, buffered and written as one primitive — so
  each member's evidence is its own write's result and no group-wide outcome is
  applied. `wait_for_work` is overridden so the terminal keeps being fed and
  keeps answering snapshot requests while the executor is idle. Evidence stays
  at the primitive level: a successful master write reports `Submitted`, except
  that a unit rendered without a trailing newline reports
  `SubmissionUnknown` — the terminator decides the evidence category, since
  master acceptance alone leaves receipt unproven in every mode, and the
  transport cannot tell a raw-mode consumer apart from a canonical-mode
  slave holding a partial line. A trailing newline is not proof the child
  consumed the line either; it is the completed submission the transport
  can effect.
- `state` — cross-thread shared state (`PtyShared`, `PtyConfigSnapshot`,
  `SnapshotRequest`/`SnapshotResponse`) plus the look consumer
  (`PtyOutputView`) and the prompt-readiness predicate (`prompt_satisfied`).
  Look runs through the worker-published registry view: `build_pty_transport`
  publishes the transport's view into the delivery registry once the build
  succeeds (one construction site covers both election paths), and the relay
  look handler resolves pty members through it. The sync look drives the
  snapshot handshake with a bounded prime-wait poll; a member with no
  published view (unstarted, failed, or respawned-away worker) answers
  stale/unavailable under a pty-named code, and nonzero offsets are
  refused (`validation_offset_unsupported`) since pty snapshots are
  tail windows only.
- `transport` — `PtyTransport` facade (struct, `Transport`/`GenerationFence` impls, `PtyTargetConfiguration`); `transport::lifecycle` owns bring-up (`startup_inner`, `StartupGuard`, bounded `observe_thread_finished`); `transport::runtime` owns the `!Send` terminal worker/reader threads (`run_worker`, `run_reader`, handlers, snapshot render, `publish`). `delivery` remains `src/pty/delivery.rs` (worker-thread `Delivery` state machine).

## Terminal-outcome receipt rendering

Terminal-outcome receipts (relay/system-originated envelopes carrying
the outcome of a prior async send, routed to the original sender through
the sender's own Pty transport) are rendered with a leading marker line
so the receiving agent can distinguish them from peer messages at a
glance. The marker line is emitted only for receipt envelopes; peer
envelopes render unchanged. Detection uses the
`DeliveryEnvelope.is_receipt` field the relay propagates from the
receipt builder — see `build_coder_envelope` in
`src/relay/delivery/dispatch/envelope.rs`. Receipts are non-recursive
at the relay's terminal-resolution chokepoint; the Pty transport does
not enforce or check that invariant.

A receipt is **declared and acknowledged like any other entry**. It
bypassed relay admission, so it holds no quota reservation — but it does
take a mailbox position, and under the pull model that is what makes it
deliverable at all: an executor writes only what it peeks, so an entry
with no position is one nothing would ever write. The only thing that
follows from the missing reservation is that its acknowledgment releases
none. Pty needs no special case for it beyond the marker line below. See
`src/relay/delivery-architecture.md`, "Members no reservation covers".

The marker line and the rendered pane envelope are written
contiguously under the same `writer.lock()` so the marker and the
envelope cannot be interleaved with another write on the same Pty
master. Within a coalesced group every receipt gets its own marker
line; peer envelopes that coalesce beside a receipt render normally.

## Per-coder TERM protocol

The Pty transport reads `[coders.<id>.pty].term-protocol` to set the
`TERM` env var when spawning the child (default `xterm-256color`). The
full enum and config wiring live in `src/configuration/types.rs`; the
unit-test coverage is in `tests/unit/pty_transport.rs` (the
`#[ignore]`-gated `pty_transport_term_protocol_propagates_to_child_command`
and `pty_transport_term_protocol_dependent_round_trip_through_snapshot`
tests cover both the TERM propagation and the TERM-dependent-behavior
round-trip through the snapshot path). The smoke binary
(`src/bin/agentmux_pty.rs`) accepts a `--term-protocol <value>` CLI flag
mirroring the same kebab-case strings the TOML config field uses, so an
operator can smoke-test the same TERM value a coder is configured with
without editing the bundle config.

## Cross-references

- `src/transports/contract.rs` — the transport contract and the
  `DeliveryEnvelope` / `DeliveryMessage` types the relay populates and
  the Pty transport renders.
- `src/transports/diagnostics.rs` — the transport-neutral delivery-progress
  inscription context.
- `src/configuration/types.rs` — `TermProtocol` enum and
  `PtyTargetConfiguration` definitions.
- `src/envelope.rs` — the canonical pane-envelope renderer
  (`render_envelope`) and `AddressIdentity` helpers.
- `src/relay/delivery/async_worker/` — the relay-side terminal-
  resolution chokepoint (`terminal.rs`, `complete_task_outcome`) and the
  receipt construction it hands off to (`reporting.rs`,
  `deliver_terminal_outcome_receipt` → `build_terminal_outcome_receipt`),
  including the non-recursion enforcement at the single spawn site.
- `documentation/development/README.md` — Pty build prerequisites, Zig
  escape hatches, and the upstream `libghostty-rs` `pkg-config` PR gap.
