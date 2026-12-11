//! pallet-pass accounts, devices and sessions.
//!
//! A device signs in a browser, so both ceremonies take two requests: the
//! first returns what to sign, the second submits the signature for the
//! chain to verify. The caller keeps the [`Enrollment`] or [`SessionRequest`]
//! in between, on the server, bound to whoever started it.

use blake2::{Blake2b, Digest, digest::consts::U32};
use pass::key::SignatureType;
use pass::webauthn::{AssertionResponse, AttestationResponse};
use pass::workflow::{ChallengeRequest, DeviceAttestation};
use pass::{Account, DeviceFilter, DeviceId, HashedUserId, PassIdentity, Pending};
use protocol::AccountId32;
use sube::{DynValue, Mortality, PreparedCall, TransactionOptions};

use crate::{Error, Key, Receipt, Result, worker::State};

/// The attestation and credential variant of key devices.
const SUBSTRATE_KEY: &str = pass::key::VARIANT;
/// The attestation and credential variant of passkeys.
const WEBAUTHN: &str = pass::webauthn::VARIANT;
/// How many blocks a request waiting for its device stays valid: inside the
/// 900 blocks Kreivo accepts a challenge for.
const REQUEST_BLOCKS: u64 = 512;
/// The only call a session key may make.
const SESSION_CALL: &str = "Contracts/call";
/// What a session key may call: contracts, and the community governance a
/// member takes part in (submitting a referendum, starting its vote, voting).
const SESSION_CALLS: [&str; 4] = [
    SESSION_CALL,
    "CommunityReferenda/submit",
    "CommunityReferenda/place_decision_deposit",
    "Communities/vote",
];

/// A pallet-pass user: the hash of their normalized username.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UserId([u8; 32]);

impl UserId {
    /// The user of an already normalized `username`.
    #[must_use]
    pub fn of(username: &str) -> Self {
        Self(Blake2b::<U32>::digest(username.as_bytes()).into())
    }

    /// The user with this hash.
    #[must_use]
    pub const fn from_bytes(hash: [u8; 32]) -> Self {
        Self(hash)
    }

    /// The hash.
    #[must_use]
    pub const fn into_bytes(self) -> [u8; 32] {
        self.0
    }
}

/// A registration waiting for the device's signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Enrollment {
    /// The user registering.
    pub user: UserId,
    /// The pass account the registration creates.
    pub account: AccountId32,
    /// What a key device signs.
    pub message: Vec<u8>,
    /// What a passkey is created with: the challenge of its `create()`.
    pub challenge: [u8; 32],
    /// The block the challenge is bound to; the chain forgets old ones.
    pub block: crate::Block,
}

/// What a passkey answered when it was created, from `WebAuthn`'s `create()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasskeyRegistration {
    /// The credential's ID.
    pub credential_id: Vec<u8>,
    /// The authenticator data, with the attested credential.
    pub authenticator_data: Vec<u8>,
    /// The client data JSON, which carries the challenge and the origin.
    pub client_data: Vec<u8>,
    /// The credential's P-256 public key, DER-encoded.
    pub public_key: Vec<u8>,
}

/// What a passkey answered to a challenge, from `WebAuthn`'s `get()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasskeyAssertion {
    /// The authenticator data.
    pub authenticator_data: Vec<u8>,
    /// The client data JSON, which carries the challenge and the origin.
    pub client_data: Vec<u8>,
    /// The signature over both.
    pub signature: Vec<u8>,
}

/// The device ID of the passkey with this credential ID.
#[must_use]
pub fn passkey_device(credential_id: &[u8]) -> AccountId32 {
    AccountId32::from_bytes(pass::webauthn::device_id(credential_id).0)
}

/// A key device answering an [`Enrollment`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceKey {
    /// The device's sr25519 public key, which becomes its device ID.
    pub public: AccountId32,
    /// Its signature over [`Enrollment::message`].
    pub signature: [u8; 64],
}

/// A session waiting for the device's signature.
#[derive(Clone, Debug)]
pub struct SessionRequest {
    /// The user logging in.
    pub user: UserId,
    /// Their pass account, which the session will act for.
    pub account: AccountId32,
    /// The device asked to authorize it.
    pub device: AccountId32,
    /// The account of the session key.
    pub session: AccountId32,
    /// What a key device signs.
    pub message: Vec<u8>,
    /// What a passkey signs: the challenge of its `get()`.
    pub challenge: [u8; 32],
    /// The transaction the device's answer authorizes.
    pending: Box<Pending>,
}

impl SessionRequest {
    /// The same request, to be answered by `device`, another device of the
    /// same account. What a device signs does not name the device, so the
    /// challenge stays the same; the runtime checks the answer against
    /// `device`'s key.
    #[must_use]
    pub fn with_device(mut self, device: AccountId32) -> Self {
        self.device = device;
        self.pending.identity.device_id = DeviceId(device.into_bytes());
        self
    }
}

fn block_number(number: u64) -> Result<u32> {
    u32::try_from(number).map_err(|_| Error::Decode("block number above u32".into()))
}

impl State {
    fn key_devices(&self) -> Result<()> {
        if self.pass.supports_attestation(SUBSTRATE_KEY)
            && self.pass.supports_credential(SUBSTRATE_KEY)
        {
            Ok(())
        } else {
            Err(Error::Invalid(
                "the runtime does not accept key devices".into(),
            ))
        }
    }

    fn enrollment_request(&self, enrollment: &Enrollment) -> ChallengeRequest {
        ChallengeRequest::enrollment(
            HashedUserId(enrollment.user.0),
            Account(enrollment.account.into_bytes()),
            self.pass.authority_id,
            enrollment.block.number,
            &enrollment.block.hash,
        )
    }

    pub(crate) async fn enrollment(&mut self, user: UserId) -> Result<Enrollment> {
        self.key_devices()?;
        let mut enrollment = Enrollment {
            user,
            account: AccountId32::from_bytes(self.pass.derive_account(HashedUserId(user.0)).0),
            message: Vec::new(),
            challenge: [0; 32],
            block: self.head().await?,
        };
        let request = self.enrollment_request(&enrollment);
        enrollment.message = request.signed_message();
        enrollment.challenge = request.challenge;
        Ok(enrollment)
    }

    pub(crate) async fn register(
        &mut self,
        registrar: &Key,
        enrollment: &Enrollment,
        device: &DeviceKey,
    ) -> Result<Receipt> {
        let call = self.register_call(enrollment, device)?;
        self.submit(&call, &registrar.signer()).await
    }

    fn register_call(&self, enrollment: &Enrollment, device: &DeviceKey) -> Result<PreparedCall> {
        let attestation = self.attestation(enrollment, device)?;
        Ok(pass::workflow::prepare_register(
            self.sube.metadata(),
            &self.pass,
            HashedUserId(enrollment.user.0),
            &attestation,
        )?)
    }

    /// Register the pass account of `enrollment` and give it `funds`, in one
    /// transaction: either both happen or neither.
    pub(crate) async fn register_funded(
        &mut self,
        registrar: &Key,
        enrollment: &Enrollment,
        device: &DeviceKey,
        funds: u128,
    ) -> Result<Receipt> {
        let register = self.register_call(enrollment, device)?;
        let fund = self.transfer_call(enrollment.account, funds)?;
        let call = self.sube.prepare_batch_all(&[register, fund])?;
        self.submit(&call, &registrar.signer()).await
    }

    /// The attestation of the key device that signed `enrollment`.
    fn attestation(
        &self,
        enrollment: &Enrollment,
        device: &DeviceKey,
    ) -> Result<DeviceAttestation> {
        self.key_devices()?;
        let request = self.enrollment_request(enrollment);
        if request.signed_message() != enrollment.message {
            return Err(Error::Invalid("the enrollment is not this chain's".into()));
        }
        Ok(pass::key::attestation(
            &request,
            device.public.as_bytes(),
            SignatureType::Sr25519,
            &device.signature,
        )?)
    }

    /// What a session key may call: [`SESSION_CALLS`].
    pub(crate) fn session_filter(&self) -> Result<DeviceFilter> {
        Ok(DeviceFilter::calls(self.sube.metadata(), SESSION_CALLS)?)
    }

    pub(crate) async fn session_request(
        &mut self,
        user: UserId,
        device: AccountId32,
        session: AccountId32,
    ) -> Result<SessionRequest> {
        let call = pass::session::prepare_add_session_key(
            self.sube.metadata(),
            &self.pass,
            session.into_bytes(),
            &self.session_filter()?,
            None,
        )?;
        self.device_request(SUBSTRATE_KEY, user, device, session, call)
            .await
    }

    /// Like [`State::session_request`], for the passkey `device`. The session
    /// may call contracts only: a passkey added before sessions could vote
    /// may not open a wider one, and the chain refuses a session wider than
    /// its device.
    pub(crate) async fn passkey_session_request(
        &mut self,
        user: UserId,
        device: AccountId32,
        session: AccountId32,
    ) -> Result<SessionRequest> {
        let call = pass::session::prepare_add_session_key(
            self.sube.metadata(),
            &self.pass,
            session.into_bytes(),
            &DeviceFilter::calls(self.sube.metadata(), [SESSION_CALL])?,
            None,
        )?;
        self.device_request(WEBAUTHN, user, device, session, call)
            .await
    }

    /// Start adding a passkey to the account of `enrollment`, which carried
    /// the challenge the passkey was created with: what the admin device
    /// `admin` must sign. The passkey may call contracts and open sessions,
    /// and nothing else.
    pub(crate) async fn passkey_addition_request(
        &mut self,
        admin: AccountId32,
        enrollment: &Enrollment,
        passkey: &PasskeyRegistration,
    ) -> Result<SessionRequest> {
        if !self.pass.supports_attestation(WEBAUTHN) {
            return Err(Error::Invalid(
                "the runtime does not accept passkeys".into(),
            ));
        }
        let request = self.enrollment_request(enrollment);
        if request.challenge != enrollment.challenge {
            return Err(Error::Invalid("the enrollment is not this chain's".into()));
        }
        let attestation = pass::webauthn::attestation(
            &request,
            AttestationResponse {
                credential_id: passkey.credential_id.clone(),
                authenticator_data: passkey.authenticator_data.clone(),
                client_data: passkey.client_data.clone(),
                public_key: passkey.public_key.clone(),
            },
        );
        let device = AccountId32::from_bytes(attestation.device_id.0);
        let open_session = format!("{}/{}", self.pass.pallet, self.pass.add_session_key.name);
        let filter = DeviceFilter::calls(
            self.sube.metadata(),
            SESSION_CALLS.into_iter().chain([open_session.as_str()]),
        )?;
        let add = pass::workflow::prepare_add_device(
            self.sube.metadata(),
            &self.pass,
            &attestation,
            &filter,
            false,
        )?;
        self.device_request(SUBSTRATE_KEY, enrollment.user, admin, device, add)
            .await
    }

    /// Start removing `device` from `user`'s account: what the admin device
    /// `admin` must sign.
    pub(crate) async fn removal_request(
        &mut self,
        user: UserId,
        admin: AccountId32,
        device: AccountId32,
    ) -> Result<SessionRequest> {
        let remove = pass::workflow::prepare_remove_device(
            self.sube.metadata(),
            &self.pass,
            DeviceId(device.into_bytes()),
        )?;
        self.device_request(SUBSTRATE_KEY, user, admin, device, remove)
            .await
    }

    /// Start replacing `old` with the device that signed `enrollment`: one
    /// batch adds the new device as an admin device and removes the old one,
    /// in that order, since an account keeps an admin device at all times.
    pub(crate) async fn replacement_request(
        &mut self,
        old: AccountId32,
        enrollment: &Enrollment,
        new: &DeviceKey,
    ) -> Result<SessionRequest> {
        let attestation = self.attestation(enrollment, new)?;
        let batch = pass::workflow::prepare_replace_device(
            self.sube.metadata(),
            &self.pass,
            &attestation,
            &DeviceFilter::Admin,
            true,
            DeviceId(old.into_bytes()),
        )?;
        self.device_request(SUBSTRATE_KEY, enrollment.user, old, new.public, batch)
            .await
    }

    /// Prepare `call` as `user`'s pass account up to the point where
    /// `device` is asked to sign it.
    async fn device_request(
        &mut self,
        kind: &'static str,
        user: UserId,
        device: AccountId32,
        session: AccountId32,
        call: PreparedCall,
    ) -> Result<SessionRequest> {
        if !self.pass.supports_credential(kind) {
            return Err(Error::Invalid(format!(
                "the runtime does not accept {kind} devices"
            )));
        }
        let account = self.pass.derive_account(HashedUserId(user.0));
        let metadata = self.sube.metadata_rc();
        // A device may answer minutes later, and a fork builds a block with
        // every transaction: the request stays valid for many blocks.
        let options = TransactionOptions {
            mortality: Mortality::Mortal {
                period: REQUEST_BLOCKS,
            },
            ..TransactionOptions::default()
        };
        let context =
            sube::extrinsic::build_context(self.sube.backend(), &metadata, &options, &account.0)
                .await?;
        let identity = PassIdentity {
            account,
            device_id: DeviceId(device.into_bytes()),
            user_id: HashedUserId(user.0),
            authority_id: self.pass.authority_id,
            context: block_number(context.checkpoint_number)?,
            block_hash: context.checkpoint_hash,
        };
        let pending = Pending::new(identity, call, context, Vec::new(), &metadata)?;
        Ok(SessionRequest {
            user,
            account: AccountId32::from_bytes(account.0),
            device,
            session,
            message: pending.request.signed_message(),
            challenge: pending.request.challenge,
            pending: Box::new(pending),
        })
    }

    pub(crate) async fn open_session(
        &mut self,
        request: &SessionRequest,
        signature: [u8; 64],
    ) -> Result<Receipt> {
        let credential =
            pass::key::credential(&request.pending.request, SignatureType::Sr25519, &signature)?;
        self.submit_authorized(request, credential).await
    }

    pub(crate) async fn open_passkey_session(
        &mut self,
        request: &SessionRequest,
        assertion: &PasskeyAssertion,
    ) -> Result<Receipt> {
        let credential = pass::webauthn::credential(
            &request.pending.request,
            AssertionResponse::new(
                assertion.authenticator_data.clone(),
                assertion.client_data.clone(),
                assertion.signature.clone(),
            ),
        );
        self.submit_authorized(request, credential).await
    }

    /// Submit the transaction of `request` with the device's answer.
    async fn submit_authorized(
        &mut self,
        request: &SessionRequest,
        credential: DynValue,
    ) -> Result<Receipt> {
        let extrinsic = request.pending.finish(credential, self.sube.metadata())?;
        self.submit_built(&extrinsic).await
    }
}

#[cfg(test)]
mod tests {
    use super::UserId;

    #[test]
    fn a_user_is_the_blake2b_256_of_the_username() {
        // The reference value from Python's hashlib.blake2b(b"abc", digest_size=32).
        assert_eq!(
            UserId::of("abc").0,
            [
                0xbd, 0xdd, 0x81, 0x3c, 0x63, 0x42, 0x39, 0x72, 0x31, 0x71, 0xef, 0x3f, 0xee, 0x98,
                0x57, 0x9b, 0x94, 0x96, 0x4e, 0x3b, 0xb1, 0xcb, 0x3e, 0x42, 0x72, 0x62, 0xc8, 0xc0,
                0x68, 0xd5, 0x23, 0x19
            ]
        );
    }
}
