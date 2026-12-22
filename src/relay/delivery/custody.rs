//! Supervised ownership + recovery custody on
//! [`DeliveryContext`]: token-scoped ownership attempts and
//! committed custody, cross-worker retention of hosts whose
//! retirement ended unproven, and the per-target mode claim
//! lifecycle/startup decisions serialize against. Split from
//! `context.rs` for size.

use super::context::{
    DeliveryContext, OwnershipClaim, SupervisedOwnerEntry, SupervisedOwnerMode,
};

impl DeliveryContext {
    /// Retains a supervised host whose retirement ended
    /// unproven, keyed by worker key. The retain is the
    /// cross-worker FailedStop latch: while present, the next
    /// election for this target must take the host back
    /// (recovery retire/admit on the same supervisor) before
    /// any fresh supervisor may launch for it.
    pub(in crate::relay::delivery) fn retain_supervised_host(
        &self,
        key: crate::relay::delivery::async_worker::AsyncWorkerKey,
        host: crate::relay::delivery::dispatch::SupervisedHost,
    ) {
        self.supervised_ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                key.clone(),
                SupervisedOwnerEntry::Committed {
                    mode: SupervisedOwnerMode::Supervised,
                },
            );
        self.supervised_recovery
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, host);
    }

    /// Reserves supervised ownership for a target about to
    /// spawn. See [`OwnershipClaim`] for the outcome algebra:
    /// the caller that acquired the `Attempt` must commit it on
    /// Ready or release its token on a proven-clean refusal.
    pub(in crate::relay::delivery) fn claim_supervised_ownership(
        &self,
        key: &crate::relay::delivery::async_worker::AsyncWorkerKey,
    ) -> OwnershipClaim {
        let mut ownership = self
            .supervised_ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match ownership.get(key) {
            None => {
                let token = self
                    .claim_counter
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ownership.insert(
                    key.clone(),
                    SupervisedOwnerEntry::Attempt {
                        mode: SupervisedOwnerMode::Supervised,
                        token,
                    },
                );
                OwnershipClaim::Attempt(token)
            },
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Supervised,
                ..
            }) => OwnershipClaim::AttemptOutstanding,
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Legacy,
                ..
            }) => OwnershipClaim::Denied,
            Some(SupervisedOwnerEntry::Committed {
                mode: SupervisedOwnerMode::Supervised,
            }) => OwnershipClaim::Committed,
            Some(SupervisedOwnerEntry::Committed {
                mode: SupervisedOwnerMode::Legacy,
            }) => OwnershipClaim::Denied,
        }
    }

    /// Reserves legacy ownership for a target about to create
    /// its relay-socket session. See
    /// [`Self::claim_supervised_ownership`] for the algebra.
    pub(in crate::relay::delivery) fn claim_legacy_ownership(
        &self,
        key: &crate::relay::delivery::async_worker::AsyncWorkerKey,
    ) -> OwnershipClaim {
        let mut ownership = self
            .supervised_ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match ownership.get(key) {
            None => {
                let token = self
                    .claim_counter
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ownership.insert(
                    key.clone(),
                    SupervisedOwnerEntry::Attempt {
                        mode: SupervisedOwnerMode::Legacy,
                        token,
                    },
                );
                OwnershipClaim::Attempt(token)
            },
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Legacy,
                ..
            }) => OwnershipClaim::AttemptOutstanding,
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Supervised,
                ..
            }) => OwnershipClaim::Denied,
            Some(SupervisedOwnerEntry::Committed {
                mode: SupervisedOwnerMode::Legacy,
            }) => OwnershipClaim::Committed,
            Some(SupervisedOwnerEntry::Committed {
                mode: SupervisedOwnerMode::Supervised,
            }) => OwnershipClaim::Denied,
        }
    }

    /// Legacy claim for lifecycle callers naming the target by
    /// parts. See [`Self::claim_legacy_ownership`].
    pub(crate) fn claim_legacy_ownership_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
    ) -> OwnershipClaim {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        self.claim_legacy_ownership(&key)
    }

    /// Commits a supervised attempt to custody after its host
    /// launched Ready. Token-matched: a stale attempt cannot
    /// commit over a newer entry.
    pub(in crate::relay::delivery) fn commit_supervised_ownership(
        &self,
        key: &crate::relay::delivery::async_worker::AsyncWorkerKey,
        token: u64,
    ) {
        let mut ownership = self
            .supervised_ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            ownership.get(key),
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Supervised,
                token: held,
            }) if *held == token
        ) {
            ownership.insert(
                key.clone(),
                SupervisedOwnerEntry::Committed {
                    mode: SupervisedOwnerMode::Supervised,
                },
            );
        }
    }

    /// Commits a legacy attempt to custody after its session
    /// was created. Token-matched like
    /// [`Self::commit_supervised_ownership`].
    pub(crate) fn commit_legacy_ownership_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
        token: u64,
    ) {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        let mut ownership = self
            .supervised_ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            ownership.get(&key),
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Legacy,
                token: held,
            }) if *held == token
        ) {
            ownership.insert(
                key.clone(),
                SupervisedOwnerEntry::Committed {
                    mode: SupervisedOwnerMode::Legacy,
                },
            );
        }
    }

    /// Releases ONE supervised attempt after a proven-clean
    /// startup refusal (config error before spawn, or a
    /// recovery retire that proved cessation): removes the
    /// attempt only if it still carries this token, so a stale
    /// attempt can never clear a newer attempt's claim or
    /// committed custody.
    pub(in crate::relay::delivery) fn release_supervised_attempt(
        &self,
        key: &crate::relay::delivery::async_worker::AsyncWorkerKey,
        token: u64,
    ) {
        let mut ownership = self
            .supervised_ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            ownership.get(key),
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Supervised,
                token: held,
            }) if *held == token
        ) {
            ownership.remove(key);
        }
    }

    /// Releases ONE legacy attempt after a proven-no-spawn
    /// creation failure (creation-stage evidence, not mere
    /// absence). Token-matched like
    /// [`Self::release_supervised_attempt`]; uncertain failures
    /// keep the attempt (custody may exist).
    pub(crate) fn release_legacy_attempt_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
        token: u64,
    ) {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        let mut ownership = self
            .supervised_ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            ownership.get(&key),
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Legacy,
                token: held,
            }) if *held == token
        ) {
            ownership.remove(&key);
        }
    }

    /// Clears supervised ownership after a retire PROVED
    /// cessation (the only clearing condition). Until then the
    /// claim survives worker exits, in-flight recovery takes,
    /// and configuration changes. A no-op when legacy mode is
    /// held (wrong-mode clears never steal the other mode).
    pub(in crate::relay::delivery) fn clear_supervised_ownership(
        &self,
        key: &crate::relay::delivery::async_worker::AsyncWorkerKey,
    ) {
        let mut ownership = self
            .supervised_ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            ownership.get(key),
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Supervised,
                ..
            }) | Some(SupervisedOwnerEntry::Committed {
                mode: SupervisedOwnerMode::Supervised,
            })
        ) {
            ownership.remove(key);
        }
    }

    /// Clears legacy ownership after its session's custody was
    /// pruned (the only clearing condition).
    pub(crate) fn clear_legacy_ownership_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
    ) {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        let mut ownership = self
            .supervised_ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            ownership.get(&key),
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Legacy,
                ..
            }) | Some(SupervisedOwnerEntry::Committed {
                mode: SupervisedOwnerMode::Legacy,
            })
        ) {
            ownership.remove(&key);
        }
    }

    /// Whether this key currently carries supervised ownership.
    pub(in crate::relay::delivery) fn has_supervised_ownership(
        &self,
        key: &crate::relay::delivery::async_worker::AsyncWorkerKey,
    ) -> bool {
        matches!(
            self.supervised_ownership
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(key),
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Supervised,
                ..
            }) | Some(SupervisedOwnerEntry::Committed {
                mode: SupervisedOwnerMode::Supervised,
            })
        )
    }

    /// Whether this target currently carries a supervised
    /// ownership claim (live, stopping, or recovering).
    pub(crate) fn has_supervised_ownership_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
    ) -> bool {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        matches!(
            self.supervised_ownership
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&key),
            Some(SupervisedOwnerEntry::Attempt {
                mode: SupervisedOwnerMode::Supervised,
                ..
            }) | Some(SupervisedOwnerEntry::Committed {
                mode: SupervisedOwnerMode::Supervised,
            })
        )
    }

    /// Inscribes a member as deferred to a first-send election,
    /// with the reason named in the inscription. Explicit only:
    /// callers mark a genuinely scheduled election, never a
    /// missing worker or a timed-out bring-up — those are
    /// failures, not deferrals — and never the process-only host
    /// path (that is held). No production path schedules a
    /// deferral today: normal hosting elects eagerly, so this
    /// entry point is retained for a genuine future schedule
    /// and exercised by the listing pin.
    #[allow(
        dead_code,
        reason = "deferred disposition reserved for a genuinely \
                  scheduled first-send election; no production \
                  caller schedules one today"
    )]
    pub(crate) fn mark_member_deferred_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
        reason: &str,
    ) {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        self.deferred_members
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key);
        crate::runtime::inscriptions::emit_inscription(
            "relay.startup.member_deferred",
            &serde_json::json!({
                "namespace": namespace,
                "target_session": target_session,
                "reason": reason,
            }),
        );
    }

    /// Whether this member is inscribed as deferred to a
    /// first-send election.
    pub(crate) fn member_is_deferred_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
    ) -> bool {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        self.deferred_members
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&key)
    }

    /// Clears a member's deferred inscription: a startup pass
    /// served it, so the election is no longer merely scheduled.
    pub(crate) fn clear_member_deferred_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
    ) {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        self.deferred_members
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&key);
    }

    /// Inscribes a member as held by a process-only host: shells
    /// registered, no election scheduled, sends refused until
    /// `up`. The reason is named in the inscription.
    pub(crate) fn mark_member_held_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
        reason: &str,
    ) {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        self.held_members
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key);
        crate::runtime::inscriptions::emit_inscription(
            "relay.startup.member_held",
            &serde_json::json!({
                "namespace": namespace,
                "target_session": target_session,
                "reason": reason,
            }),
        );
    }

    /// Whether this member is inscribed as held.
    pub(crate) fn member_is_held_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
    ) -> bool {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        self.held_members
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&key)
    }

    /// Clears a member's held inscription: a startup pass
    /// attempted the member, so it is no longer merely held.
    pub(crate) fn clear_member_held_for(
        &self,
        namespace: &str,
        runtime_directory: &std::path::Path,
        target_session: &str,
    ) {
        let key =
            crate::relay::delivery::async_worker::registry::build_worker_key(
                namespace,
                runtime_directory,
                target_session,
            );
        self.held_members
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&key);
    }

    /// Takes back a retained supervised host for this key, if
    /// an unproven retirement parked one here.
    pub(in crate::relay::delivery) fn take_supervised_host(
        &self,
        key: &crate::relay::delivery::async_worker::AsyncWorkerKey,
    ) -> Option<crate::relay::delivery::dispatch::SupervisedHost> {
        self.supervised_recovery
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(key)
    }
}
