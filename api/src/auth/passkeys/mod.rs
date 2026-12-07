//! The passkey routes. A passkey is a device of the user's pass account.
pub(crate) mod chain;

use super::{Session, username};
use crate::state::{App, Error, parse};
use axum::{
    Json,
    extract::{Extension, Path, State},
    http::StatusCode,
    response::Response,
};
use protocol::PrincipalId;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::sync::Arc;
use webauthn_rs_proto::{
    CreationChallengeResponse, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse,
};

const CEREMONY_SECONDS: i64 = 300;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RegisterOptionsRequest {
    current_password: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CeremonyOptions<T> {
    ceremony_id: String,
    options: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RegisterVerifyRequest {
    ceremony_id: String,
    credential: RegisterPublicKeyCredential,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoginVerifyRequest {
    ceremony_id: String,
    credential: PublicKeyCredential,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoginOptionsRequest {
    username: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RemoveRequest {
    current_password: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PasskeyView {
    id: String,
    created_at: i64,
}

pub(crate) async fn register_options(
    State(app): State<Arc<App>>,
    Extension(session): Extension<Session>,
    Json(request): Json<RegisterOptionsRequest>,
) -> Result<Json<CeremonyOptions<CreationChallengeResponse>>, Error> {
    chain::register_options(&app, &app.chain, &session, request.current_password)
        .await
        .map(Json)
}
pub(crate) async fn register_verify(
    State(app): State<Arc<App>>,
    Extension(session): Extension<Session>,
    Json(request): Json<RegisterVerifyRequest>,
) -> Result<StatusCode, Error> {
    chain::register_verify(&app, &app.chain, &session, request).await
}
pub(crate) async fn list(
    State(app): State<Arc<App>>,
    Extension(session): Extension<Session>,
) -> Result<Json<Vec<PasskeyView>>, Error> {
    chain::reconcile(&app, &app.chain, session.view.principal_id).await?;
    let rows = sqlx::query("SELECT credential_ref, created_at FROM passkey_credentials WHERE principal_id = $1 ORDER BY created_at, credential_ref")
        .bind(session.view.principal_id.to_string()).fetch_all(&app.db).await?;
    rows.into_iter()
        .map(|row| {
            Ok(PasskeyView {
                id: row.try_get("credential_ref")?,
                created_at: row.try_get("created_at")?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()
        .map(Json)
}

pub(crate) async fn remove(
    State(app): State<Arc<App>>,
    Extension(session): Extension<Session>,
    Path(credential_ref): Path<String>,
    Json(request): Json<RemoveRequest>,
) -> Result<StatusCode, Error> {
    chain::remove(
        &app,
        &app.chain,
        &session,
        credential_ref,
        request.current_password,
    )
    .await
}
pub(crate) async fn login_options(
    State(app): State<Arc<App>>,
    Json(request): Json<LoginOptionsRequest>,
) -> Result<Json<CeremonyOptions<RequestChallengeResponse>>, Error> {
    let name = username(&request.username).map_err(|_| Error::Unauthorized)?;
    let row = sqlx::query("SELECT principal_id FROM principals WHERE username = $1")
        .bind(&name)
        .fetch_optional(&app.db)
        .await?
        .ok_or(Error::Unauthorized)?;
    let principal: PrincipalId = parse(row.try_get("principal_id")?)?;
    chain::login_options(&app, &app.chain, principal, &name)
        .await
        .map(Json)
}
pub(crate) async fn login_verify(
    State(app): State<Arc<App>>,
    Json(request): Json<LoginVerifyRequest>,
) -> Result<Response, Error> {
    chain::login_verify(&app, &app.chain, request).await
}
