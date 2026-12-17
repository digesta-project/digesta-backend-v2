//! The chain the contracts run on: a fork of Kreivo in this process.
use axum::http::StatusCode;
use chain_provider::{Enrollment, Error, Key, PasskeyAssertion, PasskeyLogin, PasskeyRegistration};
use protocol::provider_core::{
    CoreDisputeView, CoreSnapshot, SkillRequestCore, TaskAllocation, TaskState,
};
use protocol::{
    AccountId32 as Account, AccountNonce, BalanceView, EntityId, OperationId, OperationReceipt,
    ProviderEvents, ProviderInfo, SignedContractCallV1, UnixSeconds, WalletId,
};

/// What the chain answered instead of a value: the status of its private
/// interface and the code of the refusal, if it names one.
#[derive(Debug)]
pub(crate) struct Refused {
    pub(crate) status: StatusCode,
    pub(crate) code: Option<String>,
}

#[cfg(test)]
impl Refused {
    /// An answer that could not be read.
    pub(crate) fn unreadable() -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            code: None,
        }
    }
}

impl From<chain_provider::transport::Error> for Refused {
    fn from(error: chain_provider::transport::Error) -> Self {
        Self {
            status: error.status(),
            code: Some(error.code().into()),
        }
    }
}

/// Not found stays not found; any other refusal is the chain's failure.
impl From<Refused> for crate::state::Error {
    fn from(refused: Refused) -> Self {
        if refused.status == StatusCode::NOT_FOUND {
            return Self::NotFound;
        }
        if refused.code.as_deref() == Some("payment_asset_unusable") {
            return Self::PaymentAssetUnusable;
        }
        tracing::warn!(status = %refused.status, code = refused.code.as_deref().unwrap_or("unknown"),
            "the chain answered with a failure");
        Self::Dependency
    }
}

/// The chain, as the API uses it. Tests put a fake in its place.
#[derive(Clone)]
pub(crate) enum Chain {
    Kreivo(chain_provider::Provider),
    #[cfg(test)]
    Fake(std::sync::Arc<crate::tests::FakeChain>),
}

impl Chain {
    /// Whether a fork was saved at `config`'s data directory.
    pub(crate) fn saved(config: &crate::state::ChainConfig) -> bool {
        #[cfg(test)]
        if let Some(fake) = &config.fake {
            return fake.saved();
        }
        chain_provider::Provider::saved(&config.data_dir)
    }

    /// Start the chain, with the operator's device on a new fork.
    pub(crate) async fn open(
        config: chain_provider::Config,
        chain: &crate::state::ChainConfig,
        operator_device: Option<&Key>,
    ) -> Result<Self, Error> {
        #[cfg(test)]
        if let Some(fake) = &chain.fake {
            fake.open(&config.operator_user, operator_device)?;
            return Ok(Self::Fake(fake.clone()));
        }
        let _ = chain;
        chain_provider::Provider::open(config, operator_device)
            .await
            .map(Self::Kreivo)
    }

    pub(crate) async fn register(&self, username: &str, device: &Key) -> Result<Account, Error> {
        match self {
            Self::Kreivo(chain) => chain.register(username, device).await,
            #[cfg(test)]
            Self::Fake(fake) => fake.register(username, device),
        }
    }

    pub(crate) async fn open_session(
        &self,
        username: &str,
        device: &Key,
    ) -> Result<(Account, UnixSeconds), Error> {
        match self {
            Self::Kreivo(chain) => chain.open_session(username, device).await,
            #[cfg(test)]
            Self::Fake(fake) => fake.open_session(username, device),
        }
    }

    pub(crate) async fn has_device(&self, username: &str, device: Account) -> Result<bool, Error> {
        match self {
            Self::Kreivo(chain) => chain.has_device(username, device).await,
            #[cfg(test)]
            Self::Fake(fake) => fake.has_device(username, device),
        }
    }

    pub(crate) async fn replace_device(
        &self,
        username: &str,
        old: &Key,
        new: &Key,
    ) -> Result<(), Error> {
        match self {
            Self::Kreivo(chain) => chain.replace_device(username, old, new).await,
            #[cfg(test)]
            Self::Fake(fake) => fake.replace_device(username, old, new),
        }
    }

    pub(crate) fn session_until(&self, account: Account) -> Option<UnixSeconds> {
        match self {
            Self::Kreivo(chain) => chain.session_until(account),
            #[cfg(test)]
            Self::Fake(fake) => fake.session_until(account),
        }
    }

    pub(crate) fn operator(&self) -> Account {
        match self {
            Self::Kreivo(chain) => chain.operator(),
            #[cfg(test)]
            Self::Fake(_) => crate::tests::FakeChain::operator(),
        }
    }

    pub(crate) fn system_wallet(&self) -> WalletId {
        match self {
            Self::Kreivo(chain) => chain.system_wallet(),
            #[cfg(test)]
            Self::Fake(_) => crate::tests::FakeChain::system_wallet(),
        }
    }

    pub(crate) async fn passkey_enrollment(&self, username: &str) -> Result<Enrollment, Error> {
        match self {
            Self::Kreivo(chain) => chain.passkey_enrollment(username).await,
            #[cfg(test)]
            Self::Fake(_) => Err(crate::tests::FakeChain::no_passkeys()),
        }
    }

    pub(crate) async fn add_passkey(
        &self,
        admin: &Key,
        enrollment: Enrollment,
        passkey: PasskeyRegistration,
    ) -> Result<Account, Error> {
        match self {
            Self::Kreivo(chain) => chain.add_passkey(admin, enrollment, passkey).await,
            #[cfg(test)]
            Self::Fake(_) => Err(crate::tests::FakeChain::no_passkeys()),
        }
    }

    pub(crate) async fn remove_device(
        &self,
        username: &str,
        admin: &Key,
        device: Account,
    ) -> Result<(), Error> {
        match self {
            Self::Kreivo(chain) => chain.remove_device(username, admin, device).await,
            #[cfg(test)]
            Self::Fake(_) => Err(crate::tests::FakeChain::no_passkeys()),
        }
    }

    pub(crate) async fn passkey_login(
        &self,
        username: &str,
        device: Account,
    ) -> Result<PasskeyLogin, Error> {
        match self {
            Self::Kreivo(chain) => chain.passkey_login(username, device).await,
            #[cfg(test)]
            Self::Fake(_) => Err(crate::tests::FakeChain::no_passkeys()),
        }
    }

    pub(crate) async fn open_passkey_session(
        &self,
        login: PasskeyLogin,
        assertion: PasskeyAssertion,
    ) -> Result<(Account, UnixSeconds), Error> {
        match self {
            Self::Kreivo(chain) => chain.open_passkey_session(login, assertion).await,
            #[cfg(test)]
            Self::Fake(_) => Err(crate::tests::FakeChain::no_passkeys()),
        }
    }

    /// Whether the chain stopped after a write it did not save: the process
    /// is to restart, which resumes the chain's last save.
    pub(crate) fn stopped(&self) -> bool {
        match self {
            Self::Kreivo(chain) => chain.stopped(),
            #[cfg(test)]
            Self::Fake(fake) => fake.stopped(),
        }
    }

    /// Look every `every` whether the chain stopped, until `stopping` says
    /// the process stops. A stopped chain ends this with an error, which
    /// stops the process: its restart resumes the chain's last save.
    pub(crate) async fn watch(
        &self,
        every: std::time::Duration,
        mut stopping: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), crate::state::Error> {
        loop {
            if self.stopped() {
                tracing::error!("the chain stopped: exiting to resume its last save");
                return Err(crate::state::Error::Dependency);
            }
            tokio::select! {
                () = tokio::time::sleep(every) => {}
                _ = stopping.changed() => return Ok(()),
            }
        }
    }

    /// Move the fork's clock to the wall clock.
    pub(crate) async fn tick(&self) -> Result<(), Error> {
        match self {
            Self::Kreivo(chain) => chain.tick().await,
            #[cfg(test)]
            Self::Fake(_) => Ok(()),
        }
    }

    /// The provider's generation and root account.
    pub(crate) async fn info(&self) -> Result<ProviderInfo, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().info().await?),
            #[cfg(test)]
            Self::Fake(_) => self.fake("/internal/info").await,
        }
    }

    /// The next nonce of `account`.
    pub(crate) async fn nonce(&self, account: Account) -> Result<AccountNonce, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().nonce(account).await?),
            #[cfg(test)]
            Self::Fake(_) => {
                self.fake(&format!("/internal/accounts/{account}/nonce"))
                    .await
            }
        }
    }

    /// The contracts' state.
    pub(crate) async fn snapshot(&self) -> Result<CoreSnapshot, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().snapshot().await?),
            #[cfg(test)]
            Self::Fake(_) => self.fake("/internal/snapshot").await,
        }
    }

    /// The task graph.
    pub(crate) async fn task_state(&self) -> Result<TaskState, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().task_state().await?),
            #[cfg(test)]
            Self::Fake(_) => self.fake("/internal/task-state").await,
        }
    }

    /// The receipt of an operation the chain ran, if it ran it.
    pub(crate) async fn receipt(
        &self,
        operation: OperationId,
    ) -> Result<Option<OperationReceipt>, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().receipt(operation).await?),
            #[cfg(test)]
            Self::Fake(_) => found(self.fake(&format!("/internal/receipts/{operation}")).await),
        }
    }

    /// The task an operation created, if it created one.
    pub(crate) async fn task_allocation(
        &self,
        operation: OperationId,
    ) -> Result<Option<TaskAllocation>, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().task_allocation(operation).await?),
            #[cfg(test)]
            Self::Fake(_) => found(
                self.fake(&format!("/internal/task-allocations/{operation}"))
                    .await,
            ),
        }
    }

    /// Up to 100 events after the cursor `after`.
    pub(crate) async fn events(&self, after: u64) -> Result<ProviderEvents, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().events(after, 100).await?),
            #[cfg(test)]
            Self::Fake(_) => {
                self.fake(&format!("/internal/events?after={after}&limit=100"))
                    .await
            }
        }
    }

    /// The skill requests `account` may see.
    pub(crate) async fn skill_requests(
        &self,
        account: Account,
    ) -> Result<Vec<SkillRequestCore>, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().skill_requests(account).await?),
            #[cfg(test)]
            Self::Fake(_) => {
                self.fake(&format!(
                    "/internal/catalog/skill-requests?account={account}"
                ))
                .await
            }
        }
    }

    /// A dispute.
    pub(crate) async fn dispute(&self, id: EntityId) -> Result<CoreDisputeView, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().dispute(id).await?),
            #[cfg(test)]
            Self::Fake(_) => self.fake(&format!("/internal/disputes/{id}")).await,
        }
    }

    /// The disputes `listing` selects.
    pub(crate) async fn disputes(
        &self,
        listing: chain_provider::DisputeListing,
    ) -> Result<Vec<protocol::Dispute>, Error> {
        match self {
            Self::Kreivo(chain) => chain.disputes(listing).await,
            #[cfg(test)]
            // The fake chain lists no disputes.
            Self::Fake(_) => {
                let _ = listing;
                Ok(Vec::new())
            }
        }
    }

    /// Deliver `amount` of `payment`'s asset to `to` for the payment
    /// `reference`, once: a repeat delivers nothing.
    pub(crate) async fn deliver_payment(
        &self,
        reference: EntityId,
        payment: protocol::PaymentAsset,
        to: Account,
        amount: u128,
    ) -> Result<bool, Error> {
        match self {
            Self::Kreivo(chain) => chain.deliver_payment(reference, payment, to, amount).await,
            #[cfg(test)]
            Self::Fake(fake) => Ok(fake.deliver_payment(reference, to, amount)),
        }
    }

    /// What `account` may spend of the payment asset.
    pub(crate) async fn balance(&self, account: Account) -> Result<BalanceView, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().balance(account).await?),
            #[cfg(test)]
            Self::Fake(_) => {
                self.fake(&format!("/internal/balance?account={account}"))
                    .await
            }
        }
    }

    /// Run a signed call and return its receipt.
    pub(crate) async fn call(
        &self,
        call: &SignedContractCallV1,
    ) -> Result<OperationReceipt, Refused> {
        match self {
            Self::Kreivo(chain) => Ok(chain.requests().call(call.clone()).await?),
            #[cfg(test)]
            Self::Fake(_) => {
                let body = serde_json::to_vec(call).map_err(|_| Refused::unreadable())?;
                self.send(
                    axum::http::Method::POST,
                    "/internal/contracts/call",
                    Some(body),
                )
                .await
                .map_err(|_| Refused::unreadable())?
                .answer()
            }
        }
    }

    /// Ask the fake's routes.
    #[cfg(test)]
    async fn fake<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, Refused> {
        self.send(axum::http::Method::GET, path, None)
            .await
            .map_err(|_| Refused::unreadable())?
            .answer()
    }

    /// Ask the chain's routes, in this process.
    pub(crate) async fn send(
        &self,
        method: axum::http::Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<crate::state::InternalResponse, crate::state::Error> {
        use crate::state::Error;
        use tower::ServiceExt;
        let router = self.router().map_err(|_| Error::Dependency)?;
        let request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body.unwrap_or_default()))
            .map_err(|_| Error::Internal)?;
        let response = router
            .oneshot(request)
            .await
            .map_err(|_| Error::Dependency)?;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), crate::state::RESPONSE_LIMIT)
            .await
            .map_err(|_| Error::Dependency)?
            .to_vec();
        Ok(crate::state::InternalResponse { status, body })
    }

    /// The wallet routes the chain answers; a fake's also answer the
    /// provider's requests.
    #[cfg_attr(
        not(test),
        expect(
            clippy::unnecessary_wraps,
            reason = "only a test's fake can be stopped"
        )
    )]
    pub(crate) fn router(&self) -> Result<axum::Router, Error> {
        match self {
            Self::Kreivo(chain) => Ok(chain.router()),
            #[cfg(test)]
            Self::Fake(fake) => fake.router(),
        }
    }
}

/// A route's 404 is a value that does not exist.
#[cfg(test)]
fn found<T>(answer: Result<T, Refused>) -> Result<Option<T>, Refused> {
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(refused) if refused.status == StatusCode::NOT_FOUND => Ok(None),
        Err(refused) => Err(refused),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Error;

    #[test]
    fn a_refusal_keeps_the_providers_status_and_code_and_maps_like_its_route() {
        let refused = Refused::from(chain_provider::transport::Error::bad("session_expired"));
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        assert_eq!(refused.code.as_deref(), Some("session_expired"));
        assert!(matches!(Error::from(refused), Error::Dependency));
        let unavailable = Refused::from(chain_provider::transport::Error::unavailable());
        assert_eq!(unavailable.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(matches!(Error::from(unavailable), Error::Dependency));
        let missing = Refused {
            status: StatusCode::NOT_FOUND,
            code: Some("dispute_not_found".into()),
        };
        assert!(matches!(Error::from(missing), Error::NotFound));
        assert!(matches!(
            Error::from(Refused::unreadable()),
            Error::Dependency
        ));
    }
}
