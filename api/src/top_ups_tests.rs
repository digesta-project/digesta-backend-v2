use super::*;
use crate::top_ups::TopUpView;
use serde_json::json;

fn post_top_up(
    client: &reqwest::Client,
    url: &str,
    session: &Session,
    cookie: &str,
    key: &str,
) -> reqwest::RequestBuilder {
    client
        .post(format!("{url}/api/top-ups"))
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, "http://localhost:8088")
        .header("X-CSRF-Token", &session.view.csrf_token)
        .header("Idempotency-Key", key)
}

#[tokio::test]
async fn a_top_up_is_paid_at_the_fake_checkout_and_delivered_once() -> TestResult {
    let fake = fake()?;
    let internal = Server::start(internal(fake.clone())).await?;
    let app = app(&internal).await?;
    let (client_session, cookie) = register(&app, "top_up_client").await?;
    let (_, outsider_cookie) = register(&app, "top_up_outsider").await?;
    let server = Server::start(http::router(app.clone())).await?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let key = OperationId::from_bytes([7; 16]).to_string();
    let request =
        json!({"amount":"250","method":"card","returnUrl":"http://localhost:8088/fund?project=1"});

    // A return URL must be exactly an allowed origin's; the amount positive.
    for bad in [
        json!({"amount":"250","method":"card","returnUrl":"http://localhost:8088.evil.test/"}),
        json!({"amount":"0","method":"card","returnUrl":"http://localhost:8088/"}),
        json!({"amount":"250","method":"cash","returnUrl":"http://localhost:8088/"}),
    ] {
        let response = post_top_up(&client, &server.url, &client_session, &cookie, &key)
            .json(&bad)
            .send()
            .await?;
        assert!(response.status().is_client_error(), "{bad}");
    }

    let response = post_top_up(&client, &server.url, &client_session, &cookie, &key)
        .json(&request)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: TopUpView = response.json().await?;
    assert_eq!(created.status, TopUpStatus::AwaitingPayment);
    assert_eq!(created.asset, crate::tests::fake_payment_asset());
    assert_eq!(created.destination, client_session.view.account_id);
    assert_eq!(
        created.checkout_url,
        format!(
            "http://localhost:8088/api/payment-providers/fake/checkout/{}",
            created.top_up_id
        )
    );
    // The same key gives the same top-up back; with other terms, a conflict.
    let again = post_top_up(&client, &server.url, &client_session, &cookie, &key)
        .json(&request)
        .send()
        .await?;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(again.json::<TopUpView>().await?, created);
    let changed = post_top_up(&client, &server.url, &client_session, &cookie, &key)
        .json(&json!({"amount":"251","method":"card","returnUrl":"http://localhost:8088/"}))
        .send()
        .await?;
    assert_eq!(changed.status(), StatusCode::CONFLICT);

    // Only its creator reads it.
    let read_url = format!("{}/api/top-ups/{}", server.url, created.top_up_id);
    let outsider = client
        .get(&read_url)
        .header(header::COOKIE, &outsider_cookie)
        .send()
        .await?;
    assert_eq!(outsider.status(), StatusCode::NOT_FOUND);

    // The checkout answers without a session.
    let checkout = created
        .checkout_url
        .replace("http://localhost:8088", &server.url);
    let page = client.get(&checkout).send().await?;
    assert_eq!(page.status(), StatusCode::OK);
    let page = page.text().await?;
    assert!(page.contains("value=\"pay\""));
    assert!(page.contains("2.50 tEUR"));

    // Paying delivers the amount to the address once, and returns the browser.
    for _ in 0..2 {
        let paid = client
            .post(&checkout)
            .header(header::ORIGIN, "http://localhost:8088")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body("action=pay")
            .send()
            .await?;
        assert_eq!(paid.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            paid.headers()[header::LOCATION],
            format!(
                "http://localhost:8088/fund?project=1&topUpId={}",
                created.top_up_id
            )
            .as_str()
        );
    }
    assert_eq!(
        internal.chain.deliveries(),
        BTreeMap::from([(created.top_up_id, (client_session.view.account_id, 250))])
    );
    let read: TopUpView = client
        .get(&read_url)
        .header(header::COOKIE, &cookie)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(read.status, TopUpStatus::Delivered);

    // Declining another top-up delivers nothing, and a decline is final.
    let other_key = OperationId::from_bytes([8; 16]).to_string();
    let other: TopUpView = post_top_up(&client, &server.url, &client_session, &cookie, &other_key)
        .json(&json!({"amount":"5","method":"bank","returnUrl":"http://localhost:8088/"}))
        .send()
        .await?
        .json()
        .await?;
    let other_checkout = other
        .checkout_url
        .replace("http://localhost:8088", &server.url);
    for action in ["action=decline", "action=pay"] {
        let response = client
            .post(&other_checkout)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(action)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    }
    let declined: TopUpView = client
        .get(format!("{}/api/top-ups/{}", server.url, other.top_up_id))
        .header(header::COOKIE, &cookie)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(declined.status, TopUpStatus::Failed);
    assert_eq!(internal.chain.deliveries().len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_expired_top_up_takes_no_payment_and_a_paid_one_is_delivered_later() -> TestResult {
    let fake = fake()?;
    let internal = Server::start(internal(fake.clone())).await?;
    let app = app(&internal).await?;
    let (session, cookie) = register(&app, "top_up_late").await?;
    let server = Server::start(http::router(app.clone())).await?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut opened = Vec::new();
    for key in [1_u8, 2] {
        let key = OperationId::from_bytes([key; 16]).to_string();
        let top_up: TopUpView = post_top_up(&client, &server.url, &session, &cookie, &key)
            .json(&json!({"amount":"9","method":"card","returnUrl":"http://localhost:8088/"}))
            .send()
            .await?
            .json()
            .await?;
        opened.push(top_up);
    }
    // Past its time, a top-up reads expired and its payment is refused.
    sqlx::query("UPDATE top_ups SET expires_at=0 WHERE top_up_id=$1")
        .bind(opened[0].top_up_id.to_string())
        .execute(&app.db)
        .await?;
    let checkout = opened[0]
        .checkout_url
        .replace("http://localhost:8088", &server.url);
    let paid = client
        .post(&checkout)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body("action=pay")
        .send()
        .await?;
    assert_eq!(paid.status(), StatusCode::SEE_OTHER);
    let read = |id: EntityId| {
        client
            .get(format!("{}/api/top-ups/{id}", server.url))
            .header(header::COOKIE, &cookie)
            .send()
    };
    let expired: TopUpView = read(opened[0].top_up_id).await?.json().await?;
    assert_eq!(expired.status, TopUpStatus::Expired);
    assert!(internal.chain.deliveries().is_empty());
    // A top-up left paid, as by a stop before its delivery, is delivered by
    // the next pass.
    sqlx::query("UPDATE top_ups SET status='paid' WHERE top_up_id=$1")
        .bind(opened[1].top_up_id.to_string())
        .execute(&app.db)
        .await?;
    crate::top_ups::deliver_paid(&app).await?;
    let delivered: TopUpView = read(opened[1].top_up_id).await?.json().await?;
    assert_eq!(delivered.status, TopUpStatus::Delivered);
    assert_eq!(
        internal.chain.deliveries(),
        BTreeMap::from([(opened[1].top_up_id, (session.view.account_id, 9))])
    );
    Ok(())
}
