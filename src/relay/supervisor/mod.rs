//! Relay-side supervisor for executable agent adapters.
//!
//! Implements the SUPERVISOR side of the frozen agent-adapter contract
//! (`adapter-supervision`): the relay launches one adapter process per
//! target session, binds it through the versioned handshake, owns its
//! effect-capable execution set out-of-band, and fences it before any
//! replacement generation publishes. The adapter child never confers
//! authority: every binding, generation, and resume decision is derived
//! from supervisor state.
//!
//! Module map: `config` carries the executable configuration and its
//! validation; `generation` issues supervisor-owned per-target
//! generations; `process` spawns and terminates the child in its own
//! process group; `bind` validates the handshake hello and computes
//! the negotiated selection; `fence` observes cessation and implements
//! the transport [`GenerationFence`](crate::transports::GenerationFence);
//! `store` owns the resume bytes; `watchdog` enforces per-attempt
//! deadlines, in-flight bounds, and packing membership; `lifecycle`
//! turns lifecycle events into supervision policy; `failures` builds
//! the typed failures.
//!
//! Submit/look/choice/persist traffic over the supervisor pipe is a
//! named follow-on slice; this module owns lifecycle, bind, fence,
//! store, and failure typing, with the watchdog/bounds hooks the
//! traffic slice will call.

pub mod bind;
pub mod bound;
pub mod config;
pub mod failures;
pub mod fence;
pub mod generation;
pub mod lifecycle;
pub mod owner;
mod pipe;
pub mod process;
pub mod store;
pub mod watchdog;

pub use bind::{
    BindOutcome, HandshakeSelection, HelloProposal, SelectedLimits,
    evaluate_hello,
};
pub use bound::BoundAdapter;
pub use config::{AdapterSupervisorConfig, SUPERVISOR_PROTOCOL_MAJOR};
pub use failures::{TransportFailure, classify_spawn_error};
pub use fence::AdapterFence;
pub use lifecycle::{LifecycleEvent, SupervisionPolicy};
pub use owner::{BindRefusal, RetiredAdapter, Supervisor};
pub use process::{LaunchOutcome, SignalOutcome, SupervisedProcess};
pub use watchdog::{InflightBounds, PackingDeclaration, Watchdog};

/// Test-only serializer for process-group tests: lib tests share
/// one PID and file-descriptor namespace, and group signals
/// address numeric PGIDs while forked children briefly inherit
/// every open fd. Two tests racing spawn/teardown can otherwise
/// recycle a leader PID into a fresh group (and hit it), or hold
/// a phantom fifo write end across a fork/exec window (and wedge
/// an EOF assertion). Production serializes same-target
/// generations through observed cessation (empty group before
/// reuse); tests serialize through this lock. Take it for the
/// whole body of any test that spawns, signals, or observes
/// pipes and process groups.
#[cfg(test)]
pub(crate) static GROUP_TEST_SERIALIZER: std::sync::Mutex<()> =
    std::sync::Mutex::new(());
