#![allow(clippy::too_many_lines)]

use crate::{
    auth::{self, Session},
    http, notifications, operations,
    state::{App, Config, Error, hash, now, parse, payload_hash},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use protocol::*;
use sqlx::Row;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{Mutex, watch},
    task::JoinHandle,
};
use zeroize::Zeroizing;

#[path = "project_briefs/http_tests.rs"]
mod project_briefs;

#[path = "project_participants_tests.rs"]
mod project_participants;

#[path = "proposal_reviews/http_tests.rs"]
mod proposal_reviews;
#[path = "submission_presentations_tests.rs"]
mod submission_presentations;

#[path = "catalog_metadata_tests.rs"]
mod catalog_documents;
#[path = "creation_metadata_tests.rs"]
mod creation_metadata;
#[path = "proposal_metadata_tests.rs"]
mod proposal_documents;
#[path = "reason_metadata_tests.rs"]
mod reason_documents;
#[path = "tasks/task_execution_tests.rs"]
mod task_execution;
#[path = "tasks/task_history_tests.rs"]
mod task_history;
#[path = "tasks/test_support.rs"]
mod task_support;
#[path = "top_ups_tests.rs"]
mod top_ups;

type TestResult = Result<(), Box<dyn std::error::Error>>;
const PASSWORD: &str = "adapter-test-password-123";
const DERIVATION_SECRET: &str = "a-derivation-secret-for-tests-only-0123456789";

/// The chain in tests: pass accounts kept by username, and the routes of a
/// [`Server`], which answer while it runs.
pub(crate) struct FakeChain {
    routes: Router,
    running: watch::Receiver<bool>,
    accounts: std::sync::Mutex<FakeAccounts>,
}
#[derive(Default)]
struct FakeAccounts {
    /// Whether the chain was opened once, as a saved fork would be.
    started: bool,
    /// Each username's account and device.
    devices: BTreeMap<String, (AccountId32, AccountId32)>,
    /// Until when each account's session lasts.
    sessions: BTreeMap<AccountId32, u64>,
    /// Whether a write reached the chain and was not saved.
    stopped: bool,
    /// The payments delivered, by reference.
    deliveries: BTreeMap<EntityId, (AccountId32, u128)>,
}
type ChainResult<T> = Result<T, chain_provider::Error>;
impl FakeChain {
    fn refusal(code: &'static str) -> chain_provider::Error {
        chain_provider::Error::Provider(chain_provider::transport::Error::domain(code))
    }
    pub(crate) fn no_passkeys() -> chain_provider::Error {
        chain_provider::Error::Provider(chain_provider::transport::Error::unavailable())
    }
    pub(crate) fn stopped(&self) -> bool {
        self.accounts().is_ok_and(|accounts| accounts.stopped)
    }
    pub(crate) fn stop(&self) -> ChainResult<()> {
        self.accounts()?.stopped = true;
        Ok(())
    }
    fn accounts(&self) -> ChainResult<std::sync::MutexGuard<'_, FakeAccounts>> {
        self.accounts
            .lock()
            .map_err(|_| chain_provider::Error::Invariant("fake chain poisoned"))
    }
    pub(crate) fn saved(&self) -> bool {
        self.accounts().is_ok_and(|accounts| accounts.started)
    }
    /// Record a payment's delivery once; whether this call recorded it.
    pub(crate) fn deliver_payment(
        &self,
        reference: EntityId,
        to: AccountId32,
        amount: u128,
    ) -> bool {
        self.accounts().is_ok_and(|mut accounts| {
            accounts
                .deliveries
                .insert(reference, (to, amount))
                .is_none()
        })
    }
    /// The payments delivered, by reference.
    pub(crate) fn deliveries(&self) -> BTreeMap<EntityId, (AccountId32, u128)> {
        self.accounts()
            .map(|accounts| accounts.deliveries.clone())
            .unwrap_or_default()
    }
    /// The operator's pass account is the fake provider's root account.
    pub(crate) fn open(
        &self,
        operator: &str,
        device: Option<&chain_provider::Key>,
    ) -> ChainResult<()> {
        let mut accounts = self.accounts()?;
        if !accounts.started {
            let device = device.ok_or(chain_provider::Error::Invariant("no operator device"))?;
            accounts
                .devices
                .insert(operator.to_owned(), (info().root_account, device.account()));
            accounts.started = true;
        }
        Ok(())
    }
    pub(crate) fn register(
        &self,
        username: &str,
        device: &chain_provider::Key,
    ) -> ChainResult<AccountId32> {
        let mut accounts = self.accounts()?;
        if accounts.devices.contains_key(username) {
            return Err(Self::refusal("username_taken"));
        }
        let account = AccountId32::from_bytes(hash(username.as_bytes()));
        accounts
            .devices
            .insert(username.to_owned(), (account, device.account()));
        Ok(account)
    }
    pub(crate) fn open_session(
        &self,
        username: &str,
        device: &chain_provider::Key,
    ) -> ChainResult<(AccountId32, UnixSeconds)> {
        let mut accounts = self.accounts()?;
        let (account, known) = *accounts
            .devices
            .get(username)
            .ok_or_else(|| Self::refusal("invalid_credentials"))?;
        if known != device.account() {
            return Err(Self::refusal("invalid_credentials"));
        }
        let until = u64::try_from(now().map_err(|_| chain_provider::Error::Invariant("clock"))?)
            .map_err(|_| chain_provider::Error::Invariant("clock"))?
            + 900;
        accounts.sessions.insert(account, until);
        Ok((account, UnixSeconds::new(until)))
    }
    pub(crate) fn has_device(&self, username: &str, device: AccountId32) -> ChainResult<bool> {
        Ok(self
            .accounts()?
            .devices
            .get(username)
            .is_some_and(|(_, known)| *known == device))
    }
    pub(crate) fn replace_device(
        &self,
        username: &str,
        old: &chain_provider::Key,
        new: &chain_provider::Key,
    ) -> ChainResult<()> {
        let mut accounts = self.accounts()?;
        let entry = accounts
            .devices
            .get_mut(username)
            .filter(|(_, known)| *known == old.account())
            .ok_or_else(|| Self::refusal("invalid_credentials"))?;
        entry.1 = new.account();
        Ok(())
    }
    pub(crate) fn session_until(&self, account: AccountId32) -> Option<UnixSeconds> {
        self.accounts()
            .ok()?
            .sessions
            .get(&account)
            .copied()
            .map(UnixSeconds::new)
    }
    pub(crate) fn operator() -> AccountId32 {
        info().root_account
    }
    pub(crate) fn system_wallet() -> WalletId {
        WalletId::from_bytes([9; 16])
    }
    /// The routes, while their server runs.
    pub(crate) fn router(&self) -> ChainResult<Router> {
        if *self.running.borrow() {
            Ok(self.routes.clone())
        } else {
            Err(Self::no_passkeys())
        }
    }
}

struct Server {
    url: String,
    stop: watch::Sender<bool>,
    task: JoinHandle<Result<(), std::io::Error>>,
    /// The chain whose routes are this server's.
    chain: Arc<FakeChain>,
}
impl Server {
    async fn start(router: Router) -> Result<Self, Error> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let (stop, mut stopping) = watch::channel(false);
        let (running, alive) = watch::channel(true);
        let chain = Arc::new(FakeChain {
            routes: router.clone(),
            running: alive,
            accounts: std::sync::Mutex::default(),
        });
        let task = tokio::spawn(async move {
            let served = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = stopping.changed().await;
                })
                .await;
            let _ = running.send(false);
            served
        });
        Ok(Self {
            url,
            stop,
            task,
            chain,
        })
    }
    async fn finish(self) -> Result<(), Error> {
        self.stop.send(true).map_err(|_| Error::Internal)?;
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .map_err(|_| Error::Internal)???;
        Ok(())
    }
}
#[allow(
    clippy::struct_excessive_bools,
    reason = "Independent injected transport faults, not a production state machine."
)]
struct Fake {
    snapshot: protocol::provider_core::CoreSnapshot,
    jobs: BTreeMap<OperationId, SigningJobView>,
    receipts: BTreeMap<OperationId, OperationReceipt>,
    nonces: BTreeMap<AccountId32, u64>,
    submissions: usize,
    lose_reply: bool,
    fail_before_execution: bool,
    rejection_status: Option<StatusCode>,
    /// The code of the provider's refusal; `refused` when unset.
    refusal_code: Option<&'static str>,
    /// The wallet refuses to sign, with this code.
    signing_rejection: Option<&'static str>,
    catalog_requests: Vec<protocol::provider_core::SkillRequestCore>,
    fail_catalog_completion: bool,
    snapshot_failures: usize,
    next_outcome: Option<ExecutionOutcome>,
    next_entity: Option<EntityId>,
    task_allocations: BTreeMap<OperationId, protocol::provider_core::TaskAllocation>,
    allocation_unavailable: bool,
    next_task_id: u32,
}
pub(crate) fn info() -> ProviderInfo {
    ProviderInfo {
        provider_instance_id: ProviderInstanceId::from_bytes([1; 16]),
        root_account: AccountId32::from_bytes([9; 32]),
        payload_version: PAYLOAD_VERSION,
    }
}
fn fake() -> Result<Arc<Mutex<Fake>>, ContractError> {
    Ok(Arc::new(Mutex::new(Fake {
        snapshot: protocol::provider_core::CoreSnapshot {
            schema_version: 6,
            info: info(),
            catalog: protocol::provider_core::CatalogCore {
                roles: vec![],
                skills: vec![],
                skill_roles: vec![],
                compensation_policy: protocol::CompensationPolicy::default(),
                score_policy: ScorePolicy::new(Percentage::new(50)?, Percentage::new(50)?)?,
            },
            workers: vec![],
            projects: vec![],
        },
        jobs: BTreeMap::new(),
        receipts: BTreeMap::new(),
        nonces: BTreeMap::new(),
        submissions: 0,
        lose_reply: false,
        fail_before_execution: false,
        rejection_status: None,
        refusal_code: None,
        signing_rejection: None,
        catalog_requests: vec![],
        fail_catalog_completion: false,
        snapshot_failures: 0,
        next_outcome: None,
        next_entity: None,
        task_allocations: BTreeMap::new(),
        allocation_unavailable: false,
        next_task_id: 9,
    })))
}
fn internal(fake: Arc<Mutex<Fake>>) -> Router {
    Router::new()
        .route(
            "/internal/system-wallet",
            get(|| async {
                Json(WalletView {
                    wallet_id: WalletId::from_bytes([9; 16]),
                    principal_id: None,
                    account_id: info().root_account,
                    lifecycle: WalletLifecycle::Active,
                })
            }),
        )
        .route(
            "/internal/info",
            get(|State(fake): State<Arc<Mutex<Fake>>>| async move {
                Json(fake.lock().await.snapshot.info.clone())
            }),
        )
        .route(
            "/internal/snapshot",
            get(|State(fake): State<Arc<Mutex<Fake>>>| async move {
                let mut fake = fake.lock().await;
                if fake.snapshot_failures > 0 { fake.snapshot_failures -= 1; return StatusCode::SERVICE_UNAVAILABLE.into_response(); }
                Json(fake.snapshot.clone()).into_response()
            }),
        )
        // The fake chain's accounts hold nothing of its payment asset.
        .route(
            "/internal/balance",
            get(|axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>| async move {
                let account = parse(query.get("account").ok_or(Error::Invalid)?)?;
                Ok::<_, Error>(Json(BalanceView { account, asset: fake_payment_asset(), available: Money::ZERO }))
            }),
        )
        .route(
            "/internal/accounts/{account}/nonce",
            get(
                |State(fake): State<Arc<Mutex<Fake>>>, Path(account): Path<String>| async move {
                    let account = parse(&account)?;
                    Ok::<_, Error>(Json(AccountNonce {
                        account,
                        nonce: *fake.lock().await.nonces.get(&account).unwrap_or(&0),
                    }))
                },
            ),
        )
        .route("/internal/catalog/skill-requests", get(|State(fake): State<Arc<Mutex<Fake>>>, axum::extract::Query(query): axum::extract::Query<BTreeMap<String,String>>| async move {
            let fake=fake.lock().await;
            let account=query.get("account").and_then(|v|v.parse::<AccountId32>().ok());
            Json(fake.catalog_requests.iter().filter(|r|account==Some(fake.snapshot.info.root_account)||account==Some(r.requester)).cloned().collect::<Vec<_>>())
        }))
        .route("/internal/signing-jobs", post(sign))
        .route(
            "/internal/signing-jobs/{operation}",
            get(
                |State(fake): State<Arc<Mutex<Fake>>>, Path(id): Path<String>| async move {
                    Ok::<_, Error>(Json(
                        fake.lock()
                            .await
                            .jobs
                            .get(&parse(&id)?)
                            .cloned()
                            .ok_or(Error::NotFound)?,
                    ))
                },
            ),
        )
        .route("/internal/task-allocations/{operation}", get(|State(fake): State<Arc<Mutex<Fake>>>, Path(id): Path<String>| async move {
            let fake = fake.lock().await;
            if fake.allocation_unavailable { return Err(Error::Dependency); }
            Ok::<_, Error>(Json(fake.task_allocations.get(&parse(&id)?).cloned().ok_or(Error::NotFound)?))
        }))
        .route("/internal/contracts/call", post(submit))
        .route(
            "/internal/receipts/{operation}",
            get(
                |State(fake): State<Arc<Mutex<Fake>>>, Path(id): Path<String>| async move {
                    Ok::<_, Error>(Json(
                        fake.lock()
                            .await
                            .receipts
                            .get(&parse(&id)?)
                            .cloned()
                            .ok_or(Error::NotFound)?,
                    ))
                },
            ),
        )
        .with_state(fake)
}
async fn sign(
    State(fake): State<Arc<Mutex<Fake>>>,
    Json(request): Json<CreateSigningJobRequest>,
) -> Result<Json<SigningJobView>, Error> {
    let call = UnsignedContractCallV1::decode_signable(&request.signable_payload)
        .map_err(|_| Error::Invalid)?;
    assert_eq!(
        request.payload_hash,
        payload_hash(&request.signable_payload)
    );
    assert_eq!(request.operation_id, call.operation_id);
    let mut fake = fake.lock().await;
    let job = match fake.signing_rejection {
        None => SigningJobView {
            operation_id: request.operation_id,
            wallet_id: request.wallet_id,
            account_id: call.origin,
            status: SigningJobStatus::Signed,
            signature: Some(Sr25519Signature::from_bytes([7; 64])),
            rejection_code: None,
        },
        Some(code) => SigningJobView {
            operation_id: request.operation_id,
            wallet_id: request.wallet_id,
            account_id: call.origin,
            status: SigningJobStatus::Rejected,
            signature: None,
            rejection_code: Some(code.into()),
        },
    };
    fake.jobs.insert(request.operation_id, job.clone());
    Ok(Json(job))
}
async fn submit(
    State(fake): State<Arc<Mutex<Fake>>>,
    Json(signed): Json<SignedContractCallV1>,
) -> Result<Response, Error> {
    let mut fake = fake.lock().await;
    let call = signed.call;
    fake.submissions += 1;
    if fake.fail_before_execution {
        return Ok(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    // As the provider: a known call is replayed before any refusal.
    if let Some(receipt) = fake.receipts.get(&call.operation_id) {
        return Ok(Json(receipt).into_response());
    }
    if let Some(status) = fake.rejection_status {
        let code = fake.refusal_code.unwrap_or("refused");
        return Ok((
            status,
            Json(serde_json::json!({"code": code, "message": "refused"})),
        )
            .into_response());
    }
    if call.expires_at.get() <= u64::try_from(now()?).map_err(|_| Error::Internal)? {
        return Ok((
            StatusCode::CONFLICT,
            Json(serde_json::json!({"code": "expired_call", "message": "expired call"})),
        )
            .into_response());
    }
    assert_eq!(call.nonce, *fake.nonces.get(&call.origin).unwrap_or(&0));
    fake.nonces.insert(call.origin, call.nonce + 1);
    let outcome = fake
        .next_outcome
        .take()
        .unwrap_or(ExecutionOutcome::Success);
    let entity = if outcome == ExecutionOutcome::Success {
        fake.next_entity
            .take()
            .or_else(|| catalog_documents::apply_fixture_facts(&mut fake, &call))
    } else {
        None
    };
    let receipt = OperationReceipt {
        operation_id: call.operation_id,
        provider_instance_id: call.provider_instance_id,
        origin: call.origin,
        nonce: call.nonce,
        outcome,
        created_entity_id: entity,
        first_event_cursor: None,
        last_event_cursor: None,
        finalized_at: UnixSeconds::new(u64::try_from(now()?).map_err(|_| Error::Internal)?),
    };
    let receipt = task_support::apply_fixture(&mut fake, &call, receipt)?;
    fake.receipts.insert(call.operation_id, receipt.clone());
    if fake.lose_reply {
        fake.lose_reply = false;
        return Ok(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    Ok(Json(receipt).into_response())
}
async fn app(internal: &Server) -> Result<Arc<App>, Error> {
    let base = std::env::var("TEST_ADAPTER_DATABASE_URL").map_err(|_| Error::Config)?;
    let schema = format!(
        "adapter_test_{:032x}",
        u128::from_le_bytes(crate::state::random()?)
    );
    let admin = sqlx::PgPool::connect(&base).await?;
    // `schema` contains only a fixed prefix and locally generated lowercase hex digits.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await?;
    admin.close().await;
    let separator = if base.contains('?') { '&' } else { '?' };
    let database_url = format!("{base}{separator}options=-csearch_path%3D{schema}");
    Ok(Arc::new(
        App::new(test_config(database_url, internal)?).await?,
    ))
}
fn test_config(database_url: String, internal: &Server) -> Result<Config, Error> {
    Ok(Config {
        bind_addr: "127.0.0.1:0".into(),
        database_url,
        allowed_origins: BTreeSet::from([
            "http://localhost:8088".into(),
            "http://localhost:3000".into(),
        ]),
        cookie_secure: false,
        dispute_channel_allow_participants: false,
        admin_username: "admin".into(),
        admin_password: Zeroizing::new(PASSWORD.into()),
        openapi: "{}".into(),
        platform: crate::platform::load(None)?,
        chain: crate::state::ChainConfig {
            snapshot: "unused".into(),
            data_dir: "unused".into(),
            contracts_dir: "unused".into(),
            derivation_secret: Zeroizing::new(DERIVATION_SECRET.into()),
            community: None,
            track: chain_provider::Track::default(),
            governance: false,
            fake: Some(internal.chain.clone()),
        },
        payments: Some(crate::top_ups::Payments::new(
            "http://localhost:8088",
            &BTreeSet::from(["http://localhost:8088".into()]),
        )?),
    })
}
async fn register(app: &App, name: &str) -> Result<(Session, String), Box<dyn std::error::Error>> {
    let response = auth::register(
        app,
        RegisterRequest {
            username: name.into(),
            password: PASSWORD.into(),
            display_name: name.into(),
        },
    )
    .await?;
    session_of(app, &response).await
}
/// Log in with the test password.
async fn login(app: &App, name: &str) -> Result<(Session, String), Box<dyn std::error::Error>> {
    let response = auth::login(
        app,
        LoginRequest {
            username: name.into(),
            password: PASSWORD.into(),
        },
    )
    .await?;
    session_of(app, &response).await
}
/// Another instance beside `app` with `config`: the same database and chain,
/// without the start that ends every session.
fn replica(app: &App, config: Config) -> App {
    App {
        config,
        db: app.db.clone(),
        chain: app.chain.clone(),
        ceremonies: std::sync::Mutex::default(),
        credentials: app.credentials.clone(),
        password_slots: Arc::new(tokio::sync::Semaphore::new(4)),
        request_slots: tokio::sync::Semaphore::new(128),
        stream_slots: Arc::new(tokio::sync::Semaphore::new(256)),
    }
}
/// The session a response's cookie opened.
async fn session_of(
    app: &App,
    response: &Response,
) -> Result<(Session, String), Box<dyn std::error::Error>> {
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .ok_or("cookie missing")?
        .to_str()?
        .split(';')
        .next()
        .ok_or("cookie missing")?
        .to_owned();
    assert!(cookie.starts_with("digesta_session="));
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse()?);
    Ok((auth::authenticate(app, &headers).await?, cookie))
}
fn create() -> ProviderCommand {
    ProviderCommand::CreateProject(CreateProjectRequest {
        title: "A project".into(),
        description: "Description".into(),
    })
}
async fn drive(app: &App, session: &Session, id: OperationId) -> Result<OperationView, Error> {
    for _ in 0..8 {
        sqlx::query("UPDATE operations SET next_attempt_at = 0 WHERE operation_id = $1")
            .bind(id.to_string())
            .execute(&app.db)
            .await?;
        if let Some(job) = operations::claim(app).await? {
            operations::process(app, job).await?;
        }
        let view = operations::read(app, session, id).await?;
        if matches!(
            view.status,
            ProviderOperationStatus::Finalized
                | ProviderOperationStatus::Rejected
                | ProviderOperationStatus::Expired
        ) {
            return Ok(view);
        }
    }
    operations::read(app, session, id).await
}

#[tokio::test]
async fn profile_images_are_bounded_public_and_owner_written() -> TestResult {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0bIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\xa5\xf6E@\x00\x00\x00\x00IEND\xaeB`\x82";
    let internal = Server::start(internal(fake()?)).await?;
    let app = app(&internal).await?;
    let adapter = Server::start(http::router(app.clone())).await?;
    let client = reqwest::Client::new();
    let (owner, cookie) = register(&app, "image-owner").await?;
    let (outsider, outsider_cookie) = register(&app, "image-outsider").await?;
    let profile_url = format!("{}/api/profiles/me", adapter.url);
    let upload_url = format!("{}/api/profiles/me/client/image", adapter.url);
    let public_url = format!(
        "{}/api/profiles/{}/client/image",
        adapter.url, owner.view.principal_id
    );

    let missing = client.get(&public_url).send().await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let profile = serde_json::json!({
        "section": "client", "profile": {
            "name": "Image owner", "company": null, "department": null,
            "website": null, "description": null, "location": null,
            "languages": []
        }
    });
    let saved = client
        .put(&profile_url)
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &owner.view.csrf_token)
        .json(&profile)
        .send()
        .await?;
    assert_eq!(saved.status(), StatusCode::OK);
    let no_csrf = client
        .put(&upload_url)
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(PNG.to_vec())
        .send()
        .await?;
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
    let uploaded = client
        .put(&upload_url)
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &owner.view.csrf_token)
        .header(header::CONTENT_TYPE, "image/png")
        .body(PNG.to_vec())
        .send()
        .await?;
    assert_eq!(uploaded.status(), StatusCode::NO_CONTENT);
    let public = client.get(&public_url).send().await?;
    assert_eq!(public.status(), StatusCode::OK);
    assert_eq!(public.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(public.headers()["x-content-type-options"], "nosniff");
    assert_eq!(public.bytes().await?.as_ref(), PNG);

    let worker_profile = serde_json::json!({
        "section": "worker", "profile": {
            "name": "Image worker", "githubUsername": null, "portfolioUrl": null,
            "biography": null, "background": null, "proficiency": null,
            "location": null, "languages": []
        }
    });
    assert_eq!(
        client
            .put(&profile_url)
            .header(header::COOKIE, &cookie)
            .header("x-csrf-token", &owner.view.csrf_token)
            .json(&worker_profile)
            .send()
            .await?
            .status(),
        StatusCode::OK
    );
    let worker_upload = format!("{}/api/profiles/me/worker/image", adapter.url);
    let worker_public = format!(
        "{}/api/profiles/{}/worker/image",
        adapter.url, owner.view.principal_id
    );
    let mut larger_image = PNG.to_vec();
    larger_image.resize(MAX_SIGNABLE_BYTES + 1, 0);
    assert_eq!(
        client
            .put(worker_upload)
            .header(header::COOKIE, &cookie)
            .header("x-csrf-token", &owner.view.csrf_token)
            .header(header::CONTENT_TYPE, "image/png")
            .body(larger_image.clone())
            .send()
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        client
            .get(worker_public)
            .send()
            .await?
            .bytes()
            .await?
            .as_ref(),
        larger_image.as_slice()
    );

    let unauthorized = client
        .put(&upload_url)
        .header(header::COOKIE, &outsider_cookie)
        .header("x-csrf-token", &outsider.view.csrf_token)
        .header(header::CONTENT_TYPE, "image/png")
        .body(PNG.to_vec())
        .send()
        .await?;
    assert_eq!(unauthorized.status(), StatusCode::NOT_FOUND);
    let invalid = client
        .put(&upload_url)
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &owner.view.csrf_token)
        .header(header::CONTENT_TYPE, "image/png")
        .body(b"<script>bad</script>".to_vec())
        .send()
        .await?;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    let unsupported = client
        .put(&upload_url)
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &owner.view.csrf_token)
        .header(header::CONTENT_TYPE, "image/svg+xml")
        .body(b"<svg/>".to_vec())
        .send()
        .await?;
    assert_eq!(unsupported.status(), StatusCode::BAD_REQUEST);
    let oversized = client
        .put(&upload_url)
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &owner.view.csrf_token)
        .header(header::CONTENT_TYPE, "image/png")
        .body(vec![0_u8; crate::profiles::MAX_IMAGE_BYTES + 1])
        .send()
        .await?;
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        client
            .get(&public_url)
            .send()
            .await?
            .bytes()
            .await?
            .as_ref(),
        PNG
    );

    adapter.finish().await?;
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn http_auth_cors_csrf_password_and_typed_commands() -> TestResult {
    let internal = Server::start(internal(fake()?)).await?;
    let app = app(&internal).await?;
    let adapter = Server::start(http::router(app.clone())).await?;
    let client = reqwest::Client::new();
    let (user, cookie) = register(&app, "alice").await?;
    let (second_session, second_cookie) = {
        let response = auth::login(
            &app,
            LoginRequest {
                username: "ALICE".into(),
                password: PASSWORD.into(),
            },
        )
        .await?;
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .ok_or("missing cookie")?
            .to_str()?
            .split(';')
            .next()
            .ok_or("missing cookie")?
            .to_owned();
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse()?);
        (auth::authenticate(&app, &headers).await?, cookie)
    };
    for origin in ["http://localhost:8088", "http://localhost:3000"] {
        let response = client
            .get(format!("{}/api/auth/session", adapter.url))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, origin)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .ok_or("CORS missing")?,
            origin
        );
        assert_eq!(
            response.json::<SessionView>().await?.account_id,
            user.view.account_id
        );
    }
    let response = client
        .post(format!("{}/api/projects", adapter.url))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, "http://evil.invalid")
        .header("X-CSRF-Token", &user.view.csrf_token)
        .json(&CreateProjectRequest {
            title: "bad origin".into(),
            description: String::new(),
        })
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = client
        .post(format!("{}/api/projects", adapter.url))
        .header(header::COOKIE, &cookie)
        .json(&CreateProjectRequest {
            title: "missing csrf".into(),
            description: String::new(),
        })
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = client
        .post(format!("{}/api/admin/coordinators", adapter.url))
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", &user.view.csrf_token)
        .json(&serde_json::json!({"account": user.view.account_id}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = client.post(format!("{}/api/projects", adapter.url)).header(header::COOKIE, &cookie).header("X-CSRF-Token", &user.view.csrf_token)
        .json(&serde_json::json!({"title":"reject spoofing","description":"", "origin":user.view.account_id})).send().await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = client
        .post(format!("{}/api/projects", adapter.url))
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", &user.view.csrf_token)
        .json(&CreateProjectRequest {
            title: "allowed".into(),
            description: String::new(),
        })
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let accepted = response.json::<OperationRef>().await?;
    assert_eq!(accepted.status, ProviderOperationStatus::AwaitingSignature);
    let response = client
        .post(format!("{}/api/auth/password", adapter.url))
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", &user.view.csrf_token)
        .json(&ChangePasswordRequest {
            current_password: PASSWORD.into(),
            new_password: "new-independent-password-123".into(),
        })
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        auth::authenticate_hash(&app, second_session.token_hash)
            .await
            .is_err()
    );
    assert_eq!(
        auth::authenticate_hash(&app, user.token_hash)
            .await?
            .view
            .account_id,
        user.view.account_id
    );
    assert!(
        auth::login(
            &app,
            LoginRequest {
                username: "alice".into(),
                password: PASSWORD.into()
            }
        )
        .await
        .is_err()
    );
    let response = client
        .get(format!("{}/api/auth/session", adapter.url))
        .header(header::COOKIE, &second_cookie)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    // A cookie of a session that ended says so; so does any well-formed
    // cookie that names no session, and no cookie is a missing credential.
    let code = |response: reqwest::Response| async move {
        Ok::<_, Box<dyn std::error::Error>>((
            response.status(),
            response.json::<ApiError>().await?.code,
        ))
    };
    let unknown = format!("digesta_session=0x{}", "ab".repeat(32));
    for (cookie, expected) in [
        (Some(second_cookie.as_str()), "session_expired"),
        (Some(unknown.as_str()), "session_expired"),
        (None, "invalid_credentials"),
    ] {
        let mut request = client.get(format!("{}/api/auth/session", adapter.url));
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        assert_eq!(
            code(request.send().await?).await?,
            (StatusCode::UNAUTHORIZED, expected.to_owned())
        );
    }
    // A login's answer says when its session ends, as stored, and so does
    // the session's read.
    let response = auth::login(
        &app,
        LoginRequest {
            username: "alice".into(),
            password: "new-independent-password-123".into(),
        },
    )
    .await?;
    let login_cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .ok_or("missing cookie")?
        .to_str()?
        .split(';')
        .next()
        .ok_or("missing cookie")?
        .to_owned();
    let token = login_cookie
        .strip_prefix("digesta_session=")
        .ok_or("missing token")?;
    let token_hash = crate::state::hash(token.as_bytes()).to_vec();
    let answered: SessionView =
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), usize::MAX).await?)?;
    let stored: i64 = sqlx::query_scalar("SELECT expires_at FROM sessions WHERE token_hash=$1")
        .bind(&token_hash)
        .fetch_one(&app.db)
        .await?;
    assert_eq!(answered.expires_at.get(), u64::try_from(stored)?);
    let read = client
        .get(format!("{}/api/auth/session", adapter.url))
        .header(header::COOKIE, &login_cookie)
        .send()
        .await?
        .json::<SessionView>()
        .await?;
    assert_eq!(read.expires_at, answered.expires_at);
    // Past its end, the session's cookie is answered session_expired.
    sqlx::query("UPDATE sessions SET expires_at=0 WHERE token_hash=$1")
        .bind(&token_hash)
        .execute(&app.db)
        .await?;
    let ended = client
        .get(format!("{}/api/auth/session", adapter.url))
        .header(header::COOKIE, &login_cookie)
        .send()
        .await?;
    assert_eq!(
        code(ended).await?,
        (StatusCode::UNAUTHORIZED, "session_expired".to_owned())
    );
    auth::logout(&app, &user).await?;
    assert!(
        auth::authenticate_hash(&app, user.token_hash)
            .await
            .is_err()
    );
    adapter.finish().await?;
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn a_password_change_whose_answer_was_lost_is_settled_from_the_chain() -> TestResult {
    const NEXT: &str = "adapter-test-password-456";
    let internal = Server::start(internal(fake()?)).await?;
    let app = app(&internal).await?;
    register(&app, "alice").await?;
    let login = |password: &str| {
        auth::login(
            &app,
            LoginRequest {
                username: "alice".into(),
                password: password.into(),
            },
        )
    };
    let record =
        "SELECT password_hash, password_hash_next FROM principals WHERE username = 'alice'";
    let (stored, _): (String, Option<String>) = sqlx::query_as(record).fetch_one(&app.db).await?;

    // The chain never took the new device: the next login forgets it, and
    // the current password stands.
    let (lost, _) = auth::new_device(&app, Zeroizing::new(NEXT.into())).await?;
    sqlx::query("UPDATE principals SET password_hash_next = $1 WHERE username = 'alice'")
        .bind(&lost)
        .execute(&app.db)
        .await?;
    assert!(matches!(login(NEXT).await, Err(Error::Unauthorized)));
    assert_eq!(login(PASSWORD).await?.status(), StatusCode::OK);
    assert_eq!(
        sqlx::query_as::<_, (String, Option<String>)>(record)
            .fetch_one(&app.db)
            .await?,
        (stored.clone(), None)
    );

    // The chain took it, though the database never heard: the next login
    // finds the new device on the chain, and the new password stands.
    let old = auth::unlock_device(&app, Zeroizing::new(PASSWORD.into()), &stored)
        .await?
        .ok_or("the current password unlocks its device")?;
    let (next, new) = auth::new_device(&app, Zeroizing::new(NEXT.into())).await?;
    sqlx::query("UPDATE principals SET password_hash_next = $1 WHERE username = 'alice'")
        .bind(&next)
        .execute(&app.db)
        .await?;
    internal.chain.replace_device("alice", &old, &new)?;
    assert!(matches!(login(PASSWORD).await, Err(Error::Unauthorized)));
    assert_eq!(login(NEXT).await?.status(), StatusCode::OK);
    assert_eq!(
        sqlx::query_as::<_, (String, Option<String>)>(record)
            .fetch_one(&app.db)
            .await?,
        (next, None)
    );
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn records_that_are_not_devices_are_refused() -> TestResult {
    use argon2::{PasswordHasher, password_hash::SaltString};
    // A hash of the password is not a device: not even the password unlocks it.
    let hash = argon2::Argon2::default()
        .hash_password(PASSWORD.as_bytes(), &SaltString::encode_b64(&[1; 16])?)?
        .to_string();
    let internal = Server::start(internal(fake()?)).await?;
    let app = app(&internal).await?;
    register(&app, "bob").await?;
    sqlx::query("UPDATE principals SET password_hash = $1 WHERE username = 'bob'")
        .bind(&hash)
        .execute(&app.db)
        .await?;
    let login = auth::login(
        &app,
        LoginRequest {
            username: "bob".into(),
            password: PASSWORD.into(),
        },
    )
    .await;
    assert!(matches!(login, Err(Error::Unauthorized)));
    // Nor does the API start with such an administrator.
    sqlx::query("UPDATE principals SET password_hash = $1 WHERE is_admin")
        .bind(&hash)
        .execute(&app.db)
        .await?;
    assert!(matches!(
        App::new(test_config(app.config.database_url.clone(), &internal)?).await,
        Err(Error::Config)
    ));
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn passkey_login_refuses_unknown_users_and_users_without_a_passkey() -> TestResult {
    const ORIGIN: &str = "http://localhost:8088";
    let internal = Server::start(internal(fake()?)).await?;
    let app = app(&internal).await?;
    let adapter = Server::start(http::router(app.clone())).await?;
    let client = reqwest::Client::new();
    register(&app, "bob").await?;
    for name in ["bob", "unknown", "bad username!"] {
        let response = client
            .post(format!("{}/api/auth/passkeys/login/options", adapter.url))
            .header(header::ORIGIN, ORIGIN)
            .json(&serde_json::json!({"username": name}))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        assert_eq!(
            response.json::<ApiError>().await?.code,
            "invalid_credentials"
        );
    }
    adapter.finish().await?;
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn queue_is_owned_ordered_leased_and_recovers_lost_reply() -> TestResult {
    let fake = fake()?;
    let internal = Server::start(internal(fake.clone())).await?;
    let app = app(&internal).await?;
    let (alice, _) = register(&app, "alice").await?;
    let (bob, _) = register(&app, "bobby").await?;
    let key = OperationId::from_bytes([4; 16]);
    let first = operations::enqueue(&app, &alice, create(), Some(key)).await?;
    assert_eq!(
        first,
        operations::enqueue(&app, &alice, create(), Some(key)).await?
    );
    assert!(
        operations::enqueue(&app, &bob, create(), Some(key))
            .await
            .is_err()
    );
    assert!(operations::read(&app, &bob, key).await.is_err());
    let mut changed = create();
    if let ProviderCommand::CreateProject(request) = &mut changed {
        request.title = "Different action".into();
    }
    assert!(
        operations::enqueue(&app, &alice, changed, Some(key))
            .await
            .is_err()
    );
    let second = operations::enqueue(&app, &alice, create(), None).await?;
    let third = operations::enqueue(&app, &bob, create(), None).await?;
    let claim_a = operations::claim(&app).await?.ok_or("missing job")?;
    let claim_b = operations::claim(&app)
        .await?
        .ok_or("unrelated wallet blocked")?;
    assert!(operations::claim(&app).await?.is_none());
    let rows = sqlx::query("SELECT operation_id FROM operations WHERE lease_token IS NOT NULL ORDER BY creation_sequence").fetch_all(&app.db).await?;
    assert_eq!(
        rows[0].try_get::<String, _>("operation_id")?,
        key.to_string()
    );
    assert_eq!(
        rows[1].try_get::<String, _>("operation_id")?,
        third.operation_id.to_string()
    );
    // Expired lease holders cannot overwrite a replacement claim's work.
    sqlx::query("UPDATE operations SET lease_until = 0 WHERE operation_id = $1")
        .bind(key.to_string())
        .execute(&app.db)
        .await?;
    let reclaimed = operations::claim(&app)
        .await?
        .ok_or("lease not reclaimed")?;
    operations::process(&app, claim_a).await?;
    let row = sqlx::query("SELECT signable_payload FROM operations WHERE operation_id = $1")
        .bind(key.to_string())
        .fetch_one(&app.db)
        .await?;
    assert!(
        row.try_get::<Option<Vec<u8>>, _>("signable_payload")?
            .is_none()
    );
    operations::process(&app, reclaimed).await?;
    operations::process(&app, claim_b).await?;
    fake.lock().await.lose_reply = true;
    let first = drive(&app, &alice, key).await?;
    assert_eq!(first.status, ProviderOperationStatus::Finalized);
    assert_eq!(first.receipt.ok_or("missing receipt")?.nonce, 0);
    let second = drive(&app, &alice, second.operation_id).await?;
    assert_eq!(second.status, ProviderOperationStatus::Finalized);
    assert_eq!(second.receipt.ok_or("missing second receipt")?.nonce, 1);
    assert_eq!(fake.lock().await.submissions, 2);
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn unanswered_submissions_are_sent_again_and_a_provider_reset_leaves_them_unknown()
-> TestResult {
    let fake = fake()?;
    fake.lock().await.fail_before_execution = true;
    let internal = Server::start(internal(fake.clone())).await?;
    let app = app(&internal).await?;
    let (alice, _) = register(&app, "alice").await?;
    let first = operations::enqueue(&app, &alice, create(), None).await?;
    let queued = operations::enqueue(&app, &alice, create(), None).await?;
    let unresolved = drive(&app, &alice, first.operation_id).await?;
    assert_eq!(unresolved.status, ProviderOperationStatus::OutcomeUnknown);
    assert!(unresolved.receipt.is_none());
    // Without a receipt the call did not run: it is sent on every attempt.
    let sent = fake.lock().await.submissions;
    assert!(sent > 5, "{sent}");
    let before = sqlx::query("SELECT signable_payload, signed_json, provider_instance_id FROM operations WHERE operation_id = $1")
        .bind(first.operation_id.to_string()).fetch_one(&app.db).await?;
    let original_bytes: Vec<u8> = before.try_get("signable_payload")?;
    let original_signed: String = before.try_get("signed_json")?;
    fake.lock().await.snapshot.info.provider_instance_id = ProviderInstanceId::from_bytes([6; 16]);
    let unresolved = drive(&app, &alice, first.operation_id).await?;
    assert_eq!(unresolved.status, ProviderOperationStatus::OutcomeUnknown);
    assert_eq!(
        unresolved.error_code.as_deref(),
        Some("provider_instance_changed")
    );
    assert_eq!(fake.lock().await.submissions, sent);
    assert_eq!(
        operations::read(&app, &alice, queued.operation_id)
            .await?
            .status,
        ProviderOperationStatus::AwaitingSignature
    );
    let after = sqlx::query("SELECT signable_payload, signed_json, provider_instance_id FROM operations WHERE operation_id = $1")
        .bind(first.operation_id.to_string()).fetch_one(&app.db).await?;
    assert_eq!(
        after.try_get::<Vec<u8>, _>("signable_payload")?,
        original_bytes
    );
    assert_eq!(after.try_get::<String, _>("signed_json")?, original_signed);
    assert_eq!(
        after.try_get::<String, _>("provider_instance_id")?,
        info().provider_instance_id.to_string()
    );
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn an_unanswered_submission_ends_in_its_receipt_or_a_refusal() -> TestResult {
    let fake = fake()?;
    fake.lock().await.fail_before_execution = true;
    let internal = Server::start(internal(fake.clone())).await?;
    let app = app(&internal).await?;
    let (alice, _) = register(&app, "alice").await?;
    let ran = operations::enqueue(&app, &alice, create(), None).await?;
    let refused = operations::enqueue(&app, &alice, create(), None).await?;
    assert_eq!(
        drive(&app, &alice, ran.operation_id).await?.status,
        ProviderOperationStatus::OutcomeUnknown
    );
    // The chain answers again: the call runs once.
    fake.lock().await.fail_before_execution = false;
    let view = drive(&app, &alice, ran.operation_id).await?;
    assert_eq!(view.status, ProviderOperationStatus::Finalized);
    assert_eq!(view.receipt.ok_or("missing receipt")?.nonce, 0);
    // A refusal after a submission that went unanswered is a rejection: the
    // provider answers a call it ran with its receipt, before any refusal.
    fake.lock().await.fail_before_execution = true;
    let sent = fake.lock().await.submissions;
    assert_eq!(
        drive(&app, &alice, refused.operation_id).await?.status,
        ProviderOperationStatus::OutcomeUnknown
    );
    assert!(fake.lock().await.submissions > sent, "not submitted");
    {
        let mut fake = fake.lock().await;
        fake.fail_before_execution = false;
        fake.rejection_status = Some(StatusCode::CONFLICT);
    }
    let view = drive(&app, &alice, refused.operation_id).await?;
    assert_eq!(view.status, ProviderOperationStatus::Rejected);
    assert_eq!(view.error_code.as_deref(), Some("provider_rejected"));
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn a_busy_or_timed_out_chain_is_asked_again_not_a_refusal() -> TestResult {
    let fake = fake()?;
    let internal = Server::start(internal(fake.clone())).await?;
    let app = app(&internal).await?;
    let (alice, _) = register(&app, "alice").await?;
    for (status, code) in [
        (StatusCode::TOO_MANY_REQUESTS, "provider_busy"),
        (StatusCode::REQUEST_TIMEOUT, "timeout"),
    ] {
        {
            let mut fake = fake.lock().await;
            fake.rejection_status = Some(status);
            fake.refusal_code = Some(code);
        }
        let sent = fake.lock().await.submissions;
        let operation = operations::enqueue(&app, &alice, create(), None).await?;
        let view = drive(&app, &alice, operation.operation_id).await?;
        assert_eq!(
            view.status,
            ProviderOperationStatus::OutcomeUnknown,
            "{status}"
        );
        assert!(
            fake.lock().await.submissions > sent + 1,
            "{status}: not sent again"
        );
        {
            let mut fake = fake.lock().await;
            fake.rejection_status = None;
            fake.refusal_code = None;
        }
        let view = drive(&app, &alice, operation.operation_id).await?;
        assert_eq!(view.status, ProviderOperationStatus::Finalized, "{status}");
    }
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn a_passkey_session_ends_with_its_passkey() -> TestResult {
    let internal = Server::start(internal(fake()?)).await?;
    let app = app(&internal).await?;
    let (alice, _) = register(&app, "alice").await?;
    sqlx::query("INSERT INTO passkey_credentials(credential_ref, credential_id, principal_id, passkey_json, created_at) SELECT 'a-passkey', '\\x0102'::bytea, principal_id, '{}', 0 FROM principals WHERE username = 'alice'")
        .execute(&app.db)
        .await?;
    let wallet = WalletView {
        wallet_id: alice.wallet,
        principal_id: Some(alice.view.principal_id),
        account_id: alice.view.account_id,
        lifecycle: WalletLifecycle::Active,
    };
    // A passkey that is not the account's opens nothing.
    assert!(matches!(
        auth::create_passkey_session(&app, alice.view.principal_id, wallet.clone(), "another")
            .await,
        Err(Error::Unauthorized)
    ));
    let response =
        auth::create_passkey_session(&app, alice.view.principal_id, wallet, "a-passkey").await?;
    let (with_passkey, _) = session_of(&app, &response).await?;
    sqlx::query("DELETE FROM passkey_credentials WHERE credential_ref = 'a-passkey'")
        .execute(&app.db)
        .await?;
    assert!(
        auth::authenticate_hash(&app, with_passkey.token_hash)
            .await
            .is_err()
    );
    // The password's session stays.
    auth::authenticate_hash(&app, alice.token_hash).await?;
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn an_operation_refused_for_an_ended_session_says_so() -> TestResult {
    let fake = fake()?;
    let internal = Server::start(internal(fake.clone())).await?;
    let app = app(&internal).await?;
    let (alice, _) = register(&app, "alice").await?;
    // The wallet has no session to sign with.
    fake.lock().await.signing_rejection = Some("session_expired");
    let unsigned = operations::enqueue(&app, &alice, create(), None).await?;
    let view = drive(&app, &alice, unsigned.operation_id).await?;
    assert_eq!(view.status, ProviderOperationStatus::Rejected);
    assert_eq!(view.error_code.as_deref(), Some("session_expired"));
    // Another reason to refuse keeps its general code.
    fake.lock().await.signing_rejection = Some("other");
    let other = operations::enqueue(&app, &alice, create(), None).await?;
    let view = drive(&app, &alice, other.operation_id).await?;
    assert_eq!(view.error_code.as_deref(), Some("signing_rejected"));
    // The session ends between signing and sending.
    {
        let mut fake = fake.lock().await;
        fake.signing_rejection = None;
        fake.rejection_status = Some(StatusCode::BAD_REQUEST);
        fake.refusal_code = Some("session_expired");
    }
    let unsent = operations::enqueue(&app, &alice, create(), None).await?;
    let view = drive(&app, &alice, unsent.operation_id).await?;
    assert_eq!(view.status, ProviderOperationStatus::Rejected);
    assert_eq!(view.error_code.as_deref(), Some("session_expired"));
    // The account's next operation runs.
    {
        let mut fake = fake.lock().await;
        fake.rejection_status = None;
        fake.refusal_code = None;
    }
    let next = operations::enqueue(&app, &alice, create(), None).await?;
    assert_eq!(
        drive(&app, &alice, next.operation_id).await?.status,
        ProviderOperationStatus::Finalized
    );
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn a_stopped_chain_ends_the_watch_with_an_error() -> TestResult {
    let internal = Server::start(internal(fake()?)).await?;
    let app = app(&internal).await?;
    let (stop, stopping) = watch::channel(false);
    let every = Duration::from_millis(10);
    let watching = tokio::spawn({
        let chain = app.chain.clone();
        let stopping = stopping.clone();
        async move { chain.watch(every, stopping).await }
    });
    tokio::time::sleep(every * 5).await;
    assert!(!watching.is_finished());
    internal.chain.stop()?;
    let ended = tokio::time::timeout(Duration::from_secs(5), watching).await??;
    assert!(matches!(ended, Err(Error::Dependency)));
    // Without a stop, the process's own stop ends the watch.
    let quiet = Server::start(self::internal(fake()?)).await?;
    let app = self::app(&quiet).await?;
    let watching = tokio::spawn({
        let chain = app.chain.clone();
        async move { chain.watch(every, stopping).await }
    });
    stop.send(true)?;
    assert!(
        tokio::time::timeout(Duration::from_secs(5), watching)
            .await??
            .is_ok()
    );
    quiet.finish().await?;
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn only_client_and_assigned_coordinator_can_cancel_or_dispute() -> TestResult {
    let fake = fake()?;
    let internal = Server::start(internal(fake.clone())).await?;
    let app = app(&internal).await?;
    let (client, _) = register(&app, "client").await?;
    let (coordinator, _) = register(&app, "coordinator").await?;
    let (outsider, _) = register(&app, "outsider").await?;
    let project_id = EntityId::from_bytes([8; 16]);
    fake.lock().await.snapshot.projects.push(
        stage_project(
            &app,
            info().provider_instance_id,
            ProjectView {
                completed: false,
                evaluations: Vec::new(),
                project_id,
                client: client.view.account_id,
                coordinator: coordinator.view.account_id,
                created_at: Some(UnixSeconds::new(1_788_912_000)),
                title: "Permission boundary".into(),
                description: String::new(),
                planning: PlanningView {
                    revision: 0,
                    status: PlanningStatus::AwaitingQuote,
                    quote: None,
                    escrow: Money::ZERO,
                    frozen: false,
                },
                proposals: vec![],
                execution_escrow: Money::ZERO,
                payment_asset: None,
                cancelled: false,
                active_dispute_id: None,
            },
        )
        .await?,
    );
    let request = ReasonRequest {
        reason: "Review required".into(),
    };
    for command in [
        ProviderCommand::CancelProject {
            project_id,
            request: request.clone(),
        },
        ProviderCommand::DisputePlanning {
            project_id,
            request: request.clone(),
        },
        ProviderCommand::OpenDispute(OpenDisputeRequest {
            project_id,
            milestone_id: EntityId::from_bytes([7; 16]),
            rejected_submission_id: EntityId::from_bytes([6; 16]),
            evidence: EvidenceReference::new("https://example.test/reason".to_owned())?,
            worker_percent: None,
        }),
    ] {
        operations::authorize(&app, &client, &command).await?;
        operations::authorize(&app, &coordinator, &command).await?;
        assert!(matches!(
            operations::authorize(&app, &outsider, &command).await,
            Err(Error::Forbidden)
        ));
    }
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn notifications_are_atomic_private_resumable_and_explicitly_read() -> TestResult {
    let internal = Server::start(internal(fake()?)).await?;
    let app = app(&internal).await?;
    let (alice, cookie) = register(&app, "alice").await?;
    let (bob, _) = register(&app, "bobby").await?;
    let event = |cursor, recipient| DomainEvent {
        provider_instance_id: info().provider_instance_id,
        cursor,
        operation_id: OperationId::from_bytes([4; 16]),
        kind: DomainEventKind::ProjectCreated,
        project_id: Some(EntityId::from_bytes([8; 16])),
        entity_id: None,
        recipients: vec![recipient],
        occurred_at: UnixSeconds::new(1000),
        origin: None,
    };
    let provider_page = ProviderEvents {
        provider_instance_id: info().provider_instance_id,
        events: vec![
            event(1, alice.view.account_id),
            event(2, bob.view.account_id),
            event(3, alice.view.account_id),
        ],
        next_cursor: 3,
    };
    notifications::persist(&app, 0, provider_page.clone()).await?;
    notifications::persist(&app, 0, provider_page).await?;
    let first = notifications::page(&app, alice.view.account_id, 0).await?;
    assert_eq!(first.notifications.len(), 2);
    assert!(first.notifications.iter().all(|n| n.read_at.is_none()));
    let cursor = first.notifications[0].notification_id;
    assert_eq!(
        notifications::page(&app, alice.view.account_id, cursor)
            .await?
            .notifications
            .len(),
        1
    );
    assert!(
        notifications::mark_read(&app, bob.view.account_id, cursor)
            .await
            .is_err()
    );
    let adapter = Server::start(http::router(app.clone())).await?;
    let client = reqwest::Client::new();
    let mut response = client
        .get(format!("{}/api/events?after=0", adapter.url))
        .header(header::COOKIE, &cookie)
        .header("Last-Event-ID", cursor.to_string())
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = tokio::time::timeout(Duration::from_secs(5), response.chunk())
        .await??
        .ok_or("missing event")?;
    let body = std::str::from_utf8(&bytes)?;
    assert!(body.contains("event: notification"));
    assert!(body.contains(&format!("id: {}", first.next_cursor)));
    assert!(!body.contains(&bob.view.account_id.to_string()));
    drop(response);
    assert!(
        notifications::page(&app, alice.view.account_id, 0)
            .await?
            .notifications
            .iter()
            .all(|n| n.read_at.is_none())
    );
    let marked = notifications::mark_read(&app, alice.view.account_id, cursor).await?;
    assert!(marked.read_at.is_some());
    assert_eq!(
        marked,
        notifications::mark_read(&app, alice.view.account_id, cursor).await?
    );
    let bad = ProviderEvents {
        provider_instance_id: ProviderInstanceId::from_bytes([3; 16]),
        events: vec![event(4, alice.view.account_id)],
        next_cursor: 4,
    };
    assert!(notifications::persist(&app, 0, bad).await.is_err());
    let reset = ProviderEvents {
        provider_instance_id: ProviderInstanceId::from_bytes([3; 16]),
        events: vec![],
        next_cursor: 0,
    };
    notifications::persist(&app, 0, reset).await?;
    assert_eq!(
        notifications::page(&app, alice.view.account_id, 0)
            .await?
            .notifications
            .len(),
        2
    );
    adapter.finish().await?;
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn postgres_restart_preserves_queue_and_unread_notifications() -> TestResult {
    let internal = Server::start(internal(fake()?)).await?;
    let app = app(&internal).await?;
    let (alice, _) = register(&app, "alice").await?;
    let operation = operations::enqueue(&app, &alice, create(), None).await?;
    let event = DomainEvent {
        provider_instance_id: info().provider_instance_id,
        cursor: 1,
        operation_id: operation.operation_id,
        kind: DomainEventKind::ProjectCreated,
        project_id: None,
        entity_id: None,
        recipients: vec![alice.view.account_id],
        occurred_at: UnixSeconds::new(1000),
        origin: None,
    };
    notifications::persist(
        &app,
        0,
        ProviderEvents {
            provider_instance_id: info().provider_instance_id,
            events: vec![event],
            next_cursor: 1,
        },
    )
    .await?;
    let (first, second) = tokio::join!(operations::claim(&app), operations::claim(&app));
    assert_eq!(
        usize::from(first?.is_some()) + usize::from(second?.is_some()),
        1
    );
    sqlx::query("UPDATE operations SET lease_until = 0 WHERE operation_id = $1")
        .bind(operation.operation_id.to_string())
        .execute(&app.db)
        .await?;
    let url = app.config.database_url.clone();
    drop(app);
    let reopened = App::new(test_config(url, &internal)?).await?;
    let job = operations::claim(&reopened)
        .await?
        .ok_or("lease not recovered")?;
    operations::process(&reopened, job).await?;
    assert_eq!(
        drive(&reopened, &alice, operation.operation_id)
            .await?
            .status,
        ProviderOperationStatus::Finalized
    );
    let unread = notifications::page(&reopened, alice.view.account_id, 0).await?;
    assert_eq!(unread.notifications.len(), 1);
    assert!(unread.notifications[0].read_at.is_none());
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn signup_catalog_is_public_and_contact_email_is_private() -> TestResult {
    let state = fake()?;
    let seed = protocol::provider_core::catalog_seed_v1()
        .into_iter()
        .find(|entry| entry.kind == CatalogKind::Role && entry.id == 2)
        .ok_or("role seed")?;
    let record = seed.record(info().provider_instance_id);
    state
        .lock()
        .await
        .snapshot
        .catalog
        .roles
        .push(protocol::provider_core::CatalogEntryCore {
            id: 2,
            fixed: false,
            content: protocol::provider_core::CatalogReferenceV1::Seed(PayloadHash::from_bytes(
                hash(&record.hash_input()),
            )),
        });
    let internal = Server::start(internal(state)).await?;
    let app = app(&internal).await?;
    let adapter = Server::start(http::router(app.clone())).await?;
    let client = reqwest::Client::new();
    let catalog_url = format!("{}/api/catalog", adapter.url);
    let response = client.get(&catalog_url).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    response.json::<CatalogView>().await?;
    assert_eq!(
        client
            .get(&catalog_url)
            .header(header::ORIGIN, "http://evil.invalid")
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    for path in ["/api/workers", "/api/profiles/me"] {
        assert_eq!(
            client
                .get(format!("{}{path}", adapter.url))
                .send()
                .await?
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        client
            .post(format!("{}/api/catalog/skill-requests", adapter.url))
            .json(&serde_json::json!({}))
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .put(format!("{}/api/admin/catalog", adapter.url))
            .json(&serde_json::json!({}))
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let (owner, cookie) = register(&app, "contact-owner").await?;
    let (_, other_cookie) = register(&app, "contact-other").await?;
    let profile_url = format!("{}/api/profiles/me", adapter.url);
    let mut body = serde_json::json!({"section":"worker", "profile":{"name":"Worker", "contactEmail":"worker@example.test",
        "githubUsername":null, "portfolioUrl":null, "biography":null, "background":null,
        "proficiency":null, "roleExperiences":[{"roleId":2,"proficiency":"senior"}], "location":null, "languages":[]}});
    let response = client
        .put(&profile_url)
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", &owner.view.csrf_token)
        .json(&body)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await?["worker"]["contactEmail"],
        "worker@example.test"
    );
    let private = client
        .get(&profile_url)
        .header(header::COOKIE, &cookie)
        .send()
        .await?
        .json::<serde_json::Value>()
        .await?;
    assert_eq!(private["worker"]["contactEmail"], "worker@example.test");
    let public = client
        .get(format!(
            "{}/api/profiles/{}",
            adapter.url, owner.view.principal_id
        ))
        .header(header::COOKIE, &other_cookie)
        .send()
        .await?
        .json::<serde_json::Value>()
        .await?;
    assert!(public["worker"].get("contactEmail").is_none());
    assert!(public["worker"].get("roleExperiences").is_none());
    assert_eq!(
        private["worker"]["roleExperiences"],
        body["profile"]["roleExperiences"]
    );
    let client_body = serde_json::json!({"section":"client", "profile":{
        "name":"Client", "contactEmail":"client@example.test", "company":null,
        "department":null,"website":null,"description":null,"location":null,"languages":[]
    }});
    let saved = client
        .put(&profile_url)
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", &owner.view.csrf_token)
        .json(&client_body)
        .send()
        .await?;
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(
        saved.json::<serde_json::Value>().await?["client"]["contactEmail"],
        "client@example.test"
    );
    let private_client = client
        .get(&profile_url)
        .header(header::COOKIE, &cookie)
        .send()
        .await?
        .json::<serde_json::Value>()
        .await?;
    assert_eq!(
        private_client["client"]["contactEmail"],
        "client@example.test"
    );
    let public_client = client
        .get(format!(
            "{}/api/profiles/{}",
            adapter.url, owner.view.principal_id
        ))
        .send()
        .await?
        .json::<serde_json::Value>()
        .await?;
    assert!(public_client["client"].get("contactEmail").is_none());
    let mut invalid_client = client_body.clone();
    invalid_client["profile"]["contactEmail"] = serde_json::json!("not an email");
    assert_eq!(
        client
            .put(&profile_url)
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &owner.view.csrf_token)
            .json(&invalid_client)
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    for roles in [
        serde_json::json!([{"roleId":0,"proficiency":"senior"}]),
        serde_json::json!([{"roleId":99,"proficiency":"senior"}]),
        serde_json::json!([{"roleId":2,"proficiency":"senior"},{"roleId":2,"proficiency":"junior"}]),
    ] {
        let mut invalid = body.clone();
        invalid["profile"]["roleExperiences"] = roles;
        assert_eq!(
            client
                .put(&profile_url)
                .header(header::COOKIE, &cookie)
                .header("X-CSRF-Token", &owner.view.csrf_token)
                .json(&invalid)
                .send()
                .await?
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    let other = client
        .get(&profile_url)
        .header(header::COOKIE, &other_cookie)
        .send()
        .await?
        .json::<serde_json::Value>()
        .await?;
    assert!(other["worker"].is_null());
    body["profile"]["contactEmail"] = serde_json::json!("bad email");
    assert_eq!(
        client
            .put(&profile_url)
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &owner.view.csrf_token)
            .json(&body)
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    for remove in [false, true] {
        body["profile"]["contactEmail"] = serde_json::Value::Null;
        if remove {
            body["profile"]
                .as_object_mut()
                .ok_or("profile missing")?
                .remove("contactEmail");
        }
        let response = client
            .put(&profile_url)
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &owner.view.csrf_token)
            .json(&body)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.json::<serde_json::Value>().await?["worker"]["contactEmail"].is_null());
    }
    adapter.finish().await?;
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn notifications_enrich_verified_author_and_visible_project_without_private_contacts()
-> TestResult {
    let fake = fake()?;
    let internal = Server::start(internal(fake.clone())).await?;
    let app = app(&internal).await?;
    let (owner, _) = register(&app, "notification_client").await?;
    let (coordinator, _) = register(&app, "notification_coordinator").await?;
    let doc: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/openapi.json"
    )))?;
    let mut project: ProjectView =
        serde_json::from_value(doc["components"]["schemas"]["ProjectView"]["examples"][0].clone())?;
    project.client = owner.view.account_id;
    project.coordinator = coordinator.view.account_id;
    project.title = "Real project title".into();
    fake.lock()
        .await
        .snapshot
        .projects
        .push(stage_project(&app, info().provider_instance_id, project.clone()).await?);
    sqlx::query("INSERT INTO worker_profiles(principal_id,name,contact_email,languages,image_data,image_mime_type,updated_at) VALUES($1,'Real coordinator','private@example.test',ARRAY[]::text[],$2,'image/png',1)")
        .bind(coordinator.view.principal_id.to_string()).bind(vec![1_u8,2,3]).execute(&app.db).await?;
    let event = DomainEvent {
        provider_instance_id: info().provider_instance_id,
        cursor: 1,
        operation_id: OperationId::from_bytes([8; 16]),
        kind: DomainEventKind::ProposalSubmitted,
        project_id: Some(project.project_id),
        entity_id: None,
        recipients: vec![owner.view.account_id],
        occurred_at: UnixSeconds::new(1000),
        origin: Some(coordinator.view.account_id),
    };
    notifications::persist(
        &app,
        0,
        ProviderEvents {
            provider_instance_id: info().provider_instance_id,
            events: vec![event],
            next_cursor: 1,
        },
    )
    .await?;
    let page = notifications::page(&app, owner.view.account_id, 0).await?;
    let notification = &page.notifications[0];
    assert_eq!(
        notification.project_title.as_deref(),
        Some("Real project title")
    );
    let actor = notification.actor.as_ref().ok_or("missing actor")?;
    assert_eq!(actor.account_id, coordinator.view.account_id);
    assert_eq!(actor.display_name, "Real coordinator");
    assert_eq!(
        actor.image_url,
        Some(format!(
            "/api/profiles/{}/worker/image",
            coordinator.view.principal_id
        ))
    );
    assert!(!serde_json::to_string(notification)?.contains("private@example.test"));
    let read =
        notifications::mark_read(&app, owner.view.account_id, notification.notification_id).await?;
    assert_eq!(read.actor, notification.actor);
    assert_eq!(read.project_title, notification.project_title);
    assert!(
        notifications::page(&app, coordinator.view.account_id, 0)
            .await?
            .notifications
            .is_empty()
    );
    fake.lock().await.snapshot.projects.clear();
    assert!(
        notifications::page(&app, owner.view.account_id, 0)
            .await?
            .notifications[0]
            .project_title
            .is_none()
    );
    internal.finish().await?;
    Ok(())
}

#[path = "submission_comments_tests.rs"]
mod submission_comments;

#[path = "disputes/conversations_tests.rs"]
mod dispute_conversations;

#[path = "platform/http_tests.rs"]
mod platform;

#[path = "evidence_tests.rs"]
mod evidence_commitments;

#[path = "content_tests.rs"]
mod content;

// Synthetic current-operation fixtures stage API-owned content directly.
pub(crate) fn core_project(
    project: &ProjectView,
    generation: ProviderInstanceId,
) -> Result<
    (
        protocol::provider_core::ProjectCore,
        protocol::provider_core::CreationMetadataRecordV1,
    ),
    Box<dyn std::error::Error>,
> {
    use protocol::provider_core::*;
    let record = CreationMetadataRecordV1 {
        generation,
        provenance: MetadataProvenanceV1::Creation {
            operation_id: OperationId::from_bytes([88; 16]),
            author: project.client,
        },
        content: CreationContentV1::ProjectText {
            title: project.title.clone(),
            description: project.description.clone(),
        },
    };
    let mut value = serde_json::to_value(project)?;
    let object = value.as_object_mut().ok_or("project fixture object")?;
    object.remove("title");
    object.remove("description");
    // The chain's planning holds no money, and names the asset `payment`.
    if let Some(planning) = object.get_mut("planning").and_then(|p| p.as_object_mut()) {
        planning.remove("escrow");
    }
    let payment = object.remove("paymentAsset").unwrap_or_default();
    object.insert("payment".into(), payment);
    object.insert(
        "proposals".into(),
        serde_json::to_value(core_proposals(project, generation)?.0)?,
    );
    object.insert(
        "content".into(),
        serde_json::to_value(MetadataReferenceV1::Creation(MetadataCommitmentV1 {
            operation_id: OperationId::from_bytes([88; 16]),
            hash: PayloadHash::from_bytes(hash(&record.hash_input())),
        }))?,
    );
    Ok((serde_json::from_value(value)?, record))
}
// Test setup stages current core facts and API task content.
async fn stage_project(
    app: &App,
    generation: ProviderInstanceId,
    project: ProjectView,
) -> Result<protocol::provider_core::ProjectCore, Box<dyn std::error::Error>> {
    let core = stage_project_without_tasks(app, generation, project.clone()).await?;
    stage_task_content(app, generation, project).await?;
    Ok(core)
}
async fn stage_task_content(
    app: &App,
    generation: ProviderInstanceId,
    project: ProjectView,
) -> TestResult {
    let mut tx = app.db.begin().await?;
    sqlx::query("INSERT INTO task_generations(provider_instance_id,next_task_id) VALUES($1,1) ON CONFLICT DO NOTHING")
        .bind(generation.to_string()).execute(&mut *tx).await?;
    for proposal in project.proposals {
        for milestone in proposal.milestones {
            let storage = milestone.task_storage;
            sqlx::query("INSERT INTO task_storages(provider_instance_id,task_storage_id,project_id,proposal_id,proposal_revision,milestone_id) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(provider_instance_id,task_storage_id) DO UPDATE SET proposal_revision=EXCLUDED.proposal_revision")
                .bind(generation.to_string()).bind(storage.task_storage_id.to_string()).bind(project.project_id.to_string()).bind(proposal.proposal_id.to_string()).bind(proposal.revision.to_string()).bind(milestone.milestone_id.to_string()).execute(&mut *tx).await?;
            sqlx::query(
                "DELETE FROM task_items WHERE provider_instance_id=$1 AND task_storage_id=$2",
            )
            .bind(generation.to_string())
            .bind(storage.task_storage_id.to_string())
            .execute(&mut *tx)
            .await?;
            for (ordinal, task) in storage.tasks.iter().enumerate() {
                sqlx::query("INSERT INTO task_items(provider_instance_id,task_id,task_storage_id,ordinal,payload,assignees) VALUES($1,$2,$3,$4,$5,$6)")
                    .bind(generation.to_string()).bind(i64::from(task.task_id)).bind(storage.task_storage_id.to_string()).bind(i64::try_from(ordinal)?).bind(serde_json::to_string(task)?).bind(task.task.assignees.iter().map(ToString::to_string).collect::<Vec<_>>()).execute(&mut *tx).await?;
            }
        }
    }
    sqlx::query("UPDATE task_generations SET next_task_id=GREATEST(next_task_id,COALESCE((SELECT max(task_id)+1 FROM task_items WHERE provider_instance_id=$1),1)) WHERE provider_instance_id=$1")
        .bind(generation.to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
async fn stage_project_without_tasks(
    app: &App,
    generation: ProviderInstanceId,
    project: ProjectView,
) -> Result<protocol::provider_core::ProjectCore, Box<dyn std::error::Error>> {
    let (core, record) = core_project(&project, generation)?;
    let mut tx = app.db.begin().await?;
    crate::creation_metadata::insert(
        &mut tx,
        generation,
        false,
        hash(&record.hash_input()),
        &serde_json::to_string(&record)?,
    )
    .await?;
    for record in core_proposals(&project, generation)?.1 {
        crate::proposal_metadata::insert(
            &mut tx,
            generation,
            hash(&record.hash_input()),
            &serde_json::to_string(&record)?,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(core)
}
async fn stage_worker(
    app: &App,
    generation: ProviderInstanceId,
    worker: WorkerView,
) -> Result<protocol::provider_core::WorkerCore, Box<dyn std::error::Error>> {
    use protocol::provider_core::*;
    let record = CreationMetadataRecordV1 {
        generation,
        provenance: MetadataProvenanceV1::Creation {
            operation_id: OperationId::from_bytes([88; 16]),
            author: worker.account,
        },
        content: CreationContentV1::WorkerName {
            display_name: worker.display_name.clone(),
        },
    };
    let mut value = serde_json::to_value(worker)?;
    let object = value.as_object_mut().ok_or("worker fixture object")?;
    object.remove("displayName");
    object.insert(
        "content".into(),
        serde_json::to_value(MetadataReferenceV1::Creation(MetadataCommitmentV1 {
            operation_id: OperationId::from_bytes([88; 16]),
            hash: PayloadHash::from_bytes(hash(&record.hash_input())),
        }))?,
    );
    let mut tx = app.db.begin().await?;
    crate::creation_metadata::insert(
        &mut tx,
        generation,
        true,
        hash(&record.hash_input()),
        &serde_json::to_string(&record)?,
    )
    .await?;
    tx.commit().await?;
    Ok(serde_json::from_value(value)?)
}

fn core_proposals(
    project: &ProjectView,
    generation: ProviderInstanceId,
) -> Result<
    (
        Vec<protocol::provider_core::ProposalCore>,
        Vec<protocol::provider_core::ProposalMetadataRecordV1>,
    ),
    Box<dyn std::error::Error>,
> {
    use protocol::provider_core::*;
    let mut records = Vec::new();
    let mut proposals = Vec::new();
    for proposal in &project.proposals {
        let definition = ProposalDefinition {
            title: proposal.title.clone(),
            description: proposal.description.clone(),
            milestones: proposal
                .milestones
                .iter()
                .map(|m| m.definition.clone())
                .collect(),
        };
        let record = ProposalMetadataRecordV1 {
            generation,
            project_id: project.project_id,
            provenance: ProposalProvenanceV1::Operation {
                operation_id: OperationId::from_bytes([88; 16]),
                author: project.coordinator,
                proposal_id: Some(proposal.proposal_id),
            },
            content: ProposalContentV1::Definition(definition),
        };
        let content = ProposalContentReferenceV1::Signed(MetadataCommitmentV1 {
            operation_id: OperationId::from_bytes([88; 16]),
            hash: PayloadHash::from_bytes(hash(&record.hash_input())),
        });
        records.push(record);
        let change = proposal.change_request.as_ref().map(|text| {
            let record = ProposalMetadataRecordV1 {
                generation,
                project_id: project.project_id,
                provenance: ProposalProvenanceV1::Operation {
                    operation_id: OperationId::from_bytes([88; 16]),
                    author: project.client,
                    proposal_id: Some(proposal.proposal_id),
                },
                content: ProposalContentV1::ChangeRequest(text.clone()),
            };
            let reference = ProposalContentReferenceV1::Signed(MetadataCommitmentV1 {
                operation_id: OperationId::from_bytes([88; 16]),
                hash: PayloadHash::from_bytes(hash(&record.hash_input())),
            });
            records.push(record);
            reference
        });
        let mut value = serde_json::to_value(proposal)?;
        let object = value.as_object_mut().ok_or("proposal fixture")?;
        object.remove("title");
        object.remove("description");
        object.insert("content".into(), serde_json::to_value(content)?);
        object.insert("changeRequest".into(), serde_json::to_value(change)?);
        for milestone in object
            .get_mut("milestones")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or("milestones fixture")?
        {
            milestone["definition"]
                .as_object_mut()
                .ok_or("definition fixture")?
                .remove("title");
        }
        for milestone in value["milestones"].as_array_mut().ok_or("milestones")? {
            let storage: TaskStorageView =
                serde_json::from_value(milestone["taskStorage"].clone())?;
            milestone["taskStorage"] = serde_json::to_value(TaskStorageCore::from(&storage))?;
        }
        proposals.push(serde_json::from_value(value)?);
    }
    Ok((proposals, records))
}
fn core_case(case: DisputeView) -> Result<protocol::provider_core::CoreDisputeView, Error> {
    let mut value = serde_json::to_value(case)?;
    value["milestone"]["definition"]
        .as_object_mut()
        .ok_or(Error::Internal)?
        .remove("title");
    let storage: TaskStorageView =
        serde_json::from_value(value["milestone"]["taskStorage"].clone())?;
    value["milestone"]["taskStorage"] =
        serde_json::to_value(protocol::provider_core::TaskStorageCore::from(&storage))?;
    Ok(serde_json::from_value(value)?)
}

async fn stage_proposal_documents(
    app: &App,
    generation: ProviderInstanceId,
    project: &ProjectView,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut tx = app.db.begin().await?;
    for record in core_proposals(project, generation)?.1 {
        crate::proposal_metadata::insert(
            &mut tx,
            generation,
            hash(&record.hash_input()),
            &serde_json::to_string(&record)?,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn startup_rejects_unmarked_existing_schema_without_modifying_data() -> TestResult {
    let internal = Server::start(internal(fake()?)).await?;
    let app = app(&internal).await?;
    let (owner, _) = register(&app, "schema_owner").await?;
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM principals")
        .fetch_one(&app.db)
        .await?;
    sqlx::query("DROP TABLE adapter_schema")
        .execute(&app.db)
        .await?;
    assert!(matches!(
        App::new(test_config(app.config.database_url.clone(), &internal)?).await,
        Err(Error::Schema)
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM principals")
            .fetch_one(&app.db)
            .await?,
        before
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT username FROM principals WHERE principal_id=$1")
            .bind(owner.view.principal_id.to_string())
            .fetch_one(&app.db)
            .await?,
        "schema_owner"
    );
    internal.finish().await?;
    Ok(())
}

#[tokio::test]
async fn task_initialization_is_repeatable_and_refuses_missing_content_after_core_use() -> TestResult
{
    use protocol::provider_core::TaskState;
    let fake = fake()?;
    let state = Arc::new(Mutex::new(TaskState {
        schema_version: 2,
        generation: info().provider_instance_id,
        next_task_id: 1,
        has_task_history: false,
        storages: vec![],
    }));
    let source = state.clone();
    let router = internal(fake).route(
        "/internal/task-state",
        get(move || {
            let source = source.clone();
            async move { Json(source.lock().await.clone()) }
        }),
    );
    let internal = Server::start(router).await?;
    let app = app(&internal).await?;
    crate::tasks::state::initialize_empty(&app).await?;
    crate::tasks::state::initialize_empty(&app).await?;
    sqlx::query("UPDATE task_generations SET next_task_id=9")
        .execute(&app.db)
        .await?;
    state.lock().await.next_task_id = 9;
    state.lock().await.has_task_history = true;
    crate::tasks::state::initialize_empty(&app).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT next_task_id FROM task_generations")
            .fetch_one(&app.db)
            .await?,
        9
    );
    sqlx::query("DELETE FROM task_generations")
        .execute(&app.db)
        .await?;
    assert!(matches!(
        crate::tasks::state::initialize_empty(&app).await,
        Err(Error::Conflict("task_state_missing"))
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM task_generations")
            .fetch_one(&app.db)
            .await?,
        0
    );
    internal.finish().await?;
    Ok(())
}

/// The API with the contracts on a fork of Kreivo, in this process.
async fn chain_app(snapshot: &str, data_dir: &std::path::Path) -> Result<Arc<App>, Error> {
    let base = std::env::var("TEST_ADAPTER_DATABASE_URL").map_err(|_| Error::Config)?;
    let schema = format!(
        "adapter_test_{:032x}",
        u128::from_le_bytes(crate::state::random()?)
    );
    let admin = sqlx::PgPool::connect(&base).await?;
    // `schema` contains only a fixed prefix and locally generated lowercase hex digits.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await?;
    admin.close().await;
    let separator = if base.contains('?') { '&' } else { '?' };
    let app = Arc::new(
        App::new(Config {
            bind_addr: "127.0.0.1:0".into(),
            database_url: format!("{base}{separator}options=-csearch_path%3D{schema}"),
            allowed_origins: BTreeSet::from(["http://localhost:8088".into()]),
            cookie_secure: false,
            dispute_channel_allow_participants: false,
            admin_username: "admin".into(),
            admin_password: Zeroizing::new(PASSWORD.into()),
            openapi: "{}".into(),
            platform: crate::platform::load(None)?,
            chain: crate::state::ChainConfig {
                snapshot: snapshot.into(),
                data_dir: data_dir.into(),
                contracts_dir: concat!(env!("CARGO_MANIFEST_DIR"), "/../bundles").into(),
                derivation_secret: Zeroizing::new(DERIVATION_SECRET.into()),
                community: Some(4242),
                track: chain_provider::Track::default(),
                governance: false,
                fake: None,
            },
            payments: Some(crate::top_ups::Payments::new(
                "http://localhost:8088",
                &BTreeSet::from(["http://localhost:8088".into()]),
            )?),
        })
        .await?,
    );
    Ok(app)
}

/// On a fork: a password registers a pass account, a passkey is added to it
/// and logs in, and the passkey's session signs a command. Needs a snapshot:
/// `KREIVO_FORK_SNAPSHOT=<path> cargo test -p api --release -- --ignored on_a_fork`.
#[tokio::test]
#[ignore = "needs KREIVO_FORK_SNAPSHOT"]
async fn on_a_fork_a_passkey_logs_in_and_its_session_signs() -> TestResult {
    use reqwest::Url;
    use webauthn_authenticator_rs::{WebauthnAuthenticator, softpasskey::SoftPasskey};
    use webauthn_rs_proto::{CreationChallengeResponse, RequestChallengeResponse};

    const ORIGIN: &str = "http://localhost:8088";
    const SECOND: &str = "a-second-adapter-test-password";
    const THIRD: &str = "a-third-adapter-test-password!";
    let snapshot = std::env::var("KREIVO_FORK_SNAPSHOT")?;
    let data_dir = std::env::temp_dir().join(format!("api-chain-test-{}", std::process::id()));
    if data_dir.exists() {
        std::fs::remove_dir_all(&data_dir)?;
    }
    let app = chain_app(&snapshot, &data_dir).await?;
    let (stop, stopping) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(crate::operations::run(app.clone(), stopping));
    let adapter = Server::start(http::router(app.clone())).await?;
    let client = reqwest::Client::new();
    let url = |path: &str| format!("{}{path}", adapter.url);
    let cookie_of = |response: &reqwest::Response| -> Result<String, Box<dyn std::error::Error>> {
        Ok(response
            .headers()
            .get(header::SET_COOKIE)
            .ok_or("session cookie missing")?
            .to_str()?
            .split(';')
            .next()
            .ok_or("session cookie missing")?
            .to_owned())
    };

    // A password registers the account; its session answers at once.
    let response = client
        .post(url("/api/auth/register"))
        .header(header::ORIGIN, ORIGIN)
        .json(
            &serde_json::json!({"username": "alice", "password": PASSWORD, "displayName": "Alice"}),
        )
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::CREATED);
    let cookie = cookie_of(&response)?;
    let session: serde_json::Value = response.json().await?;

    // The existing passkey routes add a passkey to it.
    let wrong = client
        .post(url("/api/auth/passkeys/register/options"))
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", session["csrfToken"].as_str().ok_or("csrf")?)
        .json(&serde_json::json!({"currentPassword": "not the password at all"}))
        .send()
        .await?;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    // A registration's ceremony belongs to the session that began it, and
    // is used once.
    let response = client
        .post(url("/api/auth/login"))
        .header(header::ORIGIN, ORIGIN)
        .json(&serde_json::json!({"username": "alice", "password": PASSWORD}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let other_cookie = cookie_of(&response)?;
    let other: serde_json::Value = response.json().await?;
    let response = client
        .post(url("/api/auth/passkeys/register/options"))
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", session["csrfToken"].as_str().ok_or("csrf")?)
        .json(&serde_json::json!({"currentPassword": PASSWORD}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let stray: serde_json::Value = response.json().await?;
    let options: CreationChallengeResponse = serde_json::from_value(stray["options"].clone())?;
    let credential = SoftPasskey::new(true)
        .do_registration(Url::parse(ORIGIN)?, options)
        .map_err(|error| format!("create: {error:?}"))?;
    let proof = serde_json::json!({"ceremonyId": stray["ceremonyId"], "credential": credential});
    for (cookie, csrf) in [
        (&other_cookie, &other["csrfToken"]),
        (&cookie, &session["csrfToken"]),
    ] {
        let response = client
            .post(url("/api/auth/passkeys/register/verify"))
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, cookie)
            .header("X-CSRF-Token", csrf.as_str().ok_or("csrf")?)
            .json(&proof)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    let response = client
        .post(url("/api/auth/passkeys/register/options"))
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", session["csrfToken"].as_str().ok_or("csrf")?)
        .json(&serde_json::json!({"currentPassword": PASSWORD}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let registration: serde_json::Value = response.json().await?;
    let mut authenticator = SoftPasskey::new(true);
    let origin = Url::parse(ORIGIN)?;
    let options: CreationChallengeResponse =
        serde_json::from_value(registration["options"].clone())?;
    let credential = authenticator
        .do_registration(origin.clone(), options)
        .map_err(|error| format!("create: {error:?}"))?;
    let response = client
        .post(url("/api/auth/passkeys/register/verify"))
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", session["csrfToken"].as_str().ok_or("csrf")?)
        .json(&serde_json::json!({"ceremonyId": registration["ceremonyId"], "credential": credential}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::CREATED);
    let listed: serde_json::Value = client
        .get(url("/api/auth/passkeys"))
        .header(header::COOKIE, &cookie)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(listed.as_array().map(Vec::len), Some(1));

    // A registration cut short leaves a row that is not confirmed. Listing
    // asks the chain: the passkey it has is confirmed again, and one it
    // never got is forgotten.
    // Only a registration that can no longer be on its way is judged.
    sqlx::query("UPDATE passkey_credentials SET passkey_json = '{\"pending\":true}', created_at = created_at - 600")
        .execute(&app.db)
        .await?;
    sqlx::query("INSERT INTO passkey_credentials(credential_ref, credential_id, principal_id, passkey_json, created_at) SELECT 'never-added', '\\x0102'::bytea, principal_id, '{\"pending\":true}', 0 FROM principals WHERE username = 'alice'")
        .execute(&app.db)
        .await?;
    let reconciled: serde_json::Value = client
        .get(url("/api/auth/passkeys"))
        .header(header::COOKIE, &cookie)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(reconciled.as_array().map(Vec::len), Some(1));
    assert_eq!(reconciled[0]["id"], listed[0]["id"]);
    let confirmed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM passkey_credentials WHERE passkey_json::jsonb ? 'device'",
    )
    .fetch_one(&app.db)
    .await?;
    assert_eq!(confirmed, 1);

    // The passkey logs in: the same account, a new session. The account is
    // a member of the community, whose pool pays for opening it.
    let crate::chain::Chain::Kreivo(chain) = &app.chain else {
        return Err("no fork".into());
    };
    let account: protocol::AccountId32 = session["accountId"].as_str().ok_or("account")?.parse()?;
    let balance = chain.balance(account).await?;

    // A login's ceremony ends with its time.
    let response = client
        .post(url("/api/auth/passkeys/login/options"))
        .header(header::ORIGIN, ORIGIN)
        .json(&serde_json::json!({"username": "alice"}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let stale: serde_json::Value = response.json().await?;
    for ceremony in app
        .ceremonies
        .lock()
        .map_err(|_| "ceremonies")?
        .values_mut()
    {
        if let crate::auth::passkeys::chain::Ceremony::Login { expires, .. } = ceremony {
            *expires = 0;
        }
    }
    let options: RequestChallengeResponse = serde_json::from_value(stale["options"].clone())?;
    let assertion = authenticator
        .do_authentication(origin.clone(), options)
        .map_err(|error| format!("get: {error:?}"))?;
    let response = client
        .post(url("/api/auth/passkeys/login/verify"))
        .header(header::ORIGIN, ORIGIN)
        .json(&serde_json::json!({"ceremonyId": stale["ceremonyId"], "credential": assertion}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let response = client
        .post(url("/api/auth/passkeys/login/options"))
        .header(header::ORIGIN, ORIGIN)
        .json(&serde_json::json!({"username": "ALICE"}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let login: serde_json::Value = response.json().await?;
    let options: RequestChallengeResponse = serde_json::from_value(login["options"].clone())?;
    let assertion = authenticator
        .do_authentication(origin, options)
        .map_err(|error| format!("get: {error:?}"))?;
    let proof = serde_json::json!({"ceremonyId": login["ceremonyId"], "credential": assertion});
    let response = client
        .post(url("/api/auth/passkeys/login/verify"))
        .header(header::ORIGIN, ORIGIN)
        .json(&proof)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let passkey_cookie = cookie_of(&response)?;
    let passkey_session: serde_json::Value = response.json().await?;
    // The same answer again is not taken: a ceremony is used once.
    let response = client
        .post(url("/api/auth/passkeys/login/verify"))
        .header(header::ORIGIN, ORIGIN)
        .json(&proof)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(passkey_session["accountId"], session["accountId"]);
    assert_ne!(passkey_cookie, cookie);
    assert_eq!(chain.balance(account).await?, balance, "the member paid");

    // Its session signs a command, which the chain executes.
    let response = client
        .post(url("/api/workers"))
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &passkey_cookie)
        .header(
            "X-CSRF-Token",
            passkey_session["csrfToken"].as_str().ok_or("csrf")?,
        )
        .json(&serde_json::json!({
            "displayName": "Alice",
            "qualifications": {"roleIds": [3], "skillIds": [1]},
            "calendar": {"defaultWeeklyMinutes": 600, "overrides": []},
        }))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let operation: serde_json::Value = response.json().await?;
    let path = format!(
        "/api/operations/{}",
        operation["operationId"].as_str().ok_or("operation")?
    );
    let mut outcome = serde_json::Value::Null;
    for _ in 0..200 {
        let view: serde_json::Value = client
            .get(url(&path))
            .header(header::COOKIE, &passkey_cookie)
            .send()
            .await?
            .json()
            .await?;
        if view["status"] == "Finalized" {
            outcome = view["receipt"]["outcome"].clone();
            break;
        }
        assert!(
            !matches!(view["status"].as_str(), Some("Rejected" | "Expired")),
            "{view}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(outcome["type"], "Success", "{outcome}");
    let workers: serde_json::Value = client
        .get(url("/api/workers"))
        .header(header::COOKIE, &passkey_cookie)
        .send()
        .await?
        .json()
        .await?;
    assert!(
        workers.as_array().is_some_and(|workers| workers
            .iter()
            .any(|worker| worker["account"] == session["accountId"])),
        "{workers}"
    );

    // Removed with the password, the passkey no longer logs in.
    let reference = listed[0]["id"].as_str().ok_or("passkey id")?;
    let response = client
        .post(url(&format!("/api/auth/passkeys/{reference}/remove")))
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", session["csrfToken"].as_str().ok_or("csrf")?)
        .json(&serde_json::json!({"currentPassword": PASSWORD}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    // The session it opened ended with it; the one that removed it stays.
    for (session_cookie, status) in [
        (&passkey_cookie, StatusCode::UNAUTHORIZED),
        (&cookie, StatusCode::OK),
    ] {
        let response = client
            .get(url("/api/auth/session"))
            .header(header::COOKIE, session_cookie)
            .send()
            .await?;
        assert_eq!(response.status(), status);
    }
    let response = client
        .post(url("/api/auth/passkeys/login/options"))
        .header(header::ORIGIN, ORIGIN)
        .json(&serde_json::json!({"username": "alice"}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // A password change replaces the device: the old password is refused
    // from then on and the account is the same.
    let login = |password: &'static str| {
        client
            .post(url("/api/auth/login"))
            .header(header::ORIGIN, ORIGIN)
            .json(&serde_json::json!({"username": "alice", "password": password}))
            .send()
    };
    // A login that arrives while the change is on its way waits for it or
    // comes before it: it never undoes the record of the new device.
    let change = client
        .post(url("/api/auth/password"))
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", session["csrfToken"].as_str().ok_or("csrf")?)
        .json(&serde_json::json!({"currentPassword": PASSWORD, "newPassword": SECOND}))
        .send();
    let meanwhile = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        login(PASSWORD).await
    };
    let (response, during) = tokio::join!(change, meanwhile);
    assert_eq!(response?.status(), StatusCode::NO_CONTENT);
    assert!(
        [StatusCode::OK, StatusCode::UNAUTHORIZED].contains(&during?.status()),
        "a login during a password change"
    );
    let unsettled: Option<String> =
        sqlx::query_scalar("SELECT password_hash_next FROM principals WHERE username = 'alice'")
            .fetch_one(&app.db)
            .await?;
    assert_eq!(unsettled, None);
    assert_eq!(login(PASSWORD).await?.status(), StatusCode::UNAUTHORIZED);
    let response = login(SECOND).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let again: serde_json::Value = response.json().await?;
    assert_eq!(again["accountId"], session["accountId"]);

    // A change whose answer was lost left a record of a device the chain
    // never got: a login settles it, and the password that stands still works.
    let crate::chain::Chain::Kreivo(chain) = &app.chain else {
        return Err("no fork".into());
    };
    let stored: String =
        sqlx::query_scalar("SELECT password_hash FROM principals WHERE username = 'alice'")
            .fetch_one(&app.db)
            .await?;
    let (lost, _) = crate::auth::new_device(&app, Zeroizing::new(THIRD.into())).await?;
    sqlx::query("UPDATE principals SET password_hash_next = $1 WHERE username = 'alice'")
        .bind(&lost)
        .execute(&app.db)
        .await?;
    assert_eq!(login(THIRD).await?.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(login(SECOND).await?.status(), StatusCode::OK);
    let pending: Option<String> =
        sqlx::query_scalar("SELECT password_hash_next FROM principals WHERE username = 'alice'")
            .fetch_one(&app.db)
            .await?;
    assert_eq!(pending, None);

    // And one the chain did take, though the database never heard: the next
    // login finds the new device on the chain and the new password stands.
    let old = crate::auth::unlock_device(&app, Zeroizing::new(SECOND.into()), &stored)
        .await?
        .ok_or("the current password unlocks its device")?;
    let (next, new) = crate::auth::new_device(&app, Zeroizing::new(THIRD.into())).await?;
    sqlx::query("UPDATE principals SET password_hash_next = $1 WHERE username = 'alice'")
        .bind(&next)
        .execute(&app.db)
        .await?;
    chain.replace_device("alice", &old, &new).await?;
    assert_eq!(login(SECOND).await?.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(login(THIRD).await?.status(), StatusCode::OK);
    let settled: (String, Option<String>) = sqlx::query_as(
        "SELECT password_hash, password_hash_next FROM principals WHERE username = 'alice'",
    )
    .fetch_one(&app.db)
    .await?;
    assert_eq!(settled, (next, None));

    // An empty database beside this fork is another marketplace's: refused.
    assert!(matches!(
        chain_app(&snapshot, &data_dir).await.err(),
        Some(Error::Config)
    ));
    stop.send(true)?;
    worker.await??;
    std::fs::remove_dir_all(&data_dir)?;
    Ok(())
}

/// The payment asset of the fake chain: a test euro.
pub(crate) fn fake_payment_asset() -> protocol::PaymentAssetView {
    protocol::PaymentAssetView {
        asset: protocol::AssetLocation::Here(1),
        minimum: 10,
        symbol: "tEUR".into(),
        decimals: 2,
    }
}
