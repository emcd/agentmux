# src/transports/

Transport abstraction for the relay delivery subsystem: the seam between
the relay's delivery decisions and the per-target workers that carry
them out.

## Layout

- `contract/` — the `Transport` trait, the `TransportImpl` dispatch
  enum, and the shared delivery types: `DeliveryEnvelope`,
  `DeliveryMessage`, `SingleDeliveryOutcome`, the `Chooser` /
  `ChoiceToMake` / `ChoiceMade` permission path, the `OutputView` /
  `LookMode` look path, the `GenerationFence` signal/terminate/observe
  protocol, and the delivery executor context and wiring.
- `diagnostics.rs` — transport-neutral delivery-progress inscription
  context (`DeliveryDiagnosticContext`, `emit_delivery_progress`).
- `ui.rs` — the `UiTransport` surface the transports expose to
  upstream consumers.

The delivery and look vocabulary both directions speak lives one level
up, in `crate::protocol`, and is re-exported through `mod.rs` so
`crate::transports::` paths keep resolving. It sits there rather than
here because the relay depends on it too, and a shared vocabulary owned
by one side is not shared.

## Implementations

Concrete transports live beside this tree, not in it:

- `src/acp/` — the ACP worker transport (stdio ACP agent subprocess).
- `src/tmux/` — the tmux hosting transport.
- `src/pty/` — the Pty transport, behind the default-off `pty` Cargo
  feature.

The frozen agent-adapter wire
(`openspec/changes/add-agent-adapter-contract/`) is the boundary a
future out-of-process adapter crosses; `src/adapter/` is the reference
implementation of the adapter side. In-process transports hold opaque
handles and never relay imports across that line.

## Pointers

- Relay-side spawn/route/drop mechanics: `src/relay/README.md`.
- Delivery architecture and decisions: `src/relay/delivery-architecture.md`,
  `src/relay/delivery-decisions.md`.
- Conformance harness and fixtures:
  `tests/integration/adapter_conformance/`,
  `tests/fixtures/adapter/transcripts/`.
