//! The checks the API makes of a passkey's answers before the chain sees
//! them, with a software passkey and no fork.
#![cfg(feature = "fork")]
use std::error::Error;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chain_provider::passkeys::{self, Asserted, Created, RelyingParty};
use serde_json::json;
use webauthn_authenticator_rs::{WebauthnAuthenticator, softpasskey::SoftPasskey};
use webauthn_rs_proto::{CreationChallengeResponse, RequestChallengeResponse};

type Outcome = Result<(), Box<dyn Error>>;

const ORIGIN: &str = "http://localhost:8088";
const CHALLENGE: [u8; 32] = [3; 32];
/// The flag of a verified user in the authenticator data.
const USER_VERIFIED: u8 = 0x04;

fn party(id: &str, origin: &str) -> RelyingParty {
    RelyingParty {
        id: id.into(),
        origins: vec![origin.into()],
    }
}

/// A new passkey's answer to `CHALLENGE`, and the passkey.
fn created() -> Result<(Created, SoftPasskey), Box<dyn Error>> {
    let mut authenticator = SoftPasskey::new(true);
    let options: CreationChallengeResponse = serde_json::from_value(json!({"publicKey": {
        "rp": {"id": "localhost", "name": "Digesta"},
        "user": {"id": URL_SAFE_NO_PAD.encode([7_u8; 16]), "name": "alice", "displayName": "Alice"},
        "challenge": URL_SAFE_NO_PAD.encode(CHALLENGE),
        "pubKeyCredParams": [{"type": "public-key", "alg": -7}],
        "timeout": 300_000,
        "attestation": "none",
        "authenticatorSelection": {"userVerification": "required", "requireResidentKey": false},
    }}))?;
    let answer = authenticator
        .do_registration(url::Url::parse(ORIGIN)?, options)
        .map_err(|error| format!("create: {error:?}"))?;
    let created = Created {
        attestation_object: answer.response.attestation_object.to_vec(),
        client_data_json: answer.response.client_data_json.to_vec(),
    };
    Ok((created, authenticator))
}

#[test]
fn a_new_passkey_is_taken_only_for_its_challenge_page_and_party() -> Outcome {
    let (created, _) = created()?;
    let registration = passkeys::registration(&created, &CHALLENGE, &party("localhost", ORIGIN))
        .map_err(|error| format!("{error}"))?;
    assert!(!registration.credential_id.is_empty());
    for (challenge, party) in [
        ([0; 32], party("localhost", ORIGIN)),
        (CHALLENGE, party("localhost", "http://localhost:9999")),
        (CHALLENGE, party("example.com", ORIGIN)),
    ] {
        assert!(passkeys::registration(&created, &challenge, &party).is_err());
    }
    Ok(())
}

#[test]
fn a_login_is_taken_only_for_its_challenge_page_and_party_with_the_user_verified() -> Outcome {
    let (created, mut authenticator) = created()?;
    let registration = passkeys::registration(&created, &CHALLENGE, &party("localhost", ORIGIN))
        .map_err(|error| format!("{error}"))?;
    let login = [5; 32];
    let options: RequestChallengeResponse = serde_json::from_value(json!({"publicKey": {
        "challenge": URL_SAFE_NO_PAD.encode(login),
        "timeout": 300_000,
        "rpId": "localhost",
        "allowCredentials": [{"type": "public-key", "id": URL_SAFE_NO_PAD.encode(&registration.credential_id)}],
        "userVerification": "required",
    }}))?;
    let answer = authenticator
        .do_authentication(url::Url::parse(ORIGIN)?, options)
        .map_err(|error| format!("get: {error:?}"))?;
    let asserted = Asserted {
        authenticator_data: answer.response.authenticator_data.to_vec(),
        client_data_json: answer.response.client_data_json.to_vec(),
        signature: answer.response.signature.to_vec(),
    };
    assert!(passkeys::assertion(&asserted, &login, &party("localhost", ORIGIN)).is_ok());
    for (challenge, party) in [
        (CHALLENGE, party("localhost", ORIGIN)),
        (login, party("localhost", "http://localhost:9999")),
        (login, party("example.com", ORIGIN)),
    ] {
        assert!(passkeys::assertion(&asserted, &challenge, &party).is_err());
    }
    // The chain does not check that the user was verified: the API does.
    let mut unverified = asserted;
    let flags = unverified
        .authenticator_data
        .get_mut(32)
        .ok_or("no flags")?;
    *flags &= !USER_VERIFIED;
    assert!(passkeys::assertion(&unverified, &login, &party("localhost", ORIGIN)).is_err());
    Ok(())
}
