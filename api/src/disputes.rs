//! Thin transport mapping; the provider remains the dispute authority.
use crate::state::{App, Error, parse};
use axum::{
    Json,
    extract::{Path, State},
};
use protocol::{DisputeView, EntityId, EvidenceRequest, ProviderCommand};
use std::sync::Arc;

pub(crate) async fn read(
    app: &App,
    id: EntityId,
) -> Result<protocol::provider_core::CoreDisputeView, Error> {
    Ok(app.chain.dispute(id).await?)
}

pub(crate) async fn public_read(app: &App, id: EntityId) -> Result<DisputeView, Error> {
    let (generation, mut view) = present(app, &mut read(app, id).await?).await?;
    let _verified_text = crate::evidence::case(app, generation, &mut view).await?;
    Ok(view)
}

/// Reads of a case and of the snapshot that may disagree before both are
/// refused: the case changes between them when a decision lands.
const PRESENT_ATTEMPTS: usize = 3;

/// The project and proposal of `view` in `snapshot`, if they show its
/// milestone as `view` does.
fn locate<'a>(
    snapshot: &'a protocol::provider_core::CoreSnapshot,
    view: &protocol::provider_core::CoreDisputeView,
) -> Option<(
    &'a protocol::provider_core::ProjectCore,
    &'a protocol::provider_core::ProposalCore,
)> {
    let project = snapshot
        .projects
        .iter()
        .find(|p| p.project_id == view.dispute.project_id)?;
    let proposal = project.proposals.iter().find(|p| {
        p.milestones
            .iter()
            .any(|m| m.milestone_id == view.milestone.milestone_id)
    })?;
    let milestone = proposal
        .milestones
        .iter()
        .find(|m| m.milestone_id == view.milestone.milestone_id)?;
    (*milestone == view.milestone && proposal.revision == view.dispute.proposal_revision)
        .then_some((project, proposal))
}

/// Public case presentation resolves only the selected frozen milestone title.
/// Signing aliases and private conversations continue to use `read` directly.
/// When the case is read again, `view` becomes the newer case, so a caller
/// that keeps using it answers from the same one.
pub(crate) async fn present(
    app: &App,
    view: &mut protocol::provider_core::CoreDisputeView,
) -> Result<(protocol::ProviderInstanceId, DisputeView), Error> {
    let mut attempt = 1;
    let snapshot = loop {
        let snapshot = app.snapshot().await?;
        if locate(&snapshot, view).is_some() {
            break snapshot;
        }
        if attempt == PRESENT_ATTEMPTS {
            return Err(Error::Dependency);
        }
        attempt += 1;
        *view = read(app, view.dispute.dispute_id).await?;
    };
    let generation = snapshot.info.provider_instance_id;
    let (project, proposal) = locate(&snapshot, view).ok_or(Error::Dependency)?;
    let definition = crate::proposal_metadata::definition(
        app,
        generation,
        project.project_id,
        project.coordinator,
        proposal.clone(),
    )
    .await?;
    let title = definition
        .milestones
        .into_iter()
        .find(|m| m.key == view.milestone.definition.key)
        .ok_or(Error::Dependency)?
        .title;
    let tasks =
        crate::tasks::freezes::compose_case(app, generation, proposal.proposal_id, view.clone())
            .await?;
    Ok((
        generation,
        DisputeView {
            dispute: view.dispute.clone(),
            milestone: view
                .milestone
                .clone()
                .into_view(title, tasks)
                .map_err(|_| Error::Dependency)?,
        },
    ))
}

pub(crate) async fn public_case(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
) -> Result<Json<DisputeView>, Error> {
    Ok(Json(public_read(&app, parse(&id)?).await?))
}

pub(crate) async fn response(
    app: &App,
    id: EntityId,
    request: EvidenceRequest,
) -> Result<ProviderCommand, Error> {
    let case = read(app, id).await?;
    Ok(ProviderCommand::RespondDispute {
        project_id: case.dispute.project_id,
        dispute_id: id,
        request,
    })
}

/// The operator's decision on dispute `id`, sent to its Project.
pub(crate) async fn resolution(
    app: &App,
    id: EntityId,
    request: protocol::ResolveDisputeRequest,
) -> Result<ProviderCommand, Error> {
    let case = read(app, id).await?;
    Ok(ProviderCommand::ResolveDispute {
        project_id: case.dispute.project_id,
        dispute_id: id,
        request,
    })
}

/// A party's claim on dispute `id`, sent to its Project's Dao.
pub(crate) async fn claim(
    app: &App,
    id: EntityId,
    request: protocol::ClaimDisputeShareRequest,
) -> Result<ProviderCommand, Error> {
    let case = read(app, id).await?;
    Ok(ProviderCommand::ClaimDisputeShare {
        project_id: case.dispute.project_id,
        dispute_id: id,
        request,
    })
}

/// A member's vote on the claim being decided on dispute `id`.
pub(crate) async fn vote(
    app: &App,
    id: EntityId,
    request: protocol::DisputeVoteRequest,
) -> Result<ProviderCommand, Error> {
    let case = read(app, id).await?;
    Ok(ProviderCommand::VoteOnDisputeClaim {
        project_id: case.dispute.project_id,
        dispute_id: id,
        request,
    })
}

/// Which disputes to list: exactly one of the two.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Listing {
    /// The status of their latest claim.
    claim: Option<protocol::ClaimStatus>,
    /// Their own status, such as `Open` for coordinators to decide.
    status: Option<protocol::DisputeStatus>,
}

/// Disputes by their status, or by their latest claim's, such as those
/// coordinators may decide: the cases without their milestones, which
/// `GET /api/disputes/{disputeId}` adds.
pub(crate) async fn list(
    State(app): State<Arc<App>>,
    axum::extract::Query(listing): axum::extract::Query<Listing>,
) -> Result<Json<Vec<protocol::Dispute>>, Error> {
    let listing = match (listing.claim, listing.status) {
        (Some(claim), None) => chain_provider::DisputeListing::Claim(claim),
        (None, Some(status)) => chain_provider::DisputeListing::Status(status),
        _ => return Err(Error::Invalid),
    };
    let disputes = app
        .chain
        .disputes(listing)
        .await
        .map_err(crate::auth::chain_error)?;
    Ok(Json(disputes))
}

pub(crate) mod conversations;
