//! Claims on disputes. Under governance, a claim is a referendum that the
//! community's account, once it passes, runs `resolve_dispute` with; proven
//! members vote on it. Without it, a claim is a request to whoever decides.
//! The watch records how referenda end, since their calls run from the
//! scheduler and leave no receipt.

use std::collections::BTreeSet;
use std::sync::Arc;

use kreivo::{Authority, Key, Referendum, message};
use protocol::provider_core::CoreDisputeView;
use protocol::{
    ClaimStatus, DisputeClaim, DomainEventKind, EntityId, OperationId, OperationReceipt,
    ProposalStatus, ProviderCommand, UnixSeconds,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{DEPOSIT_PER_ENTRY, Provider, Unsaved, community_account, definite};
use crate::transport::execution::{Effect, PreparedExecution, Shell};
use crate::{Account, Error, State, facts, reads, routing};

/// The claims on one dispute.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Claims {
    /// Oldest first.
    pub(crate) claims: Vec<DisputeClaim>,
    /// Whether the dispute's resolution has been seen: it is not watched
    /// any more.
    pub(crate) settled: bool,
}

/// The code of a claim whose referendum could not be submitted or started.
const CLAIM_FAILED: &str = "dispute_claim_failed";
/// The code of a vote the chain did not take.
const VOTE_FAILED: &str = "dispute_vote_failed";
/// The code of a session a passkey opened, which calls contracts only.
pub(super) const PASSWORD_SESSION: &str = "password_session_required";
/// Relay-chain blocks after its approval by which a referendum's call has
/// run: it is scheduled one block after.
const APPLIED_WITHIN: u32 = 2;

/// Whether no contract runs `command`: a claim or a vote.
pub(super) const fn governs(command: &ProviderCommand) -> bool {
    matches!(
        command,
        ProviderCommand::ClaimDisputeShare { .. } | ProviderCommand::VoteOnDisputeClaim { .. }
    )
}

/// The ID of an event the chain caused, unique to what it says.
fn event_id(parts: &[&[u8]]) -> OperationId {
    let mut hash = Sha256::new();
    hash.update(b"digesta/chain-event");
    for part in parts {
        hash.update(u32::try_from(part.len()).unwrap_or(u32::MAX).to_le_bytes());
        hash.update(part);
    }
    let mut id = [0; 16];
    id.copy_from_slice(&hash.finalize()[..16]);
    OperationId::from_bytes(id)
}

/// The two parties of a dispute.
fn parties(case: &CoreDisputeView) -> BTreeSet<Account> {
    BTreeSet::from([case.dispute.opened_by, case.dispute.counterparty])
}

/// What a claim's referendum says about it, given whether the dispute is
/// resolved. An approval whose call has not run by `APPLIED_WITHIN` blocks
/// after a status already approved failed.
fn status_of(
    referendum: Option<Referendum>,
    previous: ClaimStatus,
    resolved: bool,
    relay_block: u32,
) -> ClaimStatus {
    match referendum {
        Some(Referendum::Ongoing { deciding: true, .. }) => ClaimStatus::Deciding,
        Some(Referendum::Ongoing { deposit: true, .. }) => ClaimStatus::Preparing,
        // An ongoing referendum without its deposit can only time out.
        Some(Referendum::Ongoing { .. }) | None => ClaimStatus::Failed,
        Some(Referendum::Approved { since }) => {
            let late = relay_block > since.saturating_add(APPLIED_WITHIN);
            if resolved || !late || !matches!(previous, ClaimStatus::Approved | ClaimStatus::Failed)
            {
                ClaimStatus::Approved
            } else {
                ClaimStatus::Failed
            }
        }
        Some(Referendum::Rejected) => ClaimStatus::Rejected,
        Some(Referendum::TimedOut) => ClaimStatus::TimedOut,
        Some(Referendum::Cancelled | Referendum::Killed) => ClaimStatus::Cancelled,
    }
}

/// Whether a claim at `previous` takes `status` from its referendum: a
/// failed claim only becomes approved, when its call ran after all.
fn moves(previous: ClaimStatus, status: ClaimStatus) -> bool {
    status != previous && (previous != ClaimStatus::Failed || status == ClaimStatus::Approved)
}

/// The event of a claim that reached `status`, if it has one.
const fn claim_event(status: ClaimStatus) -> Option<DomainEventKind> {
    match status {
        ClaimStatus::Approved => Some(DomainEventKind::DisputeClaimApproved),
        ClaimStatus::Rejected => Some(DomainEventKind::DisputeClaimRejected),
        ClaimStatus::TimedOut => Some(DomainEventKind::DisputeClaimTimedOut),
        ClaimStatus::Cancelled => Some(DomainEventKind::DisputeClaimCancelled),
        ClaimStatus::Failed => Some(DomainEventKind::DisputeClaimFailed),
        ClaimStatus::Requested
        | ClaimStatus::Preparing
        | ClaimStatus::Deciding
        | ClaimStatus::Closed => None,
    }
}

/// Whether `account` has taken part in a project the client funded, as its
/// client, coordinator or an assigned worker: a proven member, who may
/// vote on claims.
fn proven(facts: &facts::Facts, account: Account) -> bool {
    facts.projects.values().any(|project| {
        project
            .proposals
            .iter()
            .filter(|proposal| proposal.status == ProposalStatus::Approved)
            .any(|proposal| {
                project.client == account
                    || project.coordinator == account
                    || proposal
                        .milestones
                        .iter()
                        .flat_map(|milestone| &milestone.assignments)
                        .any(|assignment| assignment.worker == account)
            })
    })
}

/// An event the chain caused, not yet recorded.
pub(super) struct Seen {
    operation: OperationId,
    project: EntityId,
    effect: Effect,
}

/// Record the events in `seen` in `shell`.
fn record(shell: &mut Shell, seen: Vec<Seen>, at: UnixSeconds) -> Result<(), Error> {
    for Seen {
        operation,
        project,
        effect,
    } in seen
    {
        shell.record(operation, project, effect, at)?;
    }
    Ok(())
}

/// Complete `pending` with `transition`, then record the events its checks
/// saw on the chain. In this order: an event recorded first would make the
/// command's completion stale.
fn finish(
    shell: &mut Shell,
    pending: PreparedExecution,
    transition: Result<Effect, &'static str>,
    seen: Vec<Seen>,
    at: UnixSeconds,
) -> Result<OperationReceipt, Error> {
    let receipt = shell.complete(pending, transition)?;
    record(shell, seen, at)?;
    Ok(receipt)
}

/// What a claim or a vote will send, once its checks passed.
enum Plan {
    /// A request to the operator.
    Request { dispute: EntityId, percent: u8 },
    /// A referendum of `community` on `proposal`.
    Referendum {
        dispute: EntityId,
        percent: u8,
        community: u16,
        proposal: Vec<u8>,
    },
    /// A vote on `referendum` with `membership`.
    Vote {
        referendum: u32,
        membership: u32,
        aye: bool,
    },
}

impl Provider {
    /// A dispute and its project as the chain has them now, if the dispute
    /// exists.
    async fn case(&self, id: EntityId) -> Result<Option<CoreDisputeView>, Error> {
        match self
            .read(move |reader, state| reads::dispute(reader, state, id))
            .await
        {
            Ok(case) => Ok(Some(case)),
            Err(error) if error.code() == "dispute_not_found" => Ok(None),
            Err(error) => Err(Error::Provider(error)),
        }
    }

    /// The community whose account decides disputes, if one does.
    pub(super) async fn governing(&self, state: &State) -> Result<Option<u16>, Error> {
        let Some(community) = state.community else {
            return Ok(None);
        };
        let decider = self
            .read(reads::dispute_resolver)
            .await
            .map_err(Error::Provider)?;
        Ok((decider == community_account(community)).then_some(community))
    }

    /// The address of the Project with this ID.
    async fn project_address(&self, dao: Account, id: EntityId) -> Result<Account, Error> {
        let resolved = self
            .0
            .chain
            .dry_run(self.0.operator, dao, routing::resolve_project(id))
            .await?
            .outcome
            .map_err(|_| Error::Invariant("resolve_project did not run"))?;
        if resolved.reverted {
            return Err(Error::Invariant("a dispute's project is not registered"));
        }
        routing::resolved(&resolved.data)
    }

    /// Refresh the claims of `dispute` in `state` from their referenda, so
    /// that a check reads the chain as it is now. Each change adds its event
    /// for the parties to `seen`, to be recorded once no receipt is pending:
    /// a receipt is completed against the events before it. Whether
    /// anything changed.
    async fn refresh(
        &self,
        state: &mut State,
        case: &CoreDisputeView,
        seen: &mut Vec<Seen>,
    ) -> Result<bool, Error> {
        let id = case.dispute.dispute_id;
        let Some(entry) = state.claims.get_mut(&id) else {
            return Ok(false);
        };
        let mock = self.0.chain.mock();
        let relay_block = mock.relay_block().await?;
        let resolved = case.dispute.resolution.is_some();
        let mut changed = false;
        for claim in &mut entry.claims {
            let Some(index) = claim.referendum else {
                continue;
            };
            // A failed claim is read again, since its approved call may
            // still run; it can only become approved.
            if !(claim.status.is_live()
                || matches!(claim.status, ClaimStatus::Approved | ClaimStatus::Failed))
            {
                continue;
            }
            let previous = claim.status;
            let status = status_of(
                mock.referendum(index).await?,
                previous,
                resolved,
                relay_block,
            );
            if !moves(previous, status) {
                continue;
            }
            claim.status = status;
            changed = true;
            if let Some(kind) = claim_event(status) {
                seen.push(Seen {
                    operation: event_id(&[
                        b"referendum",
                        &index.to_le_bytes(),
                        format!("{previous:?}-{status:?}").as_bytes(),
                    ]),
                    project: case.dispute.project_id,
                    effect: Effect {
                        kind,
                        entity_id: Some(id),
                        recipients: parties(case),
                        allocated_task_id: None,
                    },
                });
            }
        }
        Ok(changed)
    }

    /// The referendum proposal that has the community's account resolve
    /// `case` with `percent`, or the contracts' refusal.
    async fn proposal(
        &self,
        state: &State,
        case: &CoreDisputeView,
        community: u16,
        percent: u8,
    ) -> Result<Result<Vec<u8>, &'static str>, Error> {
        let chain = &self.0.chain;
        let project = self
            .project_address(state.dao, case.dispute.project_id)
            .await?;
        let input = message("resolve_dispute", (case.dispute.dispute_id, percent));
        let run = chain
            .dry_run(community_account(community), project, input.clone())
            .await?;
        let value = run
            .outcome
            .map_err(|_| Error::Invariant("resolve_dispute did not run"))?;
        if value.reverted {
            return Ok(Err(routing::transition(true, &value.data)?
                .err()
                .ok_or(Error::InvalidState)?));
        }
        // As `run` allows a call: it lands later than its dry-run.
        let deposit = run
            .storage_deposit
            .saturating_add(run.storage_deposit / 10)
            .saturating_add(DEPOSIT_PER_ENTRY);
        Ok(Ok(chain
            .community_contract_call(project, input, run.gas_required.with_margin(), deposit)
            .await?))
    }

    /// The checks of a claim by `origin`: what it will send, or why not.
    async fn plan_claim(
        &self,
        state: &mut State,
        origin: Account,
        passkey: bool,
        case: &CoreDisputeView,
        seen: &mut Vec<Seen>,
        percent: u8,
    ) -> Result<Result<Plan, &'static str>, Error> {
        let dispute = case.dispute.dispute_id;
        if case.dispute.resolution.is_some() {
            return Ok(Err("invalid_dispute_target"));
        }
        if !parties(case).contains(&origin) {
            return Ok(Err("dispute_party_required"));
        }
        let Some(community) = self.governing(state).await? else {
            return Ok(Ok(Plan::Request { dispute, percent }));
        };
        if passkey {
            return Ok(Err(PASSWORD_SESSION));
        }
        self.refresh(state, case, seen).await?;
        if state
            .claims
            .get(&dispute)
            .is_some_and(|entry| entry.claims.iter().any(|claim| claim.status.is_live()))
        {
            return Ok(Err("dispute_claim_live"));
        }
        Ok(self
            .proposal(state, case, community, percent)
            .await?
            .map(|proposal| Plan::Referendum {
                dispute,
                percent,
                community,
                proposal,
            }))
    }

    /// The checks of a vote by `origin`: what it will send, or why not.
    async fn plan_vote(
        &self,
        state: &mut State,
        origin: Account,
        passkey: bool,
        case: &CoreDisputeView,
        seen: &mut Vec<Seen>,
        aye: bool,
    ) -> Result<Result<Plan, &'static str>, Error> {
        let Some(community) = self.governing(state).await? else {
            return Ok(Err("dispute_claim_not_deciding"));
        };
        if passkey {
            return Ok(Err(PASSWORD_SESSION));
        }
        self.refresh(state, case, seen).await?;
        let deciding = state
            .claims
            .get(&case.dispute.dispute_id)
            .and_then(|entry| {
                entry
                    .claims
                    .iter()
                    .find(|claim| claim.status == ClaimStatus::Deciding)
                    .and_then(|claim| claim.referendum)
            });
        let Some(referendum) = deciding else {
            return Ok(Err("dispute_claim_not_deciding"));
        };
        let eligible = self
            .read(move |reader, state| Ok(proven(&facts::read(reader, state)?, origin)))
            .await
            .map_err(Error::Provider)?;
        if !eligible {
            return Ok(Err("voter_not_eligible"));
        }
        let Some(membership) = self
            .0
            .chain
            .mock()
            .memberships(origin, community)
            .await?
            .first()
            .copied()
        else {
            return Ok(Err("voter_not_eligible"));
        };
        Ok(Ok(Plan::Vote {
            referendum,
            membership,
            aye,
        }))
    }

    /// Send what `plan` says, signed by `authority`, and record its claim in
    /// `state`. The caller arms the guard and saves the pair.
    async fn send(
        &self,
        state: &mut State,
        authority: &Authority,
        plan: Plan,
        at: UnixSeconds,
    ) -> Result<Result<(), &'static str>, Error> {
        let chain = &self.0.chain;
        let claimant = match authority {
            Authority::Session { account, .. } => *account,
            Authority::Key(key) => key.account(),
        };
        match plan {
            Plan::Request { dispute, percent } => {
                let entry = state.claims.entry(dispute).or_default();
                // A party's newer request replaces its older one.
                for claim in &mut entry.claims {
                    if claim.claimant == claimant && claim.status == ClaimStatus::Requested {
                        claim.status = ClaimStatus::Closed;
                    }
                }
                entry.claims.push(DisputeClaim {
                    worker_percent: percent,
                    claimant,
                    submitted_at: at,
                    referendum: None,
                    status: ClaimStatus::Requested,
                });
                Ok(Ok(()))
            }
            Plan::Referendum {
                dispute,
                percent,
                community,
                proposal,
            } => {
                // A claim whose referendum was not submitted shows as failed.
                let failed = |state: &mut State| {
                    state
                        .claims
                        .entry(dispute)
                        .or_default()
                        .claims
                        .push(DisputeClaim {
                            worker_percent: percent,
                            claimant,
                            submitted_at: at,
                            referendum: None,
                            status: ClaimStatus::Failed,
                        });
                    Ok(Err(CLAIM_FAILED))
                };
                let submitted = match chain
                    .submit_referendum(authority.clone(), community, proposal)
                    .await
                {
                    Ok(submitted) => submitted,
                    Err(error) => {
                        let error =
                            self.unless_definite(error, "a referendum's inclusion is unknown");
                        if definite(&error) {
                            tracing::error!(%error, %dispute, "a claim's referendum was refused");
                            return failed(state);
                        }
                        return Err(error.into());
                    }
                };
                if let Some(failure) = &submitted.failure {
                    tracing::error!(failure, %dispute, "a claim's referendum failed");
                    return failed(state);
                }
                // Without its index the referendum cannot be followed: it
                // stays on the chain, undecided, until it times out.
                let Some(referendum) = submitted.referendum() else {
                    tracing::error!(%dispute, "a submitted referendum has no index");
                    return failed(state);
                };
                let status = match chain
                    .place_decision_deposit(authority.clone(), referendum)
                    .await
                {
                    Ok(placed) if placed.succeeded() => ClaimStatus::Preparing,
                    Ok(placed) => {
                        tracing::error!(
                            failure = placed.failure,
                            referendum,
                            "a claim's decision deposit failed"
                        );
                        ClaimStatus::Failed
                    }
                    Err(error) => {
                        let error = self
                            .unless_definite(error, "a decision deposit's inclusion is unknown");
                        if !definite(&error) {
                            return Err(error.into());
                        }
                        tracing::error!(%error, referendum, "a claim's decision deposit was refused");
                        ClaimStatus::Failed
                    }
                };
                state
                    .claims
                    .entry(dispute)
                    .or_default()
                    .claims
                    .push(DisputeClaim {
                        worker_percent: percent,
                        claimant,
                        submitted_at: at,
                        referendum: Some(referendum),
                        status,
                    });
                Ok(if status == ClaimStatus::Failed {
                    Err(CLAIM_FAILED)
                } else {
                    Ok(())
                })
            }
            Plan::Vote {
                referendum,
                membership,
                aye,
            } => match chain
                .vote(authority.clone(), membership, referendum, aye)
                .await
            {
                Ok(voted) if voted.succeeded() => Ok(Ok(())),
                Ok(voted) => {
                    tracing::warn!(failure = voted.failure, referendum, "a vote failed");
                    Ok(Err(VOTE_FAILED))
                }
                Err(error) => {
                    let error = self.unless_definite(error, "a vote's inclusion is unknown");
                    if definite(&error) {
                        tracing::warn!(%error, referendum, "a vote was refused");
                        Ok(Err(VOTE_FAILED))
                    } else {
                        Err(error.into())
                    }
                }
            },
        }
    }

    /// Execute a claim or a vote with the origin's session. Called by `run`,
    /// holding the writer; the receipt is worked out from what the chain did.
    pub(super) async fn govern(
        &self,
        pending: PreparedExecution,
        original: Arc<State>,
        key: Key,
        passkey: bool,
    ) -> Result<OperationReceipt, Error> {
        let origin = pending.call().origin;
        let at = pending.inputs().now;
        let mut state = (*original).clone();
        let mut seen = Vec::new();
        let (dispute, planned, kind) = match &pending.call().command {
            ProviderCommand::ClaimDisputeShare {
                dispute_id,
                request,
                ..
            } => {
                let Some(case) = self.case(*dispute_id).await? else {
                    return self.refuse(original, pending, "dispute_not_found").await;
                };
                let plan = self
                    .plan_claim(
                        &mut state,
                        origin,
                        passkey,
                        &case,
                        &mut seen,
                        request.worker_percent,
                    )
                    .await?;
                (case, plan, DomainEventKind::DisputeClaimSubmitted)
            }
            ProviderCommand::VoteOnDisputeClaim {
                dispute_id,
                request,
                ..
            } => {
                let Some(case) = self.case(*dispute_id).await? else {
                    return self.refuse(original, pending, "dispute_not_found").await;
                };
                let plan = self
                    .plan_vote(&mut state, origin, passkey, &case, &mut seen, request.aye)
                    .await?;
                (case, plan, DomainEventKind::DisputeVoteCast)
            }
            _ => return Err(Error::IncompleteCoverage),
        };
        let plan = match planned {
            Ok(plan) => plan,
            Err(code) => return self.refuse(original, pending, code).await,
        };
        let sends = !matches!(plan, Plan::Request { .. });
        let unsaved = sends.then(|| Unsaved::arm(&self.0.stopped));
        let authority = Authority::Session {
            account: origin,
            key,
        };
        let sent = self.send(&mut state, &authority, plan, at).await;
        let sent = match sent {
            Ok(sent) => sent,
            Err(error) => {
                // The chain refused or is unreachable: the guard decided.
                if let Some(guard) = unsaved
                    && definite_error(&error)
                {
                    guard.disarm();
                }
                return Err(error);
            }
        };
        let recipients = if kind == DomainEventKind::DisputeVoteCast {
            BTreeSet::new()
        } else {
            parties(&dispute)
        };
        let transition = sent.map(|()| Effect {
            kind,
            entity_id: Some(dispute.dispute.dispute_id),
            recipients,
            allocated_task_id: None,
        });
        let receipt = finish(&mut state.shell, pending, transition, seen, at)?;
        self.commit(state, sends).await?;
        if let Some(guard) = unsaved {
            guard.disarm();
        }
        Ok(receipt)
    }

    /// Complete `pending` refused with `code`, before anything was sent.
    pub(super) async fn refuse(
        &self,
        original: Arc<State>,
        pending: PreparedExecution,
        code: &'static str,
    ) -> Result<OperationReceipt, Error> {
        let mut state = (*original).clone();
        let receipt = state.shell.complete(pending, Err(code))?;
        self.commit(state, false).await?;
        Ok(receipt)
    }

    /// The claim made with the opening of `dispute` by `origin`, after the
    /// opening landed: recorded, and under governance submitted, in `state`.
    /// Its event tells the parties how it went.
    pub(super) async fn claim_on_opening(
        &self,
        state: &mut State,
        authority: &Authority,
        passkey: bool,
        dispute: EntityId,
        percent: u8,
        at: UnixSeconds,
    ) -> Result<(), Error> {
        let Some(case) = self.case(dispute).await? else {
            return Err(Error::Invariant("an opened dispute is not there"));
        };
        let origin = match authority {
            Authority::Session { account, .. } => *account,
            Authority::Key(key) => key.account(),
        };
        // A new dispute has no earlier claims to see end.
        let mut seen = Vec::new();
        let sent = match self
            .plan_claim(state, origin, passkey, &case, &mut seen, percent)
            .await
        {
            Ok(Ok(plan)) => self.send(state, authority, plan, at).await,
            Ok(Err(code)) => Ok(Err(code)),
            Err(error) => Err(error),
        };
        // The opening landed: an error that did not stop the provider makes
        // the claim fail, not the opening.
        let sent = match sent {
            Ok(sent) => sent,
            Err(error) if !self.stopped() => {
                tracing::error!(%error, %dispute, "the opening's claim could not be made");
                Err(CLAIM_FAILED)
            }
            Err(error) => return Err(error),
        };
        let kind = match sent {
            Ok(()) => DomainEventKind::DisputeClaimSubmitted,
            Err(code) => {
                tracing::error!(code, %dispute, "the opening's claim was not made");
                DomainEventKind::DisputeClaimFailed
            }
        };
        record(&mut state.shell, seen, at)?;
        state.shell.record(
            event_id(&[b"opening-claim", dispute.as_bytes()]),
            case.dispute.project_id,
            Effect {
                kind,
                entity_id: Some(dispute),
                recipients: parties(&case),
                allocated_task_id: None,
            },
            at,
        )?;
        Ok(())
    }

    /// Record how the referenda of watched disputes stand, and the
    /// resolutions they caused. Called by `tick`, holding the writer.
    pub(super) async fn watch_claims(&self) -> Result<(), Error> {
        let current = self.current()?;
        let watched: Vec<EntityId> = current
            .claims
            .iter()
            .filter(|(_, entry)| !entry.settled)
            .map(|(id, _)| *id)
            .collect();
        if watched.is_empty() {
            return Ok(());
        }
        let mut state = (*current).clone();
        let at = UnixSeconds::new(self.chain_ms().await? / 1000);
        let community = state.community.map(community_account);
        let mut changed = false;
        let cases = self
            .read(move |reader, state| reads::cases(reader, state, &watched))
            .await
            .map_err(Error::Provider)?;
        for case in cases {
            let id = case.dispute.dispute_id;
            let mut seen = Vec::new();
            changed |= self.refresh(&mut state, &case, &mut seen).await?;
            record(&mut state.shell, seen, at)?;
            let entry = state
                .claims
                .get_mut(&id)
                .ok_or(Error::Invariant("a watched dispute lost its claims"))?;
            let mut events = Vec::new();
            if let Some(resolution) = &case.dispute.resolution {
                for claim in &mut entry.claims {
                    if claim.status.is_live() {
                        claim.status = ClaimStatus::Closed;
                    }
                }
                entry.settled = true;
                changed = true;
                // Only a referendum's decision lacks its command's event.
                if community.is_some_and(|account| resolution.decided_by == account) {
                    let mut recipients = parties(&case);
                    recipients.extend(
                        case.milestone
                            .assignments
                            .iter()
                            .map(|assignment| assignment.worker),
                    );
                    events.push((
                        event_id(&[b"resolved", id.as_bytes()]),
                        DomainEventKind::DisputeResolved,
                        recipients,
                    ));
                }
            }
            for (operation, kind, recipients) in events {
                state.shell.record(
                    operation,
                    case.dispute.project_id,
                    Effect {
                        kind,
                        entity_id: Some(id),
                        recipients,
                        allocated_task_id: None,
                    },
                    at,
                )?;
            }
        }
        if changed {
            // The pair is saved together: the statuses describe this fork.
            self.commit(state, true).await?;
        }
        Ok(())
    }
}

/// Whether `error` says nothing was applied.
fn definite_error(error: &Error) -> bool {
    matches!(error, Error::Chain(error) if definite(error))
}

#[cfg(test)]
mod tests {
    use super::{
        APPLIED_WITHIN, ClaimStatus, Referendum, Seen, event_id, finish, moves, status_of,
    };
    use protocol::OperationId;

    #[test]
    fn a_failed_claim_only_becomes_approved() {
        use ClaimStatus::{Approved, Deciding, Failed, Rejected, TimedOut};
        assert!(moves(Failed, Approved));
        // A deposit that failed leaves a referendum that times out later.
        assert!(!moves(Failed, TimedOut));
        assert!(!moves(Failed, Failed));
        assert!(moves(Deciding, Rejected));
        assert!(!moves(Deciding, Deciding));
    }

    #[test]
    fn a_referendum_says_where_its_claim_stands() {
        let ongoing = |deposit, deciding| Some(Referendum::Ongoing { deposit, deciding });
        let preparing = ClaimStatus::Preparing;
        assert_eq!(
            status_of(ongoing(true, false), preparing, false, 9),
            preparing
        );
        assert_eq!(
            status_of(ongoing(true, true), preparing, false, 9),
            ClaimStatus::Deciding
        );
        assert_eq!(
            status_of(ongoing(false, false), preparing, false, 9),
            ClaimStatus::Failed
        );
        assert_eq!(status_of(None, preparing, false, 9), ClaimStatus::Failed);
        for (referendum, status) in [
            (Referendum::Rejected, ClaimStatus::Rejected),
            (Referendum::TimedOut, ClaimStatus::TimedOut),
            (Referendum::Cancelled, ClaimStatus::Cancelled),
            (Referendum::Killed, ClaimStatus::Cancelled),
        ] {
            assert_eq!(status_of(Some(referendum), preparing, false, 9), status);
        }
    }

    #[test]
    fn an_approval_fails_only_once_seen_and_late_and_recovers_when_resolved() {
        let approved = Some(Referendum::Approved { since: 100 });
        let late = 100 + APPLIED_WITHIN + 1;
        // First seen approved: wait for its call, however late.
        assert_eq!(
            status_of(approved, ClaimStatus::Deciding, false, late),
            ClaimStatus::Approved
        );
        // Seen before, on time.
        assert_eq!(
            status_of(approved, ClaimStatus::Approved, false, 100 + APPLIED_WITHIN),
            ClaimStatus::Approved
        );
        // Seen before, late, the dispute still open: its call failed.
        assert_eq!(
            status_of(approved, ClaimStatus::Approved, false, late),
            ClaimStatus::Failed
        );
        // Its call ran after all.
        assert_eq!(
            status_of(approved, ClaimStatus::Failed, true, late),
            ClaimStatus::Approved
        );
    }

    #[test]
    fn chain_events_have_distinct_ids() {
        assert_ne!(event_id(&[b"a", b"bc"]), event_id(&[b"ab", b"c"]));
        assert_eq!(event_id(&[b"x"]), event_id(&[b"x"]));
        // SHA-256 of the domain, then each part after its length, computed
        // apart with Python's hashlib.
        assert_eq!(
            event_id(&[b"a", b"bc"]),
            OperationId::from_bytes([
                0x85, 0x21, 0x10, 0xa0, 0x68, 0xd4, 0x1d, 0x6c, 0xb3, 0x0d, 0x65, 0xb7, 0xce, 0x7b,
                0x6c, 0x2c
            ])
        );
    }

    #[test]
    fn a_command_completes_before_the_chain_events_its_checks_saw() -> Result<(), crate::Error> {
        use crate::transport::execution::tests::{call, prepared};
        use crate::transport::execution::{Effect, Shell};
        use protocol::{AccountId32, DomainEventKind, EntityId, UnixSeconds};

        let root = AccountId32::from_bytes([1; 32]);
        let mut shell = Shell::new(root)?;
        let pending = prepared(&shell, call(&shell, 1)?)?;
        // An earlier claim's end, which this command saw before the watcher.
        let seen = vec![Seen {
            operation: event_id(&[b"referendum", &7_u32.to_le_bytes(), b"Deciding-Rejected"]),
            project: EntityId::from_bytes([2; 16]),
            effect: Effect::new(DomainEventKind::DisputeClaimRejected, None, root),
        }];
        let transition = Ok(Effect::new(
            DomainEventKind::DisputeClaimSubmitted,
            None,
            root,
        ));
        let receipt = finish(&mut shell, pending, transition, seen, UnixSeconds::new(100))?;
        let kinds: Vec<_> = shell.events.iter().map(|event| event.kind).collect();
        assert_eq!(
            kinds,
            [
                DomainEventKind::DisputeClaimSubmitted,
                DomainEventKind::DisputeClaimRejected
            ]
        );
        assert_eq!(shell.receipts.len(), 1);
        assert_eq!(shell.nonce(root), 1);
        assert!(shell.receipts.contains_key(&receipt.operation_id));
        // The receipt covers its own event only; the seen one comes after it.
        assert_eq!(
            (receipt.first_event_cursor, receipt.last_event_cursor),
            (Some(1), Some(1))
        );
        assert_eq!(shell.events[1].cursor, 2);
        shell.validate(root)?;
        Ok(())
    }
}
