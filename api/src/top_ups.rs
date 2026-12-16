//! Top-ups: a client pays at a payment provider's checkout, and the provider
//! delivers the payment asset to an address, whose balance it then is.
//!
//! The one provider is a fake, for development and staging: its checkout is
//! a page of this API, it charges nothing, and paying mints the asset to the
//! address on the fork, once per top-up.
use std::{collections::BTreeSet, env, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{Extension, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use protocol::{AccountId32, EntityId, Money, PaymentMethod, TopUpStatus, UnixSeconds};
use serde::{Deserialize, Serialize};
use sqlx::{Row, postgres::PgRow};

use crate::{
    auth::Session,
    state::{App, Error, now, parse, random},
};

/// How long a checkout takes payments.
const CHECKOUT_SECONDS: i64 = 3600;
/// The fake provider's checkout pages, under the public base URL.
const FAKE_CHECKOUT: &str = "/api/payment-providers/fake/checkout/";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CreateTopUpRequest {
    pub(crate) amount: Money,
    pub(crate) method: PaymentMethod,
    pub(crate) return_url: String,
    #[serde(default)]
    pub(crate) destination: Option<AccountId32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TopUpView {
    pub(crate) top_up_id: EntityId,
    pub(crate) amount: Money,
    pub(crate) method: PaymentMethod,
    pub(crate) destination: AccountId32,
    pub(crate) status: TopUpStatus,
    pub(crate) checkout_url: String,
    pub(crate) created_at: UnixSeconds,
    pub(crate) updated_at: UnixSeconds,
    pub(crate) expires_at: UnixSeconds,
}

/// The payment provider top-ups go through.
pub(crate) struct Payments {
    /// The browser's origin for this API, which checkout URLs start with.
    public_base_url: url::Url,
}

impl Payments {
    /// `PAYMENT_PROVIDER` (only `fake`; unset or empty, no top-ups) and
    /// `PUBLIC_BASE_URL`, whose origin must be one of `allowed_origins`: the
    /// checkout's form posts from it.
    pub(crate) fn from_env(allowed_origins: &BTreeSet<String>) -> Result<Option<Self>, Error> {
        match env::var("PAYMENT_PROVIDER").as_deref() {
            Err(_) | Ok("") => Ok(None),
            Ok("fake") => {
                let base = env::var("PUBLIC_BASE_URL").map_err(|_| Error::Config)?;
                Self::new(&base, allowed_origins).map(Some)
            }
            Ok(_) => Err(Error::Config),
        }
    }

    pub(crate) fn new(base: &str, allowed_origins: &BTreeSet<String>) -> Result<Self, Error> {
        let url = url::Url::parse(base).map_err(|_| Error::Config)?;
        if !matches!(url.scheme(), "http" | "https")
            || !allowed_origins.contains(&url.origin().ascii_serialization())
        {
            return Err(Error::Config);
        }
        Ok(Self {
            public_base_url: url,
        })
    }

    fn checkout_url(&self, reference: &str) -> Result<String, Error> {
        Ok(self
            .public_base_url
            .join(&format!("{FAKE_CHECKOUT}{reference}"))
            .map_err(|_| Error::Internal)?
            .into())
    }
}

/// A return URL is one whose origin is exactly an allowed origin.
fn return_url(app: &App, value: &str) -> Result<url::Url, Error> {
    let url = url::Url::parse(value).map_err(|_| Error::Invalid)?;
    if !matches!(url.scheme(), "http" | "https")
        || !app
            .config
            .allowed_origins
            .contains(&url.origin().ascii_serialization())
    {
        return Err(Error::Invalid);
    }
    Ok(url)
}

fn payments(app: &App) -> Result<&Payments, Error> {
    app.config.payments.as_ref().ok_or(Error::NotFound)
}

fn seconds(value: i64) -> Result<UnixSeconds, Error> {
    Ok(UnixSeconds::new(
        u64::try_from(value).map_err(|_| Error::Internal)?,
    ))
}

fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, Error> {
    serde_json::from_value(serde_json::Value::String(value.to_owned())).map_err(|_| Error::Internal)
}

fn encode<T: Serialize>(value: &T) -> Result<String, Error> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(text) => Ok(text),
        _ => Err(Error::Internal),
    }
}

/// A stored top-up, its status as of `at`: an open one past its time has
/// expired.
struct Stored {
    view: TopUpView,
    owner: AccountId32,
    return_url: String,
}

fn stored(row: &PgRow, at: i64) -> Result<Stored, Error> {
    let expires_at: i64 = row.try_get("expires_at")?;
    let mut status: TopUpStatus = decode(&row.try_get::<String, _>("status")?)?;
    if status == TopUpStatus::AwaitingPayment && at >= expires_at {
        status = TopUpStatus::Expired;
    }
    Ok(Stored {
        view: TopUpView {
            top_up_id: parse(&row.try_get::<String, _>("top_up_id")?)?,
            amount: Money::new(
                u64::try_from(row.try_get::<i64, _>("amount")?).map_err(|_| Error::Internal)?,
            ),
            method: decode(&row.try_get::<String, _>("method")?)?,
            destination: parse(&row.try_get::<String, _>("destination")?)?,
            status,
            checkout_url: row.try_get("checkout_url")?,
            created_at: seconds(row.try_get("created_at")?)?,
            updated_at: seconds(row.try_get("updated_at")?)?,
            expires_at: seconds(expires_at)?,
        },
        owner: parse(&row.try_get::<String, _>("owner_account")?)?,
        return_url: row.try_get("return_url")?,
    })
}

/// The columns a [`Stored`] top-up is read from.
macro_rules! columns {
    () => {
        "top_up_id, owner_account, amount, method, destination, status, \
         checkout_url, return_url, created_at, updated_at, expires_at"
    };
}

/// `POST /api/top-ups`: open a checkout at the provider. A retry with the
/// same `Idempotency-Key` returns the same top-up.
pub(crate) async fn create(
    State(app): State<Arc<App>>,
    Extension(session): Extension<Session>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<TopUpView>), Error> {
    let payments = payments(&app)?;
    let request: CreateTopUpRequest = crate::http::json(&headers, &body)?;
    if request.amount == Money::ZERO || i64::try_from(request.amount.units()).is_err() {
        return Err(Error::Invalid);
    }
    let return_url = return_url(&app, &request.return_url)?;
    let key: Option<String> = headers
        .get("idempotency-key")
        .map(|value| {
            value
                .to_str()
                .map_err(|_| Error::Invalid)
                .and_then(parse::<protocol::OperationId>)
                .map(|key| key.to_string())
        })
        .transpose()?;
    let owner = session.view.account_id;
    let destination = request.destination.unwrap_or(owner);
    let id = EntityId::from_bytes(random()?);
    let reference = id.to_string();
    let checkout_url = payments.checkout_url(&reference)?;
    let created_at = now()?;
    let inserted = sqlx::query(concat!(
        "INSERT INTO top_ups (",
        columns!(),
        ", idempotency_key, provider) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$9,$10,$11,'fake') \
         ON CONFLICT (owner_account, idempotency_key) DO NOTHING RETURNING ",
        columns!()
    ))
    .bind(&reference)
    .bind(owner.to_string())
    .bind(i64::try_from(request.amount.units()).map_err(|_| Error::Invalid)?)
    .bind(encode(&request.method)?)
    .bind(destination.to_string())
    .bind(encode(&TopUpStatus::AwaitingPayment)?)
    .bind(&checkout_url)
    .bind(String::from(return_url))
    .bind(created_at)
    .bind(created_at + CHECKOUT_SECONDS)
    .bind(&key)
    .fetch_optional(&app.db)
    .await?;
    if let Some(row) = inserted {
        return Ok((StatusCode::CREATED, Json(stored(&row, created_at)?.view)));
    }
    // The key was used: the same request gets its top-up back.
    let row = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM top_ups WHERE owner_account=$1 AND idempotency_key=$2"
    ))
    .bind(owner.to_string())
    .bind(&key)
    .fetch_one(&app.db)
    .await?;
    let existing = stored(&row, created_at)?;
    if existing.view.amount != request.amount
        || existing.view.method != request.method
        || existing.view.destination != destination
    {
        return Err(Error::Conflict("idempotency_key_reused"));
    }
    Ok((StatusCode::OK, Json(existing.view)))
}

/// `GET /api/top-ups/{topUpId}`: a top-up, to the account that created it.
pub(crate) async fn read(
    State(app): State<Arc<App>>,
    Extension(session): Extension<Session>,
    Path(id): Path<String>,
) -> Result<Json<TopUpView>, Error> {
    payments(&app)?;
    let id: EntityId = parse(&id)?;
    let row = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM top_ups WHERE top_up_id=$1"
    ))
    .bind(id.to_string())
    .fetch_optional(&app.db)
    .await?
    .ok_or(Error::NotFound)?;
    let top_up = stored(&row, now()?)?;
    if top_up.owner != session.view.account_id {
        return Err(Error::NotFound);
    }
    Ok(Json(top_up.view))
}

/// Set a top-up's status, from `from` only. Whether it changed.
async fn advance(
    app: &App,
    id: EntityId,
    from: TopUpStatus,
    to: TopUpStatus,
) -> Result<bool, Error> {
    let changed =
        sqlx::query("UPDATE top_ups SET status=$3, updated_at=$4 WHERE top_up_id=$1 AND status=$2")
            .bind(id.to_string())
            .bind(encode(&from)?)
            .bind(encode(&to)?)
            .bind(now()?)
            .execute(&app.db)
            .await?;
    Ok(changed.rows_affected() == 1)
}

/// Deliver a paid top-up's asset to its address, then mark it delivered.
/// The chain delivers a top-up once, so a retry is safe.
async fn deliver(app: &App, top_up: &TopUpView) -> Result<(), Error> {
    app.chain
        .deliver_payment(
            top_up.top_up_id,
            top_up.destination,
            u128::from(top_up.amount.units()),
        )
        .await
        .map_err(|error| {
            tracing::warn!(%error, top_up = %top_up.top_up_id, "a paid top-up was not delivered");
            Error::Dependency
        })?;
    advance(
        app,
        top_up.top_up_id,
        TopUpStatus::Paid,
        TopUpStatus::Delivered,
    )
    .await?;
    Ok(())
}

/// Deliver every top-up that was paid and not delivered, as after a stop
/// between the two.
pub(crate) async fn deliver_paid(app: &App) -> Result<(), Error> {
    if app.config.payments.is_none() {
        return Ok(());
    }
    let rows = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM top_ups WHERE status=$1 ORDER BY created_at LIMIT 100"
    ))
    .bind(encode(&TopUpStatus::Paid)?)
    .fetch_all(&app.db)
    .await?;
    let at = now()?;
    // One top-up the chain refuses holds back none of the others; `deliver`
    // logged it.
    for row in rows {
        let _ = deliver(app, &stored(&row, at)?.view).await;
    }
    Ok(())
}

async fn checkout_top_up(app: &App, reference: &str) -> Result<Stored, Error> {
    payments(app)?;
    let id: EntityId = parse(reference).map_err(|_| Error::NotFound)?;
    let row = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM top_ups WHERE top_up_id=$1"
    ))
    .bind(id.to_string())
    .fetch_optional(&app.db)
    .await?
    .ok_or(Error::NotFound)?;
    stored(&row, now()?)
}

fn page(top_up: &TopUpView) -> Response {
    let method = match top_up.method {
        PaymentMethod::Card => "Card",
        PaymentMethod::Bank => "Bank transfer",
    };
    let action = if top_up.status == TopUpStatus::AwaitingPayment {
        "<form method=\"post\"><button name=\"action\" value=\"pay\">Pay</button> \
         <button name=\"action\" value=\"decline\">Decline</button></form>"
    } else {
        ""
    };
    // Every value shown is an integer, an ID or a fixed word: none needs escaping.
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Fake payment provider</title></head>\
         <body><h1>Fake payment provider</h1><p>Nothing is charged.</p>\
         <dl><dt>Amount</dt><dd>{amount}</dd><dt>Method</dt><dd>{method}</dd>\
         <dt>To</dt><dd>{destination}</dd><dt>Reference</dt><dd>{id}</dd>\
         <dt>Status</dt><dd>{status}</dd></dl>{action}</body></html>",
        amount = top_up.amount.units(),
        destination = top_up.destination,
        id = top_up.top_up_id,
        status = encode(&top_up.status).unwrap_or_default(),
    );
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html,
    )
        .into_response()
}

/// `GET` the fake provider's checkout page.
pub(crate) async fn checkout(
    State(app): State<Arc<App>>,
    Path(reference): Path<String>,
) -> Result<Response, Error> {
    Ok(page(&checkout_top_up(&app, &reference).await?.view))
}

/// `POST` the fake provider's checkout: `action=pay` delivers the asset,
/// `action=decline` fails the top-up. Either sends the browser back to the
/// top-up's return URL.
pub(crate) async fn pay(
    State(app): State<Arc<App>>,
    Path(reference): Path<String>,
    body: Bytes,
) -> Result<Response, Error> {
    let action = url::form_urlencoded::parse(&body)
        .find(|(name, _)| name == "action")
        .map(|(_, value)| value.into_owned())
        .ok_or(Error::Invalid)?;
    let top_up = checkout_top_up(&app, &reference).await?;
    let id = top_up.view.top_up_id;
    match (action.as_str(), top_up.view.status) {
        ("pay", TopUpStatus::AwaitingPayment) => {
            if advance(&app, id, TopUpStatus::AwaitingPayment, TopUpStatus::Paid).await? {
                tracing::info!(top_up = %id, "a top-up was paid at the fake provider");
            }
            // Only a paid top-up is delivered: a decline may have come first.
            let current = checkout_top_up(&app, &reference).await?.view;
            if current.status == TopUpStatus::Paid {
                deliver(&app, &current).await?;
            }
        }
        // A second press, or a stop between payment and delivery.
        ("pay", TopUpStatus::Paid) => deliver(&app, &top_up.view).await?,
        ("decline", TopUpStatus::AwaitingPayment) => {
            advance(&app, id, TopUpStatus::AwaitingPayment, TopUpStatus::Failed).await?;
        }
        ("pay" | "decline", _) => {}
        _ => return Err(Error::Invalid),
    }
    let mut back = url::Url::parse(&top_up.return_url).map_err(|_| Error::Internal)?;
    back.query_pairs_mut()
        .append_pair("topUpId", &id.to_string());
    Ok((
        StatusCode::SEE_OTHER,
        [(header::LOCATION, String::from(back))],
    )
        .into_response())
}
