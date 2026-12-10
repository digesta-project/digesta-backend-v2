//! Public references, immutable delivery records and dispute contracts.

use crate::{
    AccountId32, ContractError, EntityId, MilestoneView, PayloadHash, UnixSeconds, WorkerRating,
};
use parity_scale_codec::{Decode, Encode};
use serde::{Deserialize, Serialize};

/// A public HTTPS reference. Recording it does not fetch or verify a document.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Encode)]
#[serde(try_from = "EvidenceWire", into = "EvidenceWire")]
pub struct EvidenceReference {
    url: String,
    // Retain the SCALE slot for already signed operations; new evidence has no digest.
    legacy_sha256: PayloadHash,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidenceWire {
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

impl EvidenceReference {
    /// Stored public reference; reading never dereferences it.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Validate an absolute HTTPS reference without contacting its host.
    pub fn new(url: String) -> Result<Self, ContractError> {
        if url.len() > 2048
            || url.chars().any(char::is_whitespace)
            || url.chars().any(char::is_control)
            || !url.starts_with("https://")
        {
            return Err(ContractError::Invalid("evidence"));
        }
        let parsed = url::Url::parse(&url).map_err(|_| ContractError::Invalid("evidence"))?;
        if parsed.scheme() != "https"
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(ContractError::Invalid("evidence"));
        }
        Ok(Self {
            url,
            legacy_sha256: PayloadHash::from_bytes([0; 32]),
        })
    }
}

impl std::fmt::Debug for EvidenceReference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EvidenceReference { [REDACTED] }")
    }
}
impl TryFrom<EvidenceWire> for EvidenceReference {
    type Error = ContractError;
    fn try_from(value: EvidenceWire) -> Result<Self, Self::Error> {
        let mut reference = Self::new(value.url)?;
        reference.legacy_sha256 = value
            .sha256
            .and_then(|hash| hash.parse().ok())
            .unwrap_or(PayloadHash::from_bytes([0; 32]));
        Ok(reference)
    }
}
impl From<EvidenceReference> for EvidenceWire {
    fn from(value: EvidenceReference) -> Self {
        Self {
            url: value.url,
            // Preserve old signed JSON commands exactly; new records omit this obsolete field.
            sha256: (value.legacy_sha256 != PayloadHash::from_bytes([0; 32]))
                .then(|| value.legacy_sha256.to_string()),
        }
    }
}
impl Decode for EvidenceReference {
    fn decode<I: parity_scale_codec::Input>(
        input: &mut I,
    ) -> Result<Self, parity_scale_codec::Error> {
        let url = String::decode(input)?;
        let legacy_sha256 = PayloadHash::decode(input)?;
        let mut reference = Self::new(url)
            .map_err(|_| parity_scale_codec::Error::from("invalid evidence reference"))?;
        reference.legacy_sha256 = legacy_sha256;
        Ok(reference)
    }
}

/// Fixed-width reference to an immutable adapter-owned evidence record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvidenceCommitmentV1 {
    /// Record ID within its generation, purpose and business target.
    pub record_id: EntityId,
    /// SHA-256 of the versioned, context-bound record encoding.
    pub hash: PayloadHash,
}

/// Operation whose descriptive record is committed; SCALE order is versioned.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Encode, Decode,
)]
#[allow(clippy::cast_possible_truncation)]
pub enum EvidencePurposeV1 {
    /// A URL provided with a delivery operation, excluding later presentation text.
    #[codec(index = 0)]
    Delivery,
    /// A reason for rejecting the current submission.
    #[codec(index = 1)]
    Rejection,
    /// The initial argument opening a dispute.
    #[codec(index = 2)]
    Opening,
    /// The retained legacy single-response operation.
    #[codec(index = 3)]
    Response,
}

/// Evidence is a fixed commitment in core and a resolved URL in public API views.
/// JSON stays untagged; the current private SCALE codec uses explicit variants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(untagged)]
#[allow(clippy::cast_possible_truncation, reason = "Two fixed SCALE variants.")]
pub enum EvidenceRecordReferenceV1 {
    /// Resolved API-owned URL with the existing public JSON shape.
    #[codec(index = 0)]
    Url(EvidenceReference),
    /// Fixed-size commitment to an adapter-owned immutable record.
    #[codec(index = 1)]
    Committed(EvidenceCommitmentV1),
}
impl From<EvidenceReference> for EvidenceRecordReferenceV1 {
    fn from(value: EvidenceReference) -> Self {
        Self::Url(value)
    }
}
impl EvidenceRecordReferenceV1 {
    /// An unresolved commitment has no URL; callers must resolve it explicitly.
    #[must_use]
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Url(reference) => Some(reference.url()),
            Self::Committed(_) => None,
        }
    }
}

/// One terminal review, bound to the exact submission rather than a mutable URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(tag = "type", rename_all_fields = "camelCase", deny_unknown_fields)]
#[allow(clippy::cast_possible_truncation)]
pub enum SubmissionReview {
    /// Awaiting the client's decision.
    #[codec(index = 0)]
    PendingReview,
    /// Refused by the client with a public reason reference.
    #[codec(index = 1)]
    Rejected {
        /// Reason document.
        reason: EvidenceRecordReferenceV1,
        /// Verified client account.
        reviewed_by: AccountId32,
        /// Provider timestamp.
        reviewed_at: UnixSeconds,
    },
    /// Refused with a private adapter comment bound to this delivery.
    #[codec(index = 3)]
    RejectedWithComment {
        /// Immutable adapter reason identity.
        comment_id: EntityId,
        /// Verified client account.
        reviewed_by: AccountId32,
        /// Provider timestamp.
        reviewed_at: UnixSeconds,
    },
    /// Accepted and settled atomically.
    #[codec(index = 2)]
    Accepted {
        /// Verified client account.
        reviewed_by: AccountId32,
        /// Provider timestamp.
        reviewed_at: UnixSeconds,
    },
}

/// A milestone delivery whose content and ratings cannot be overwritten.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompletionSubmission {
    /// Provider-generated identity.
    pub submission_id: EntityId,
    /// One-based, increasing within the milestone.
    pub version: u64,
    /// Optional submitted artifact; descriptive links live in the adapter.
    pub deliverable: Option<EvidenceRecordReferenceV1>,
    /// Verified coordinator.
    pub submitted_by: AccountId32,
    /// Provider timestamp.
    pub submitted_at: UnixSeconds,
    /// Existing coordinator ratings used only on acceptance.
    pub worker_ratings: Vec<WorkerRating>,
    /// Current review result.
    pub review: SubmissionReview,
}

/// Public evidence body for rejection, opening or response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvidenceRequest {
    /// Public evidence reference.
    pub evidence: EvidenceReference,
}

/// The opening explicitly names the currently rejected delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenDisputeRequest {
    /// Target project.
    pub project_id: EntityId,
    /// Target milestone.
    pub milestone_id: EntityId,
    /// Current rejected delivery.
    pub rejected_submission_id: EntityId,
    /// Opener's argument reference.
    pub evidence: EvidenceReference,
    /// The opener's claim: the share, from 0 to 100, of each of the
    /// milestone's payments paid to its payee.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_percent: Option<u8>,
}

/// Opening references an immutable argument verified and stored by the adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(
    clippy::struct_field_names,
    reason = "Explicit resource IDs identify the immutable opening target."
)]
pub struct OpenDisputeWithCommentRequest {
    /// Target project.
    pub project_id: EntityId,
    /// Target milestone.
    pub milestone_id: EntityId,
    /// Exact current rejected submission.
    pub rejected_submission_id: EntityId,
    /// Adapter-owned opening argument.
    pub comment_id: EntityId,
    /// The opener's claim: the share, from 0 to 100, of each of the
    /// milestone's payments paid to its payee.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_percent: Option<u8>,
}

/// A dispute is open until the Dao's dispute resolver decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisputeStatus {
    /// Open, publicly readable, with its project frozen.
    Open,
    /// Decided: the milestone's escrow was split and the project goes on.
    Resolved,
}

/// The decision that closed a dispute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DisputeResolution {
    /// The share, from 0 to 100, of each of the milestone's payments paid to
    /// its payee. The client got the rest of the milestone's escrow.
    pub worker_percent: u8,
    /// When the decision was applied.
    pub decided_at: UnixSeconds,
    /// The account that decided: the Dao's governance or its operator.
    pub decided_by: AccountId32,
}

/// The operator's decision on a dispute, while the Dao has no governance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolveDisputeRequest {
    /// The share, from 0 to 100, of each of the milestone's payments paid to
    /// its payee; the client gets the rest of the milestone's escrow.
    pub worker_percent: u8,
}

/// A party's claim on a dispute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaimDisputeShareRequest {
    /// The share, from 0 to 100, of each of the milestone's payments paid to
    /// its payee; the client would get the rest of the milestone's escrow.
    pub worker_percent: u8,
}

/// A member's vote on a dispute's claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DisputeVoteRequest {
    /// For the claim, or against it.
    pub aye: bool,
}

/// Who decides a dispute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DisputeDecider {
    /// The operator, while the Dao has no governance; a coordinator off the
    /// project may decide as well.
    #[default]
    Operator,
    /// The members of the Dao's community, by referendum on a claim.
    Community,
}

/// Where a claim stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
pub enum ClaimStatus {
    /// A request to the operator.
    Requested,
    /// A referendum whose members may not vote yet: the window for the
    /// other side to answer.
    Preparing,
    /// A referendum the members vote on.
    Deciding,
    /// The members passed it; the dispute resolves with it.
    Approved,
    /// It did not pass in its decision period.
    Rejected,
    /// It never started deciding.
    TimedOut,
    /// Cancelled on the chain.
    Cancelled,
    /// Its referendum could not be submitted or started, or its decision
    /// did not apply.
    Failed,
    /// The dispute was resolved otherwise.
    Closed,
}

impl ClaimStatus {
    /// Whether the claim may still decide the dispute. Under a community a
    /// dispute has at most one such claim; without one, a request per party.
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Requested | Self::Preparing | Self::Deciding)
    }
}

/// A claim on a dispute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DisputeClaim {
    /// The share claimed, from 0 to 100.
    pub worker_percent: u8,
    /// The party who claimed it.
    pub claimant: AccountId32,
    /// When it was claimed.
    pub submitted_at: UnixSeconds,
    /// Its community referendum, if it has one.
    pub referendum: Option<u32>,
    /// Where it stands.
    pub status: ClaimStatus,
}

/// The counterparty's single append-only intervention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DisputeResponse {
    /// Public response reference.
    pub evidence: EvidenceRecordReferenceV1,
    /// Verified counterparty.
    pub author: AccountId32,
    /// Provider timestamp.
    pub occurred_at: UnixSeconds,
}

/// Provider-owned case. It references frozen records, not copied snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Dispute {
    /// Case identity.
    #[allow(
        clippy::struct_field_names,
        reason = "The public contract uses disputeId consistently."
    )]
    pub dispute_id: EntityId,
    /// Frozen project identity.
    pub project_id: EntityId,
    /// Disputed milestone identity.
    pub milestone_id: EntityId,
    /// Exact rejected submission.
    pub rejected_submission_id: EntityId,
    /// Open, or resolved when `resolution` is set.
    pub status: DisputeStatus,
    /// Verified opener.
    pub opened_by: AccountId32,
    /// Other project principal.
    pub counterparty: AccountId32,
    /// Provider opening timestamp.
    pub opened_at: UnixSeconds,
    /// Earlier reference-based opening, absent for a written argument.
    pub evidence: Option<EvidenceRecordReferenceV1>,
    /// Immutable adapter opening argument, confirmed by this case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening_comment_id: Option<EntityId>,
    /// Present after exactly one counterparty response.
    pub response: Option<DisputeResponse>,
    /// Proposal revision at opening; not a historical task revision.
    pub proposal_revision: u64,
    /// Last committed event before opening.
    pub context_event_cursor: u64,
    /// The decision, once the dispute is resolved.
    pub resolution: Option<DisputeResolution>,
    /// Who decides it. Not stored by the contracts.
    #[serde(default)]
    pub decider: DisputeDecider,
    /// Its claims, the latest first. Not stored by the contracts.
    #[serde(default)]
    pub claims: Vec<DisputeClaim>,
}

/// A dispute as the Project contract stores it: the decision is part of the
/// status.
#[derive(Encode, Decode)]
struct StoredDispute {
    dispute_id: EntityId,
    project_id: EntityId,
    milestone_id: EntityId,
    rejected_submission_id: EntityId,
    status: StoredStatus,
    opened_by: AccountId32,
    counterparty: AccountId32,
    opened_at: UnixSeconds,
    evidence: Option<EvidenceRecordReferenceV1>,
    opening_comment_id: Option<EntityId>,
    response: Option<DisputeResponse>,
    proposal_revision: u64,
    context_event_cursor: u64,
}

#[derive(Encode, Decode)]
#[allow(
    clippy::cast_possible_truncation,
    reason = "SCALE indexes two declared variants."
)]
enum StoredStatus {
    #[codec(index = 0)]
    Open,
    #[codec(index = 1)]
    Resolved {
        worker_percent: u8,
        decided_at: UnixSeconds,
        decided_by: AccountId32,
    },
}

impl Encode for Dispute {
    fn encode_to<T: parity_scale_codec::Output + ?Sized>(&self, dest: &mut T) {
        let status = match &self.resolution {
            None => StoredStatus::Open,
            Some(resolution) => StoredStatus::Resolved {
                worker_percent: resolution.worker_percent,
                decided_at: resolution.decided_at,
                decided_by: resolution.decided_by,
            },
        };
        StoredDispute {
            dispute_id: self.dispute_id,
            project_id: self.project_id,
            milestone_id: self.milestone_id,
            rejected_submission_id: self.rejected_submission_id,
            status,
            opened_by: self.opened_by,
            counterparty: self.counterparty,
            opened_at: self.opened_at,
            evidence: self.evidence.clone(),
            opening_comment_id: self.opening_comment_id,
            response: self.response.clone(),
            proposal_revision: self.proposal_revision,
            context_event_cursor: self.context_event_cursor,
        }
        .encode_to(dest);
    }
}

impl Decode for Dispute {
    fn decode<I: parity_scale_codec::Input>(
        input: &mut I,
    ) -> Result<Self, parity_scale_codec::Error> {
        let stored = StoredDispute::decode(input)?;
        let (status, resolution) = match stored.status {
            StoredStatus::Open => (DisputeStatus::Open, None),
            StoredStatus::Resolved {
                worker_percent,
                decided_at,
                decided_by,
            } => (
                DisputeStatus::Resolved,
                Some(DisputeResolution {
                    worker_percent,
                    decided_at,
                    decided_by,
                }),
            ),
        };
        Ok(Self {
            dispute_id: stored.dispute_id,
            project_id: stored.project_id,
            milestone_id: stored.milestone_id,
            rejected_submission_id: stored.rejected_submission_id,
            status,
            opened_by: stored.opened_by,
            counterparty: stored.counterparty,
            opened_at: stored.opened_at,
            evidence: stored.evidence,
            opening_comment_id: stored.opening_comment_id,
            response: stored.response,
            proposal_revision: stored.proposal_revision,
            context_event_cursor: stored.context_event_cursor,
            resolution,
            decider: DisputeDecider::Operator,
            claims: Vec::new(),
        })
    }
}

/// Explicit anonymous read projection, excluding internal transport/notification data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DisputeView {
    /// Public case record.
    pub dispute: Dispute,
    /// Only the affected frozen milestone, including its submission history.
    pub milestone: MilestoneView,
}

#[cfg(test)]
mod tests;
