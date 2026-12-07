//! The chain the contracts run on: a fork of Kreivo in this process.
use chain_provider::{Enrollment, Error, Key, PasskeyAssertion, PasskeyLogin, PasskeyRegistration};
use protocol::{AccountId32 as Account, UnixSeconds, WalletId};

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

    /// The wallet and provider routes the chain answers, and their token.
    pub(crate) fn router(&self) -> Result<(axum::Router, &str), Error> {
        match self {
            Self::Kreivo(chain) => Ok((chain.router()?, chain.token())),
            #[cfg(test)]
            Self::Fake(fake) => Ok((fake.router()?, "")),
        }
    }
}
