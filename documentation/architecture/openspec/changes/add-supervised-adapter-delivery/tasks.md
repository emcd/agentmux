## 1. Fence hardening for daemonizing payloads (first: routing builds on it)

- [x] 1.1 Implement pre-signal ppid-chain enumeration rooted at the adapter pid (Linux `/proc`; macOS libproc `proc_listpids`/`proc_pidinfo`).
- [x] 1.2 Implement the bounded-quiet sweep: direct-pid SIGKILL post-order, rescan until a full quiet window with zero live candidates plus the four conjuncts; bound expiry resolves Uncertain/FailedStop. [Revised in review: ppid custody cannot prove the full set, so sweep-required fences never certify Positive; the sweep is retained as cleanup evidence.]
- [x] 1.3 Wire the sweep gate into teardown for may-daemonize deployments (kind derived from target transport; cooperative profiles keep the four-conjunct rule). [Kind derivation lands in the group-3 mappings: pty/tmux set payload_sweep_required.]
- [x] 1.4 Implement the downgrade path: FailedStop plus typed unswept-payload event, restart-based recovery, contract-floor honesty wording.
- [x] 1.5 Ordering-proof test: double-fork reparent fixture showing post-mortem-only walk misses the daemon while the pre-signal set pins it, and verification reports it dead post-sweep.

## 2. Operator config surface (profiles + registry)

- [x] 2.1 Loader: parse `profiles/<id>.toml` (filename stem = id; transport subtable, optional `adapter` registration name, namespaced `[arguments]`) and `adapters.toml` (absolute executable xor builtin shipped-name sibling resolved by install-dir discovery, never PATH; protocol-major + declared argument keys; uniform no-shadowing of shipped names).
- [x] 2.2 Preflight: resolve member -> profile -> registration into one immutable launch record on the member; typed refusals naming unknown registrations, unknown/reserved argument keys (owner flags can never be overridden), missing required keys, protocol-major skew, and missing/non-executable resolved paths. Registry/profile inputs join the configuration source inventory.
- [x] 2.3 Legacy normalization: `coders.toml`/`member.coder` load into adapter-less profiles with byte-identical in-process behavior (never silently spawn adapters); the same id in both `coders.toml` and `profiles/` refuses as ambiguous. Migration tests cover both paths.
- [x] 2.4 Session reference: bundle sessions may name a profile (`profile = "<id>"`) mutually exclusively with `coder`; member records carry the launch record when supervised.

## 3. Transports-owned construction

- [x] 3.1 Rework the per-target `build_supervisor_config` dispatcher to consume the preflight launch record (resolved executable + validated arguments; no wire-profile input, no `--profile` flag).
- [x] 3.2 ACP mapping for supervised ACP profiles. [Provisional body from the held stack, adapted; authoritative body lands in the ACP lane slice.]
- [x] 3.3 Pty/Tmux mappings for supervised terminal profiles, with `payload_sweep_required = true` set by the dispatcher after composition so builder composition cannot drop it (composition test pins this). [Provisional bodies from the held stack, adapted; authoritative bodies land in the Pty lane slice.]

## 4. Relay routing + lifecycle

- [x] 4.1 Stage the worker path pre-activation: supervised members build their in-process transport exactly once and launch no adapter (pin: `supervised_member_builds_in_process_only_pre_activation`); the lifecycle host is retained for isolated tests only. Worker-path activation (single-owner flip) is gated task 3.1 of `refreeze-adapter-wire-v2`.
- [x] 4.2 In the staged host: fence-gated replacement (including the downgrade vocabulary) and resume-store continuity across generations (isolated lifecycle tests; worker-path activation pending).
- [x] 4.3 In the staged host: sweep-gated teardown bound wired into the owner retire path for may-daemonize targets (fence landed on master; host exercises it in isolation).
- [x] 4.4 In the staged host: typed launch/wire failures surface through the host's construction-failure mapping (isolated tests); sender-facing receipts arrive with activation.

## 5. Validation + docs

- [x] 5.1 Integration coverage: supervised-profile bind/fence cycle with the reference adapter; sweep unit + double-fork ordering tests (landed with the fence); regression: driver path unchanged. [Live worker-path end-to-end coverage through real delivery waits on the pipe-traffic activation; supervisor/host cycles are covered in-tree.]
- [x] 5.2 Update `src/relay/supervisor/README.md`, `src/configuration/README.md`, and the maintainer configuration guide for profiles/registry and the retired `--profile` launch flag.
- [x] 5.3 `openspec validate --all --strict` green; full nextest green; packet to Tier-1.
