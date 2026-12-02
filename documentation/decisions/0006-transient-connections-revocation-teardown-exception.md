# 0006. Transient one-shot connections are exempt from mid-flight revocation teardown

- Date: 2026-12-02 (revised; supersedes the 2026-12-02 draft sent for pre-review earlier the same day, which no receipt covers)
- Status: approved — operator verbatim "Approved. Let's keep things as simple as we can." (2026-12-02 via coordinator receipt Message-Id 92f390ef-ddce-47f2-b58e-f650f0b5df38; bound normative text unchanged from commit 0571fd71 digest sha256:e99671d7c85b8c6f2eb0239a0ee1adbc12e3547fc0e7ab0a833fb122b0aab651)
- Related: relay-identity spec, "Requirement: Revocation and Expiry Enforcement"; issues/tui/23
- Supersedes: —
- Superseded by: —

## Decision requested (exact normative text for approval)

Transient connections — Hello frames with `transient: true` from
Session (`<id>@<bundle>`) or relay-wide User (`<id>@GLOBAL`)
principals, verified and authorized exactly like claiming
connections — are exempt from mid-flight typed teardown on
credential removal, expiry, or rotation:

1. Before first dispatch, a *store-backed* transient connection
   re-verifies its presented credential against the live principal
   store: a missing record refuses with
   `validation_unrecognized_credential`; an expired record refuses
   with `runtime_identity_expired`; a hash mismatch refuses with
   `validation_identity_binding_mismatch`. A failed check writes the
   typed refusal, stops the connection, and does not dispatch.
   Socket-trust connections carry no stored hash and skip this check
   where socket-trust is allowed. (Note on codes: a fresh Hello after
   an ordinary rotation reports `validation_unrecognized_credential`,
   because the old PSK is absent from the hash index; the recheck
   instead finds the principal's *new* record by principal id, so
   the same event reports `validation_identity_binding_mismatch`.
   Both name the same underlying fact — the presented credential no
   longer verifies — from the vantage each path can see.)
2. A transient connection dispatches at most one parsed request
   frame: the slot is consumed by the first parsed request whether
   or not it succeeds, and any further parsed request frame is
   refused with `validation_transient_complete` before dispatch,
   after which the connection is closed. Malformed frames follow the
   ordinary parse-error path, not the request counter.
3. Idle transient connections are reaped after the pre-hello idle
   timeout — including the wait after the first response when no
   second frame arrives. Removal, expiry, or rotation of the
   credential *while waiting* causes no immediate typed teardown; a
   timely first parsed request gets the entry re-verification in (1),
   while later parsed requests are refused by the single-use rule in
   (2) without re-verification. Claiming connections are unaffected
   and may park indefinitely.
4. If the credential is removed, expires, or is superseded AFTER a
   passing entry check, the in-flight request is NOT torn down: it
   may finish, and if it returns a response, normal response
   delivery is attempted through the standard dispatch and writer
   semantics (attempted, not guaranteed — exactly as for any
   dispatched request). No in-flight duration bound or cancellation
   guarantee is added by this slice. No identity.revoked event or
   revocation signal is addressed to the connection, as it holds no
   registry entry to target.
5. Eligibility is restricted to Session principals and relay-wide
   User principals that set the transient flag. Relay principals
   and Application principals (including the `@EXTERNAL`
   namespace, which classifies as Application) always claim, even
   with the flag set. A repeat Hello on a live connection is
   refused with `validation_duplicate_hello` when it carries the
   transient flag or when the connection is already transient;
   claiming re-hello on a non-transient connection follows the
   legacy claiming path unchanged. The duplicate-Hello refusal
   applies after Hello binding validation, so an invalid repeat
   fails validation first. All claiming connections keep every
   existing obligation unchanged, including typed teardown with
   HelloAck/error framing, in-flight revocation, and drop-guard
   cleanup.

## Wire and version interaction (behavioral, not just framing)

The `transient` flag is opt-in and defaults absent to claiming, so
frames parse identically in both directions. Coexistence requires
both sides of the new contract: a client that sends the flag and a
relay that honors it. An old relay parses the added flag (no
deny-list) but ignores it and still claims, so old servers do not
provide one-shot coexistence. No new client is required: old clients
simply never set the flag and keep claiming as before.

## What this does not decide

- Whether revocation fan-out should address non-registered
  connections by other means (e.g., a revocation-hook registry);
  explicitly deferred, not foreclosed.
- Managed-publication / generation-epoch semantics; socket protocol
  versioning beyond the single opt-in boolean.
- Task 1.2 lifecycle/identity introspection surfaces; the public
  dispatch API is unchanged by this slice.

## Rejected alternatives, and why

- Status quo (claim conflict + named error): keeps the operator's
  daily TUI+CLI workflow broken under one shared identity.
- Claim-per-operation with a bounded lifetime: does not resolve the
  persistent-holder conflict, which is structural rather than
  durational.
- Derived or ephemeral identities inheriting the principal's
  authority: ambient-identity paths, rejected per operator direction
  (issues/general/14) and the standing no-ambient-identity doctrine.

## Approval receipt (non-normative; normative text above unchanged)

- Operator: verbatim "Approved. Let's keep things as simple as we can."
  (2026-12-02, via coordinator).
- Coordinator receipt Message-Id:
  92f390ef-ddce-47f2-b58e-f650f0b5df38 (2026-12-02T20:36:20Z).
- Bound artifact: documentation/decisions/0006-transient-connections-revocation-teardown-exception.md
  at commit 0571fd71a6f3c3f25a64458e16a649559822cae9 on branch
  backend-transient-hello; content digest
  sha256:e99671d7c85b8c6f2eb0239a0ee1adbc12e3547fc0e7ab0a833fb122b0aab651
  (computed by the coordinator from git show 0571fd71:<path> at receipt time).
- This receipt binds the normative text; any subsequent change to the
  normative sections voids the approval and requires a fresh operator word.
