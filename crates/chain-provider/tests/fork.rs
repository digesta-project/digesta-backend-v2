//! The provider's interface on a fork of Kreivo. Needs a snapshot:
//! `KREIVO_FORK_SNAPSHOT=<path> cargo test -p chain-provider --features fork --release -- --include-ignored`.
#![cfg(feature = "fork")]

use std::error::Error;
use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chain_provider::passkeys::{self, Asserted, Created, RelyingParty};
use chain_provider::transport::ProviderApi;
use chain_provider::{Config, Provider, passkey_device};
use kreivo::Key;
use protocol::provider_core::{MetadataCommitmentV1, RegisterWorkerCoreRequest};
use protocol::{
    AccountId32, CalendarDefinition, ExecutionOutcome, Minutes, OperationId, OperationReceipt,
    PayloadHash, PreparedCall, ProviderCommand, Qualifications, Sr25519Signature, UnixSeconds,
    UnsignedContractCallV1,
};
use serde_json::json;
use webauthn_authenticator_rs::{WebauthnAuthenticator, softpasskey::SoftPasskey};
use webauthn_rs_proto::{CreationChallengeResponse, RequestChallengeResponse};
use zeroize::Zeroizing;

type Outcome<T = ()> = Result<T, Box<dyn Error>>;

const CONTRACTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../bundles");
const OPERATOR: &str = "operator@digesta";

fn key(seed: u8) -> Outcome<Key> {
    Ok(Key::from_seed(&Zeroizing::new([seed; 32]))?)
}

fn data_dir(name: &str) -> Outcome<PathBuf> {
    let directory =
        std::env::temp_dir().join(format!("chain-provider-{name}-{}", std::process::id()));
    if directory.exists() {
        std::fs::remove_dir_all(&directory)?;
    }
    Ok(directory)
}

async fn provider(data_dir: PathBuf) -> Outcome<Provider> {
    provider_in(data_dir, None).await
}

/// A provider from `snapshot` with the bundles of `contracts`.
async fn provider_from(
    data_dir: PathBuf,
    snapshot: PathBuf,
    contracts: &std::path::Path,
) -> Outcome<Result<Provider, chain_provider::Error>> {
    let operator = key(1)?;
    Ok(Provider::open(
        Config {
            snapshot,
            data_dir,
            contracts_dir: contracts.into(),
            mock_funding: true,
            operator_user: OPERATOR.into(),
            community: None,
            track: chain_provider::Track::default(),
            governance: false,
        },
        Some(&operator),
    )
    .await)
}

/// A copy of the bundles whose `name` has one byte of its code changed.
fn altered_bundles(name: &str) -> Outcome<PathBuf> {
    let directory = data_dir(&format!("bundles-{name}"))?;
    std::fs::create_dir_all(&directory)?;
    for bundle in ["dao", "project"] {
        let file = format!("{bundle}.contract");
        std::fs::copy(
            std::path::Path::new(CONTRACTS).join(&file),
            directory.join(&file),
        )?;
    }
    let path = directory.join(format!("{name}.contract"));
    let mut bundle: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    let wasm = bundle["source"]["wasm"].as_str().ok_or("no wasm")?;
    let last = if wasm.ends_with('0') { '1' } else { '0' };
    let altered = format!("{}{last}", &wasm[..wasm.len() - 1]);
    bundle["source"]["wasm"] = altered.into();
    std::fs::write(&path, serde_json::to_vec(&bundle)?)?;
    Ok(directory)
}

/// A provider whose accounts join this community, if there is one.
async fn provider_in(data_dir: PathBuf, community: Option<u16>) -> Outcome<Provider> {
    Ok(Provider::open(
        Config {
            snapshot: std::env::var("KREIVO_FORK_SNAPSHOT")?.into(),
            data_dir,
            contracts_dir: CONTRACTS.into(),
            mock_funding: true,
            operator_user: OPERATOR.into(),
            community,
            track: chain_provider::Track::default(),
            // The community's referenda decide, as they may be configured to.
            governance: community.is_some(),
        },
        Some(&key(1)?),
    )
    .await?)
}

fn registration_request(operation: u8) -> RegisterWorkerCoreRequest {
    RegisterWorkerCoreRequest {
        content: MetadataCommitmentV1 {
            operation_id: OperationId::from_bytes([operation; 16]),
            hash: PayloadHash::from_bytes([9; 32]),
        },
        qualifications: Qualifications {
            role_ids: vec![2],
            skill_ids: vec![1],
        },
        calendar: CalendarDefinition {
            default_weekly_minutes: Minutes::new(600),
            overrides: vec![],
        },
    }
}

async fn command(
    provider: &Provider,
    origin: AccountId32,
    operation: u8,
    command: ProviderCommand,
) -> Outcome<OperationReceipt> {
    let info = provider.info().await?;
    let nonce = provider.nonce(origin).await?.nonce;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let call = UnsignedContractCallV1::new(
        info.provider_instance_id,
        OperationId::from_bytes([operation; 16]),
        origin,
        nonce,
        UnixSeconds::new(now + 300),
        command,
    )?;
    let signed = PreparedCall::new(call)?.with_signature(Sr25519Signature::from_bytes([0; 64]));
    Ok(provider.execute(signed).await?)
}

#[tokio::test]
#[ignore = "needs KREIVO_FORK_SNAPSHOT"]
async fn a_worker_registers_and_the_provider_resumes() -> Outcome {
    let directory = data_dir("register")?;
    let first = provider(directory.clone()).await?;
    let info = first.info().await?;
    assert_eq!(info.root_account, first.operator());

    let device = key(7)?;
    let alice = first.register("alice", &device).await?;
    assert_eq!(first.account("alice").await?, alice);
    // The same username cannot be registered again.
    assert!(first.register("alice", &key(8)?).await.is_err());

    // Without a session nothing is submitted for her.
    let request = |operation| ProviderCommand::RegisterWorkerCore(registration_request(operation));
    assert!(command(&first, alice, 1, request(1)).await.is_err());
    assert!(!first.has_session(alice)?);

    // Another device does not open her session; hers does.
    assert!(device_refused(first.open_session("alice", &key(8)?).await));
    let (account, until) = first.open_session("alice", &device).await?;
    assert_eq!(account, alice);
    assert!(first.has_session(alice)?);
    // A second login reuses the open session.
    assert_eq!(first.open_session("alice", &device).await?.1, until);

    let receipt = command(&first, alice, 1, request(1)).await?;
    assert_eq!(receipt.outcome, ExecutionOutcome::Success);
    assert_eq!(receipt.origin, alice);
    assert_eq!(receipt.first_event_cursor, Some(1));
    // The same operation again returns the same receipt.
    assert_eq!(
        command_replay(&first, &receipt).await?,
        Some(receipt.clone())
    );
    // A second registration is the contract's refusal, kept as a failed receipt.
    let refused = command(&first, alice, 2, request(2)).await?;
    assert_eq!(
        refused.outcome,
        ExecutionOutcome::Failed("worker_exists".into())
    );
    assert_eq!(first.nonce(alice).await?.nonce, 2);
    let events = first.events(0, 10).await?;
    assert_eq!(events.events.len(), 1);
    assert_eq!(events.next_cursor, 1);

    // A new device replaces hers, as a new password does: it opens sessions
    // from then on, and the old one does not.
    let replacement = key(9)?;
    assert!(device_refused(
        first.replace_device("alice", &key(8)?, &replacement).await
    ));
    assert!(first.has_device("alice", device.account()).await?);
    first.replace_device("alice", &device, &replacement).await?;
    assert!(!first.has_device("alice", device.account()).await?);
    assert!(first.has_device("alice", replacement.account()).await?);
    assert!(device_refused(first.open_session("alice", &device).await));
    assert_eq!(first.open_session("alice", &replacement).await?.0, alice);

    // An account has ten sessions on the chain. Each new one ends the one
    // before it, so a dozen in a row, each by a new device, all open.
    let mut current = replacement;
    for seed in 20..32 {
        let next = key(seed)?;
        first.replace_device("alice", &current, &next).await?;
        first.open_session("alice", &next).await?;
        current = next;
    }

    // The reads see her: the snapshot, and the facts behind it.
    let snapshot = first.snapshot().await?;
    assert_eq!(snapshot.info, info);
    assert!(
        snapshot
            .workers
            .iter()
            .any(|worker| worker.account == alice)
    );
    assert!(!snapshot.catalog.roles.is_empty());
    first.task_state().await?;
    drop(first);

    // A saved fork is not resumed with other bundles than it was deployed
    // from, and a refused start leaves it as it was.
    let snapshot: PathBuf = std::env::var("KREIVO_FORK_SNAPSHOT")?.into();
    for (name, refusal) in [
        ("dao", "does not run the Dao bundle's code"),
        ("project", "does not instantiate the Project bundle's code"),
    ] {
        let bundles = altered_bundles(name)?;
        let refused = provider_from(directory.clone(), snapshot.clone(), &bundles)
            .await?
            .err()
            .map(|error| error.to_string());
        assert!(
            refused
                .as_deref()
                .is_some_and(|error| error.contains(refusal)),
            "{refused:?}"
        );
        std::fs::remove_dir_all(bundles)?;
    }

    // The saved fork and state come back; sessions do not.
    let again = provider(directory.clone()).await?;
    assert_eq!(again.info().await?, info);
    assert_eq!(again.receipt(receipt.operation_id).await?, Some(receipt));
    assert_eq!(again.nonce(alice).await?.nonce, 2);
    assert!(!again.has_session(alice)?);
    std::fs::remove_dir_all(directory)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs KREIVO_FORK_SNAPSHOT"]
async fn a_snapshot_of_another_chain_is_refused() -> Outcome {
    // The same snapshot, with one byte of the genesis hash in its header
    // changed.
    let mut bytes = std::fs::read(std::env::var("KREIVO_FORK_SNAPSHOT")?)?;
    let at = bytes
        .get(..64)
        .and_then(|header| {
            header
                .windows(32)
                .position(|window| window == kreivo::KREIVO_GENESIS)
        })
        .ok_or("the snapshot's header does not hold Kreivo's genesis hash")?;
    let byte = bytes.get_mut(at).ok_or("header")?;
    *byte ^= 1;
    let directory = data_dir("other-chain")?;
    std::fs::create_dir_all(&directory)?;
    let other = directory.join("other.snap");
    std::fs::write(&other, bytes)?;
    let data = directory.join("data");
    let refused = provider_from(data.clone(), other, std::path::Path::new(CONTRACTS))
        .await?
        .err()
        .map(|error| error.to_string());
    assert!(
        refused
            .as_deref()
            .is_some_and(|error| error.contains("the chain is not Kreivo")),
        "{refused:?}"
    );
    // Nothing was written before the refusal.
    assert!(!data.join("onboarding.seed").exists());
    std::fs::remove_dir_all(directory)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs KREIVO_FORK_SNAPSHOT"]
async fn an_unsaved_command_stops_the_provider_and_its_previous_pair_resumes() -> Outcome {
    let directory = data_dir("pair")?;
    let first = provider(directory.clone()).await?;
    let device = key(7)?;
    let alice = first.register("alice", &device).await?;
    first.open_session("alice", &device).await?;
    let request = ProviderCommand::RegisterWorkerCore(registration_request(1));
    let is_worker = |snapshot: protocol::provider_core::CoreSnapshot| {
        snapshot
            .workers
            .iter()
            .any(|worker| worker.account == alice)
    };

    let forks = |directory: &std::path::Path| -> Outcome<Vec<String>> {
        let mut names: Vec<String> = std::fs::read_dir(directory)?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with("fork"))
            .collect();
        names.sort();
        Ok(names)
    };

    // The state cannot be written: the command's fork is saved to a new
    // file, its state is not. The provider stops: the fork in memory holds
    // a command that is not saved, and nothing more is read or written.
    let blocked = directory.join("state.partial");
    std::fs::create_dir(&blocked)?;
    assert!(command(&first, alice, 1, request.clone()).await.is_err());
    assert_eq!(
        forks(&directory)?.len(),
        2,
        "the new fork file was not written"
    );
    assert!(first.stopped());
    let operation = OperationId::from_bytes([1; 16]);
    assert!(first.receipt(operation).await.is_err());
    assert!(first.snapshot().await.is_err());
    assert!(first.account("alice").await.is_err());
    assert!(command(&first, alice, 1, request.clone()).await.is_err());
    assert!(first.tick().await.is_err());
    drop(first);
    std::fs::remove_dir(&blocked)?;

    // After a stop the previous pair comes back, without the command,
    // which then runs once.
    let again = provider(directory.clone()).await?;
    assert_eq!(again.receipt(operation).await?, None);
    assert_eq!(again.nonce(alice).await?.nonce, 0);
    assert!(!is_worker(again.snapshot().await?));
    again.open_session("alice", &device).await?;
    for stale in ["fork-999.snap", "fork-1000.snap.partial"] {
        std::fs::write(directory.join(stale), b"stale")?;
    }
    let receipt = command(&again, alice, 1, request).await?;
    assert_eq!(receipt.outcome, ExecutionOutcome::Success);
    assert!(is_worker(again.snapshot().await?));
    drop(again);

    // One fork file stays: the one the state names.
    let left = forks(&directory)?;
    assert_eq!(left.len(), 1, "{left:?}");

    // A data directory saved as `fork.snap`, with a state that names no
    // fork, resumes, and its next save moves to a counted file.
    std::fs::rename(directory.join(&left[0]), directory.join("fork.snap"))?;
    let state_path = directory.join("state.json");
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path)?)?;
    state.as_object_mut().ok_or("state")?.remove("fork");
    std::fs::write(&state_path, serde_json::to_vec(&state)?)?;
    let legacy = provider(directory.clone()).await?;
    assert!(is_worker(legacy.snapshot().await?));
    drop(legacy);
    let left = forks(&directory)?;
    assert!(left.len() == 1 && left[0] != "fork.snap", "{left:?}");

    // A state whose fork file is gone is refused, not taken for a first start.
    std::fs::remove_file(directory.join(&left[0]))?;
    let refused = provider(directory.clone())
        .await
        .err()
        .map(|error| error.to_string());
    assert!(
        refused
            .as_deref()
            .is_some_and(|error| error.contains("names a fork file that is not there")),
        "{refused:?}"
    );
    std::fs::remove_dir_all(directory)?;
    Ok(())
}

/// Whether the chain refused the device.
fn device_refused<T>(result: Result<T, chain_provider::Error>) -> bool {
    matches!(result, Err(chain_provider::Error::Provider(error)) if error.code() == "invalid_credentials")
}

async fn command_replay(
    provider: &Provider,
    receipt: &OperationReceipt,
) -> Outcome<Option<OperationReceipt>> {
    Ok(provider.receipt(receipt.operation_id).await?)
}

#[tokio::test]
#[ignore = "needs KREIVO_FORK_SNAPSHOT"]
async fn a_passkey_is_added_opens_sessions_and_is_removed() -> Outcome {
    let directory = data_dir("passkey")?;
    let provider = provider(directory.clone()).await?;
    let password = key(7)?;
    let alice = provider.register("alice", &password).await?;
    let party = RelyingParty {
        id: "localhost".into(),
        origins: vec!["http://localhost:8088".into()],
    };
    let origin = url::Url::parse("http://localhost:8088")?;
    let mut authenticator = WebauthnAuthenticator::new(SoftPasskey::new(true));

    // The passkey is created with the chain's challenge, and the password's
    // device adds it to the account.
    let enrollment = provider.passkey_enrollment("alice").await?;
    let options: CreationChallengeResponse = serde_json::from_value(json!({"publicKey": {
        "rp": {"id": "localhost", "name": "Digesta"},
        "user": {"id": URL_SAFE_NO_PAD.encode([7_u8; 16]), "name": "alice", "displayName": "Alice"},
        "challenge": URL_SAFE_NO_PAD.encode(enrollment.challenge),
        "pubKeyCredParams": [{"type": "public-key", "alg": -7}],
        "timeout": 300_000,
        "attestation": "none",
        "authenticatorSelection": {"userVerification": "required", "requireResidentKey": false},
    }}))?;
    let created = authenticator
        .do_registration(origin.clone(), options)
        .map_err(|error| format!("create: {error:?}"))?;
    let created = Created {
        attestation_object: created.response.attestation_object.to_vec(),
        client_data_json: created.response.client_data_json.to_vec(),
    };
    // An answer to another challenge, or made on another page, is not taken.
    assert!(passkeys::registration(&created, &[0; 32], &party).is_err());
    let elsewhere = RelyingParty {
        id: "localhost".into(),
        origins: vec!["http://localhost:9999".into()],
    };
    assert!(passkeys::registration(&created, &enrollment.challenge, &elsewhere).is_err());
    let registration = passkeys::registration(&created, &enrollment.challenge, &party)
        .map_err(|error| format!("checking the new passkey: {error}"))?;
    let credential_id = registration.credential_id.clone();
    let device = provider
        .add_passkey(&password, enrollment, registration)
        .await
        .map_err(|error| format!("adding the passkey: {error}"))?;
    assert_eq!(device, passkey_device(&credential_id));

    // The passkey answers the challenge of a login, and its session signs.
    let login = provider.passkey_login("alice", device).await?;
    let challenge = login.challenge();
    let request = |challenge: [u8; 32]| -> Outcome<RequestChallengeResponse> {
        Ok(serde_json::from_value(json!({"publicKey": {
            "challenge": URL_SAFE_NO_PAD.encode(challenge),
            "timeout": 300_000,
            "rpId": "localhost",
            "allowCredentials": [{"type": "public-key", "id": URL_SAFE_NO_PAD.encode(&credential_id)}],
            "userVerification": "required",
        }}))?)
    };
    let asserted = authenticator
        .do_authentication(origin.clone(), request(challenge)?)
        .map_err(|error| format!("get: {error:?}"))?;
    let asserted = Asserted {
        authenticator_data: asserted.response.authenticator_data.to_vec(),
        client_data_json: asserted.response.client_data_json.to_vec(),
        signature: asserted.response.signature.to_vec(),
    };
    let assertion = passkeys::assertion(&asserted, &challenge, &party)
        .map_err(|error| format!("checking the passkey's answer: {error}"))?;
    let (account, _) = provider
        .open_passkey_session(login, assertion)
        .await
        .map_err(|error| format!("opening the passkey's session: {error}"))?;
    assert_eq!(account, alice);
    let receipt = command(
        &provider,
        alice,
        1,
        ProviderCommand::RegisterWorkerCore(registration_request(1)),
    )
    .await?;
    assert_eq!(receipt.outcome, ExecutionOutcome::Success);

    // A second passkey. A login asked of it may be answered by the first,
    // once it is bound to the passkey that answered.
    let mut other = WebauthnAuthenticator::new(SoftPasskey::new(true));
    let enrollment = provider.passkey_enrollment("alice").await?;
    let options: CreationChallengeResponse = serde_json::from_value(json!({"publicKey": {
        "rp": {"id": "localhost", "name": "Digesta"},
        "user": {"id": URL_SAFE_NO_PAD.encode([7_u8; 16]), "name": "alice", "displayName": "Alice"},
        "challenge": URL_SAFE_NO_PAD.encode(enrollment.challenge),
        "pubKeyCredParams": [{"type": "public-key", "alg": -7}],
        "timeout": 300_000,
        "attestation": "none",
        "authenticatorSelection": {"userVerification": "required", "requireResidentKey": false},
    }}))?;
    let created = other
        .do_registration(origin.clone(), options)
        .map_err(|error| format!("create: {error:?}"))?;
    let created = Created {
        attestation_object: created.response.attestation_object.to_vec(),
        client_data_json: created.response.client_data_json.to_vec(),
    };
    let registration = passkeys::registration(&created, &enrollment.challenge, &party)?;
    let second = provider
        .add_passkey(&password, enrollment, registration)
        .await
        .map_err(|error| format!("adding the second passkey: {error}"))?;
    assert_ne!(second, device);
    let mut answer_with_the_first = |login: &chain_provider::PasskeyLogin| -> Outcome<_> {
        let challenge = login.challenge();
        let asserted = authenticator
            .do_authentication(origin.clone(), request(challenge)?)
            .map_err(|error| format!("get: {error:?}"))?;
        let asserted = Asserted {
            authenticator_data: asserted.response.authenticator_data.to_vec(),
            client_data_json: asserted.response.client_data_json.to_vec(),
            signature: asserted.response.signature.to_vec(),
        };
        Ok(passkeys::assertion(&asserted, &challenge, &party)?)
    };
    let login = provider.passkey_login("alice", second).await?;
    let assertion = answer_with_the_first(&login)?;
    assert!(
        provider
            .open_passkey_session(login, assertion)
            .await
            .is_err(),
        "the chain took the first passkey's answer as the second's"
    );
    let login = provider.passkey_login("alice", second).await?;
    let assertion = answer_with_the_first(&login)?;
    let (account, _) = provider
        .open_passkey_session(login.with_device(device), assertion)
        .await
        .map_err(|error| format!("opening the first passkey's session: {error}"))?;
    assert_eq!(account, alice);
    // Its session signs: the command runs, whatever the contract answers.
    command(
        &provider,
        alice,
        2,
        ProviderCommand::RegisterWorkerCore(registration_request(2)),
    )
    .await?;

    // Removed by the password's device, it opens nothing more.
    provider.remove_device("alice", &password, device).await?;
    let login = provider.passkey_login("alice", device).await?;
    let challenge = login.challenge();
    let asserted = authenticator
        .do_authentication(origin, request(challenge)?)
        .map_err(|error| format!("get: {error:?}"))?;
    let asserted = Asserted {
        authenticator_data: asserted.response.authenticator_data.to_vec(),
        client_data_json: asserted.response.client_data_json.to_vec(),
        signature: asserted.response.signature.to_vec(),
    };
    let assertion = passkeys::assertion(&asserted, &challenge, &party)?;
    assert!(
        provider
            .open_passkey_session(login, assertion)
            .await
            .is_err()
    );
    std::fs::remove_dir_all(directory)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs KREIVO_FORK_SNAPSHOT"]
async fn in_a_community_the_pool_pays_the_fees() -> Outcome {
    let calendar = || {
        ProviderCommand::SetCalendar(CalendarDefinition {
            default_weekly_minutes: Minutes::new(600),
            overrides: vec![],
        })
    };
    // What a command that stores nothing new costs its account, with and
    // without a community whose subscription pays.
    let mut costs = Vec::new();
    for community in [Some(4242), None] {
        let directory = data_dir(if community.is_some() { "pool" } else { "fees" })?;
        let provider = provider_in(directory.clone(), community).await?;
        let device = key(7)?;
        let alice = provider.register("alice", &device).await?;
        provider.open_session("alice", &device).await?;
        let registered = command(
            &provider,
            alice,
            1,
            ProviderCommand::RegisterWorkerCore(registration_request(1)),
        )
        .await?;
        assert_eq!(registered.outcome, ExecutionOutcome::Success);
        // The community's account decides disputes once it is governance.
        let decider = provider.dispute_resolver().await?;
        if let Some(id) = community {
            // The communities pallet's ID, then the community's.
            assert_eq!(
                &decider.as_bytes()[..12],
                b"modlkv/cmtys",
                "not a community's account"
            );
            assert_eq!(
                decider.as_bytes()[12..14],
                id.to_le_bytes(),
                "another community decides"
            );
        } else {
            assert_eq!(decider, provider.operator());
        }
        let before = provider.balance(alice).await?;
        let set = command(&provider, alice, 2, calendar()).await?;
        assert_eq!(set.outcome, ExecutionOutcome::Success);
        costs.push(before - provider.balance(alice).await?);
        // The community is set up at the first start only: a saved fork is
        // not resumed with another, or with none.
        drop(provider);
        let other = community.map_or(Some(4242), |_| None);
        let refused = provider_in(directory.clone(), other).await.err();
        assert!(
            refused
                .as_ref()
                .is_some_and(|error| error.to_string().contains("another community")),
            "{:?}",
            refused.map(|error| error.to_string())
        );
        std::fs::remove_dir_all(directory)?;
    }
    assert_eq!(costs[0], 0, "a member paid a fee");
    assert!(costs[1] > 0, "an account outside a community paid nothing");
    Ok(())
}
