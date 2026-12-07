//! Reads the facts of the pinned contracts. Calendars and each Project's tree
//! come from the contracts' own read messages; the rest is decoded from
//! ordinary ink storage entries. Commands, permissions, prices and score
//! updates still execute only in WASM.
use crate::{Account, Error, MAX_SHELL, State};
use parity_scale_codec::{Decode, DecodeAll, Encode};
use protocol::provider_core::{
    CatalogEntryCore, ReasonReferenceV1, SkillMetadataCore, SkillRequestCore, WorkerCore,
};
use protocol::*;
use std::collections::{BTreeMap, BTreeSet};
/// Current facts read from the contracts' storage entries. Transport history lives only in the shell.
pub(crate) struct Facts {
    pub roles: BTreeMap<u32, CatalogEntryCore>,
    pub skills: BTreeMap<u32, CatalogEntryCore>,
    pub skill_metadata: BTreeMap<u32, SkillMetadataCore>,
    pub skill_requests: BTreeMap<EntityId, SkillRequestCore>,
    pub score_policy: ScorePolicy,
    pub compensation_policy: CompensationPolicy,
    pub workers: BTreeMap<AccountId32, WorkerCore>,
    pub projects: BTreeMap<EntityId, protocol::provider_core::ProjectCore>,
    pub balances: BTreeMap<AccountId32, Money>,
    pub disputes: BTreeMap<EntityId, Dispute>,
    pub next_task_id: u32,
}

pub(crate) fn next_task_id(reader: &mut kreivo::Reader<'_>, state: &State) -> Result<u32, Error> {
    let header: Dao = Storage::new(reader).entry(&state.dao, 0u32)?;
    Ok(header.next_task_id)
}
/// The hash of the Project code the Dao at `dao` instantiates, once set.
pub(crate) fn project_code(
    reader: &mut kreivo::Reader<'_>,
    dao: &Account,
) -> Result<Option<[u8; 32]>, Error> {
    let header: Dao = Storage::new(reader).entry(dao, 0u32)?;
    Ok(header.project_code)
}
pub(crate) fn deposit(
    reader: &mut kreivo::Reader<'_>,
    state: &State,
    id: EntityId,
) -> Result<Option<DepositView>, Error> {
    Storage::new(reader).optional_entry(&state.dao, (102u32, id))
}
pub(crate) fn withdrawal(
    reader: &mut kreivo::Reader<'_>,
    state: &State,
    id: EntityId,
) -> Result<Option<WithdrawalView>, Error> {
    Storage::new(reader).optional_entry(&state.dao, (103u32, id))
}

pub(crate) type Reason = (
    EntityId,
    Option<EntityId>,
    AccountId32,
    ReasonReferenceV1,
    UnixSeconds,
    DomainEventKind,
);
#[derive(Decode)]
struct Bank {
    enabled: bool,
    _mock_funding: bool,
    #[codec(skip)]
    accounts: Vec<AccountId32>,
    _minted: Money,
    #[codec(skip)]
    deposits: Vec<EntityId>,
    #[codec(skip)]
    withdrawals: Vec<EntityId>,
}
// Standard ink Mapping/StorageVec handles encode zero bytes. Encoded scalars follow
// Config, Projects and Bank at manifest.sourceCommit; bundle identity rejects older layouts.
#[derive(Decode)]
struct Dao {
    root: AccountId32,
    _reservation_controller: AccountId32,
    _reference_controller: AccountId32,
    #[codec(skip)]
    roles: Vec<u32>,
    #[codec(skip)]
    skills: Vec<u32>,
    #[codec(skip)]
    workers: Vec<AccountId32>,
    #[codec(skip)]
    requests: Vec<EntityId>,
    #[codec(skip)]
    _proposals: Vec<EntityId>,
    score_policy: ScorePolicy,
    compensation_policy: CompensationPolicy,
    project_code: Option<[u8; 32]>,
    #[codec(skip)]
    projects: Vec<EntityId>,
    next_task_id: u32,
    #[codec(skip)]
    disputes: Vec<EntityId>,
    reasons: u64,
    bank: Bank,
}
#[derive(Decode)]
struct WorkerRecord {
    content: protocol::provider_core::MetadataReferenceV1,
    qualifications: QualificationCounts,
    mode: WorkerMode,
    coordinator_eligible: bool,
    calendar_id: EntityId,
    worker_score: ReputationView,
    coordinator_score: ReputationView,
}
#[derive(Decode)]
struct QualificationCounts {
    roles: u32,
    skills: u32,
}
#[derive(Decode)]
struct ProjectProposalRecord {
    id: EntityId,
    milestones: u32,
}
#[derive(Decode)]
struct RequestRecord {
    request_id: EntityId,
    requester: AccountId32,
    content: protocol::provider_core::CatalogReferenceV1,
    roles: u32,
    status: SkillRequestStatus,
    skill_id: Option<u32>,
}
pub(crate) struct Storage<'a, 'b> {
    reader: &'a mut kreivo::Reader<'b>,
    remaining: usize,
}
impl<'a, 'b> Storage<'a, 'b> {
    fn new(reader: &'a mut kreivo::Reader<'b>) -> Self {
        Self {
            reader,
            remaining: MAX_SHELL,
        }
    }
    fn optional_entry<T: Decode>(
        &mut self,
        address: &Account,
        key: impl Encode,
    ) -> Result<Option<T>, Error> {
        let Some(bytes) = self.reader.contract_storage(*address, &key.encode())? else {
            return Ok(None);
        };
        if bytes.len() > 16 * 1024 {
            return Err(Error::InvalidState);
        }
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or(Error::Limit)?;
        T::decode_all(&mut &bytes[..])
            .map(Some)
            .map_err(|_| Error::InvalidState)
    }
    pub(crate) fn entry<T: Decode>(
        &mut self,
        address: &Account,
        key: impl Encode,
    ) -> Result<T, Error> {
        self.optional_entry(address, key)?
            .ok_or(Error::InvalidState)
    }
    /// Call a read message of the contract at `address` as `origin` and decode
    /// what it returns. The pinned contract reads its own storage, so this
    /// does not depend on how the contract lays it out.
    pub(crate) fn message<T: Decode>(
        &mut self,
        address: &Account,
        origin: &Account,
        name: &str,
        args: impl Encode,
    ) -> Result<T, Error> {
        let input = kreivo::message(name, args);
        let value = self.reader.query(*origin, *address, &input)?;
        if value.reverted {
            return Err(Error::InvalidState);
        }
        self.remaining = self
            .remaining
            .checked_sub(value.data.len())
            .ok_or(Error::Limit)?;
        // An ink message returns `Result<T, LangError>`.
        Result::<T, u8>::decode_all(&mut &value.data[..])
            .map_err(|_| Error::InvalidState)?
            .map_err(|_| Error::InvalidState)
    }
    fn index<T: Decode + Ord>(&mut self, address: &Account, key: u32) -> Result<Vec<T>, Error> {
        let count: u32 = self.optional_entry(address, key)?.unwrap_or(0);
        if count as usize > self.remaining {
            return Err(Error::Limit);
        }
        let mut values = Vec::new();
        for i in 0..count {
            let value = self.entry(address, (key, i))?;
            if values.last().is_some_and(|previous| previous >= &value) {
                return Err(Error::InvalidState);
            }
            values.push(value);
        }
        Ok(values)
    }
    pub(crate) fn list<T: Decode>(
        &mut self,
        address: &Account,
        namespace: u32,
        owner: impl Encode + Copy,
        count: u32,
    ) -> Result<Vec<T>, Error> {
        if count as usize > self.remaining {
            return Err(Error::Limit);
        }
        (0..count)
            .map(|i| self.entry(address, (namespace, (owner, i))))
            .collect()
    }
    fn root(&mut self, state: &State) -> Result<Dao, Error> {
        let address = &state.dao;
        let mut header: Dao = self.entry(address, 0u32)?;
        header.roles = self.index(address, 50)?;
        header.skills = self.index(address, 51)?;
        header.workers = self.index(address, 52)?;
        header.requests = self.index(address, 53)?;
        header._proposals = self.index(address, 54)?;
        header.projects = self.index(address, 55)?;
        header.disputes = self.index(address, 56)?;
        header.bank.accounts = self.index(address, 150)?;
        header.bank.deposits = self.index(address, 151)?;
        header.bank.withdrawals = self.index(address, 152)?;
        Ok(header)
    }
    pub(crate) fn value<T: Decode>(
        &mut self,
        address: &Account,
        namespace: u32,
        key: impl Encode + Copy,
    ) -> Result<T, Error> {
        self.entry(address, (namespace, key))
    }
    fn calendar(
        &mut self,
        address: &Account,
        origin: &Account,
        owner: AccountId32,
        calendar_id: EntityId,
    ) -> Result<CalendarView, Error> {
        let view = self
            .message::<Result<CalendarView, String>>(address, origin, "calendar", owner)?
            .map_err(|_| Error::InvalidState)?;
        if view.calendar_id != calendar_id || view.owner != owner {
            return Err(Error::InvalidState);
        }
        Ok(view)
    }
    fn workers(
        &mut self,
        state: &State,
        origin: &Account,
        dao: &Dao,
    ) -> Result<Vec<WorkerCore>, Error> {
        let mut workers = Vec::new();
        for account in &dao.workers {
            let worker: WorkerRecord = self.value(&state.dao, 4, *account)?;
            let calendar = self.calendar(&state.dao, origin, *account, worker.calendar_id)?;
            workers.push(WorkerCore {
                account: *account,
                content: worker.content,
                qualifications: Qualifications {
                    role_ids: self.list(&state.dao, 21, *account, worker.qualifications.roles)?,
                    skill_ids: self.list(&state.dao, 22, *account, worker.qualifications.skills)?,
                },
                mode: worker.mode,
                coordinator_eligible: worker.coordinator_eligible,
                calendar,
                worker_score: worker.worker_score,
                coordinator_score: worker.coordinator_score,
            });
        }
        Ok(workers)
    }
}
pub(crate) fn read(reader: &mut kreivo::Reader<'_>, state: &State) -> Result<Facts, Error> {
    let mut reader = Storage::new(reader);
    let origin = state.shell.info.root_account;
    let dao: Dao = reader.root(state)?;
    if dao.root != state.shell.info.root_account
        || !dao.bank.enabled
        || dao.reasons > MAX_SHELL as u64
    {
        return Err(Error::InvalidState);
    }
    let mut roles = BTreeMap::new();
    let mut skills = BTreeMap::new();
    let mut metadata = BTreeMap::new();
    for id in &dao.roles {
        let entry: CatalogEntryCore = reader.value(&state.dao, 1, *id)?;
        if entry.id != *id {
            return Err(Error::InvalidState);
        }
        roles.insert(*id, entry);
    }
    for id in &dao.skills {
        let entry: CatalogEntryCore = reader.value(&state.dao, 2, *id)?;
        if entry.id != *id {
            return Err(Error::InvalidState);
        }
        skills.insert(*id, entry);
        metadata.insert(
            *id,
            SkillMetadataCore {
                origin: reader.value(&state.dao, 18, *id)?,
                role_ids: {
                    let count = reader.value(&state.dao, 3, *id)?;
                    reader.list(&state.dao, 20, *id, count)?
                },
            },
        );
    }
    let workers = reader
        .workers(state, &origin, &dao)?
        .into_iter()
        .map(|w| (w.account, w))
        .collect();
    let mut requests = BTreeMap::new();
    for id in &dao.requests {
        let record: RequestRecord = reader.value(&state.dao, 6, *id)?;
        let request = SkillRequestCore {
            request_id: record.request_id,
            requester: record.requester,
            content: record.content,
            role_ids: reader.list(&state.dao, 23, *id, record.roles)?,
            status: record.status,
            skill_id: record.skill_id,
        };
        if request.request_id != *id {
            return Err(Error::InvalidState);
        }
        requests.insert(*id, request);
    }
    let mut projects = BTreeMap::new();
    let mut disputes = BTreeMap::new();
    let mut local_reasons = BTreeMap::new();
    let mut proposal_ids = BTreeSet::new();
    for id in &dao.projects {
        let address: Account = reader.value(&state.dao, 8, *id)?;
        let crate::project_storage::StoredProject {
            dao: parent,
            project,
            reasons,
            cases,
        } = crate::project_storage::read(&mut reader, &address, &origin)?;
        if parent != state.dao || project.project_id != *id || reasons.iter().any(|r| r.0 != *id) {
            return Err(Error::InvalidState);
        }
        // Dao's lookup/guard facts must describe the actual Project tree.
        // Comparing only the Project projection would miss an incomplete secondary index.
        let registered: EntityId = reader.entry(&state.dao, (9u32, &address))?;
        let count: u32 = reader
            .optional_entry(&state.dao, (10u32, *id))?
            .unwrap_or(0);
        if registered != *id || count as usize != project.proposals.len() {
            return Err(Error::InvalidState);
        }
        for (index, proposal) in project.proposals.iter().enumerate() {
            let index = u32::try_from(index).map_err(|_| Error::Limit)?;
            let record: ProjectProposalRecord = reader.value(&state.dao, 26, (*id, index))?;
            if record.id != proposal.proposal_id
                || record.milestones as usize != proposal.milestones.len()
                || !proposal_ids.insert(proposal.proposal_id)
            {
                return Err(Error::InvalidState);
            }
            let mut roles = BTreeSet::new();
            let mut skills = BTreeSet::new();
            for (i, milestone) in proposal.milestones.iter().enumerate() {
                let actual: (EntityId, EntityId) = reader.value(
                    &state.dao,
                    27,
                    (*id, index, u32::try_from(i).map_err(|_| Error::Limit)?),
                )?;
                if actual
                    != (
                        milestone.milestone_id,
                        milestone.task_storage.task_storage_id,
                    )
                {
                    return Err(Error::InvalidState);
                }
                for requirement in &milestone.definition.requirements {
                    roles.insert(requirement.role_id);
                    skills.extend(requirement.skill_ids.iter().copied());
                }
            }
            let counts: QualificationCounts = reader.value(&state.dao, 7, proposal.proposal_id)?;
            let actual_roles: Vec<u32> =
                reader.list(&state.dao, 24, proposal.proposal_id, counts.roles)?;
            let actual_skills: Vec<u32> =
                reader.list(&state.dao, 25, proposal.proposal_id, counts.skills)?;
            if actual_roles != roles.into_iter().collect::<Vec<_>>()
                || actual_skills != skills.into_iter().collect::<Vec<_>>()
            {
                return Err(Error::InvalidState);
            }
        }
        let count = reader
            .optional_entry(&state.dao, (11u32, *id))?
            .unwrap_or(0);
        let actual_submissions: Vec<EntityId> = reader.list(&state.dao, 28, *id, count)?;
        let expected_submissions: Vec<_> = project
            .proposals
            .iter()
            .flat_map(|p| &p.milestones)
            .flat_map(|m| &m.submissions)
            .map(|s| s.submission_id)
            .collect();
        if actual_submissions != expected_submissions {
            return Err(Error::InvalidState);
        }
        for case in cases {
            let owner: EntityId = reader.value(&state.dao, 12, case.dispute_id)?;
            if case.project_id != *id
                || owner != *id
                || disputes.insert(case.dispute_id, case).is_some()
            {
                return Err(Error::InvalidState);
            }
        }
        projects.insert(*id, project);
        local_reasons.insert(*id, reasons);
    }
    if proposal_ids.into_iter().collect::<Vec<_>>() != dao._proposals
        || disputes.keys().copied().collect::<Vec<_>>() != dao.disputes
    {
        return Err(Error::InvalidState);
    }
    let mut balances = BTreeMap::new();
    for account in dao.bank.accounts {
        balances.insert(account, reader.value(&state.dao, 100, account)?);
    }
    for id in dao.bank.deposits {
        let deposit: DepositView = reader.value(&state.dao, 102, id)?;
        if deposit.deposit_id != id {
            return Err(Error::InvalidState);
        }
    }
    for id in dao.bank.withdrawals {
        let withdrawal: WithdrawalView = reader.value(&state.dao, 103, id)?;
        if withdrawal.withdrawal_id != id {
            return Err(Error::InvalidState);
        }
    }
    let mut reasons = Vec::new();
    for index in 0..dao.reasons {
        let reason: Reason = reader.value(&state.dao, 19, index)?;
        reasons.push(reason);
    }
    for (id, local) in local_reasons {
        if reasons
            .iter()
            .filter(|r| r.0 == id)
            .cloned()
            .collect::<Vec<_>>()
            != local
        {
            return Err(Error::InvalidState);
        }
    }
    Ok(Facts {
        roles,
        skills,
        skill_metadata: metadata,
        skill_requests: requests,
        score_policy: dao.score_policy,
        compensation_policy: dao.compensation_policy,
        workers,
        projects,
        balances,
        disputes,
        next_task_id: dao.next_task_id,
    })
}
