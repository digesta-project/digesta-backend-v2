//! A software passkey for the end-to-end scenarios (`tools/e2e.py`):
//! it answers `WebAuthn` options as a browser with an authenticator does, so
//! that a scenario can add a passkey and log in with it. Test tooling: the
//! passkey lives in this process and is gone when it exits.
//!
//! It reads one JSON object per line and answers each with one line:
//!
//! - `{"origin": <the page's origin>, "create": <registration options>}`
//!   gets the new credential, as `navigator.credentials.create` gives it;
//! - `{"origin": <the page's origin>, "get": <login options>}` gets the
//!   assertion, as `navigator.credentials.get` gives it;
//! - a request it cannot answer gets `{"error": <why>}`.
//!
//! `cargo test -p api` builds it beside the tests, as it builds every
//! example.

use std::io::{BufRead, Write};

use serde::Deserialize;
use webauthn_authenticator_rs::prelude::Url;
use webauthn_authenticator_rs::{WebauthnAuthenticator, softpasskey::SoftPasskey};
use webauthn_rs_proto::{CreationChallengeResponse, RequestChallengeResponse};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// What a page asks of the passkey: one of `create` and `get`.
#[derive(Deserialize)]
struct Request {
    origin: String,
    create: Option<CreationChallengeResponse>,
    get: Option<RequestChallengeResponse>,
}

fn answer(
    passkey: &mut WebauthnAuthenticator<SoftPasskey>,
    line: &str,
) -> Outcome<serde_json::Value> {
    let request: Request = serde_json::from_str(line)?;
    let origin = Url::parse(&request.origin)?;
    match (request.create, request.get) {
        (Some(options), None) => {
            let credential = passkey
                .do_registration(origin, options)
                .map_err(|error| format!("create: {error:?}"))?;
            Ok(serde_json::to_value(credential)?)
        }
        (None, Some(options)) => {
            let assertion = passkey
                .do_authentication(origin, options)
                .map_err(|error| format!("get: {error:?}"))?;
            Ok(serde_json::to_value(assertion)?)
        }
        _ => Err("a request has one of `create` and `get`".into()),
    }
}

fn main() -> Outcome {
    // It says the user was verified, as after a fingerprint: the API asks for it.
    let mut passkey = WebauthnAuthenticator::new(SoftPasskey::new(true));
    let mut output = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let reply = answer(&mut passkey, &line?)
            .unwrap_or_else(|error| serde_json::json!({"error": error.to_string()}));
        writeln!(output, "{reply}")?;
        output.flush()?;
    }
    Ok(())
}
