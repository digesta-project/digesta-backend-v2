//! Wire values of top-ups: paying at a payment provider for the payment
//! asset to reach an account.
use parity_scale_codec::{Decode, Encode};
use serde::{Deserialize, Serialize};

/// How the client pays at the provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "snake_case")]
pub enum PaymentMethod {
    /// By card.
    Card,
    /// By bank transfer.
    Bank,
}

/// Where a top-up is: waiting for the payment, paid at the provider, or
/// delivered to the address. Failed and expired top-ups deliver nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "snake_case")]
pub enum TopUpStatus {
    /// Open at the checkout until it expires.
    AwaitingPayment,
    /// The provider has the money.
    Paid,
    /// The asset reached the destination.
    Delivered,
    /// Declined at the checkout.
    Failed,
    /// Not paid in time.
    Expired,
}
