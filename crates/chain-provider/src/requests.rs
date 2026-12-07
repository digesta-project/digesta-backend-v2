//! What the API asks the provider: its reads and its one write, at most 64 at
//! a time and each answered within 10 seconds.
use std::{future::Future, sync::Arc, time::Duration};

use axum::http::StatusCode;
use protocol::provider_core::{CoreDisputeView, CoreSnapshot, SkillRequestCore, TaskAllocation};
use protocol::{
    AccountId32, AccountNonce, DepositView, EntityId, OperationId, OperationReceipt,
    ProviderEvents, ProviderInfo, SignedContractCallV1, WithdrawalView,
};
use tokio::sync::Semaphore;

use crate::Provider;
use crate::transport::{Error, ProviderApi, Result};

/// The provider's requests, sharing one limit. Cheap to clone.
#[derive(Clone)]
pub struct Requests {
    provider: Provider,
    permits: Arc<Semaphore>,
}

impl Requests {
    pub(crate) fn new(provider: Provider, permits: Arc<Semaphore>) -> Self {
        Self { provider, permits }
    }

    async fn limited<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        limited(&self.permits, TIMEOUT, work).await
    }

    /// The provider's generation and root account.
    pub async fn info(&self) -> Result<ProviderInfo> {
        self.limited(self.provider.info()).await
    }

    /// The next nonce of `account`.
    pub async fn nonce(&self, account: AccountId32) -> Result<AccountNonce> {
        self.limited(self.provider.nonce(account)).await
    }

    /// The contracts' state, which the API filters for each reader.
    pub async fn snapshot(&self) -> Result<CoreSnapshot> {
        self.limited(self.provider.snapshot()).await
    }

    /// The task graph.
    pub async fn task_state(&self) -> Result<protocol::provider_core::TaskState> {
        self.limited(self.provider.task_state()).await
    }

    /// The receipt of an operation the provider ran, if it ran it.
    pub async fn receipt(&self, operation: OperationId) -> Result<Option<OperationReceipt>> {
        self.limited(self.provider.receipt(operation)).await
    }

    /// The task an operation created, if it created one.
    pub async fn task_allocation(&self, operation: OperationId) -> Result<Option<TaskAllocation>> {
        self.limited(self.provider.task_allocation(operation)).await
    }

    /// Up to `limit` events after the cursor `after`.
    pub async fn events(&self, after: u64, limit: usize) -> Result<ProviderEvents> {
        self.limited(self.provider.events(after, limit)).await
    }

    /// The skill requests `account` may see.
    pub async fn skill_requests(&self, account: AccountId32) -> Result<Vec<SkillRequestCore>> {
        self.limited(self.provider.skill_requests(account)).await
    }

    /// A dispute; one that does not exist is `404 dispute_not_found`.
    pub async fn dispute(&self, id: EntityId) -> Result<CoreDisputeView> {
        self.limited(self.provider.dispute(id))
            .await
            .map_err(|error| {
                if error.code() == "dispute_not_found" {
                    Error {
                        code: "dispute_not_found",
                        status: StatusCode::NOT_FOUND,
                    }
                } else {
                    error
                }
            })
    }

    /// A deposit `account` may read; any other is `404 bramp_request_not_found`.
    pub async fn deposit(&self, account: AccountId32, id: EntityId) -> Result<DepositView> {
        self.limited(self.provider.bramp_deposit(account, id))
            .await
            .map_err(bramp_read_error)
    }

    /// A withdrawal `account` may read; any other is `404 bramp_request_not_found`.
    pub async fn withdrawal(&self, account: AccountId32, id: EntityId) -> Result<WithdrawalView> {
        self.limited(self.provider.bramp_withdrawal(account, id))
            .await
            .map_err(bramp_read_error)
    }

    /// Run a signed call and return its receipt.
    pub async fn call(&self, call: SignedContractCallV1) -> Result<OperationReceipt> {
        let result = self.limited(self.provider.execute(call)).await;
        match &result {
            Ok(receipt) => match &receipt.outcome {
                protocol::ExecutionOutcome::Success => {
                    tracing::info!(operation_id = %receipt.operation_id,
                    entity_id = ?receipt.created_entity_id, cursor = ?receipt.last_event_cursor, "provider command committed");
                }
                protocol::ExecutionOutcome::Failed(code) => {
                    tracing::warn!(operation_id = %receipt.operation_id,
                    code, "provider command rejected");
                }
            },
            Err(error) if error.is_infrastructure() => {
                tracing::error!(code = error.code(), "provider unavailable");
            }
            Err(error) if error.status() == StatusCode::TOO_MANY_REQUESTS => {
                tracing::warn!(code = error.code(), "provider busy");
            }
            Err(error) => tracing::warn!(code = error.code(), "provider envelope rejected"),
        }
        result
    }
}

/// How long a request may take.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Run `work` if a permit is free, for at most `timeout`. A write that times
/// out has an unknown outcome, which its receipt settles later.
async fn limited<T>(
    permits: &Semaphore,
    timeout: Duration,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let Ok(_permit) = permits.try_acquire() else {
        return Err(Error {
            code: "provider_busy",
            status: StatusCode::TOO_MANY_REQUESTS,
        });
    };
    tokio::time::timeout(timeout, work)
        .await
        .unwrap_or_else(|_| Err(Error::unavailable()))
}

fn bramp_read_error(error: Error) -> Error {
    match error.code {
        "deposit_not_found"
        | "deposit_owner_or_system_required"
        | "withdrawal_not_found"
        | "withdrawal_owner_or_system_required" => Error {
            code: "bramp_request_not_found",
            status: StatusCode::NOT_FOUND,
        },
        _ => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_request_waits_for_no_permit_and_no_longer_than_its_timeout() {
        let permits = Semaphore::new(1);
        let held = permits.try_acquire();
        assert!(held.is_ok());
        let busy = limited(&permits, TIMEOUT, async { Ok(()) }).await;
        assert_eq!(
            busy.map_err(|e| (e.code(), e.status())),
            Err(("provider_busy", StatusCode::TOO_MANY_REQUESTS))
        );
        drop(held);
        let slow = limited(
            &permits,
            Duration::from_millis(10),
            std::future::pending::<Result<()>>(),
        )
        .await;
        assert_eq!(slow, Err(Error::unavailable()));
        assert_eq!(limited(&permits, TIMEOUT, async { Ok(7) }).await, Ok(7));
        assert_eq!(permits.available_permits(), 1);
    }

    #[test]
    fn a_bramp_request_another_account_may_not_read_is_not_found() {
        for code in [
            "deposit_not_found",
            "deposit_owner_or_system_required",
            "withdrawal_not_found",
            "withdrawal_owner_or_system_required",
        ] {
            let error = bramp_read_error(Error::domain(code));
            assert_eq!(
                (error.code(), error.status()),
                ("bramp_request_not_found", StatusCode::NOT_FOUND)
            );
        }
        assert_eq!(bramp_read_error(Error::unavailable()), Error::unavailable());
    }
}
