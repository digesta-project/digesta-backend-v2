//! Community governance on Kreivo: referenda whose call runs as a community,
//! and the votes of its members. A session key may sign each of them.

use protocol::AccountId32;
use sube::Text;

use crate::contracts::hex0x;
use crate::{Authority, Error, Receipt, Result, Weight, worker::State};

/// The largest proposal Kreivo keeps inline, without a preimage.
const MAX_INLINE_PROPOSAL: usize = 128;

/// How many blocks after its approval a referendum's call runs: the least
/// Kreivo's default community track allows.
const ENACTMENT_AFTER: u32 = 1;

impl State {
    /// `Communities::dispatch_as_account` of a `Contracts::call` to
    /// `contract`, encoded: run as a community, the community's account
    /// calls the contract.
    pub(crate) fn community_contract_call(
        &self,
        contract: AccountId32,
        input: &[u8],
        gas: Weight,
        deposit: u128,
    ) -> Result<Vec<u8>> {
        let body = format!(
            "(call:RuntimeCall::Contracts(Call::call(dest:MultiAddress::Id({contract});value:0;\
             gas_limit:(ref_time:{};proof_size:{});storage_deposit_limit:Option::Some({deposit});data:{})))",
            gas.ref_time,
            gas.proof_size,
            hex0x(input),
        );
        Ok(self
            .sube
            .prepare_call("communities/dispatch_as_account", &Text(&body))?
            .bytes)
    }

    pub(crate) async fn submit_referendum(
        &mut self,
        authority: &Authority,
        community: u16,
        proposal: &[u8],
    ) -> Result<Receipt> {
        if proposal.len() > MAX_INLINE_PROPOSAL {
            return Err(Error::Invalid(format!(
                "a proposal of {} bytes is over the {MAX_INLINE_PROPOSAL} Kreivo keeps inline",
                proposal.len()
            )));
        }
        let body = format!(
            "(proposal_origin:OriginCaller::Communities((community_id:{community};subset:Option::None));\
             proposal:Bounded::Inline({});enactment_moment:DispatchTime::After({ENACTMENT_AFTER}))",
            hex0x(proposal),
        );
        let call = self
            .sube
            .prepare_call("communityReferenda/submit", &Text(&body))?;
        self.submit_with(&call, authority).await
    }

    pub(crate) async fn place_decision_deposit(
        &mut self,
        authority: &Authority,
        referendum: u32,
    ) -> Result<Receipt> {
        let call = self.sube.prepare_call(
            "communityReferenda/place_decision_deposit",
            &Text(&format!("(index:{referendum})")),
        )?;
        self.submit_with(&call, authority).await
    }

    pub(crate) async fn vote(
        &mut self,
        authority: &Authority,
        membership: u32,
        referendum: u32,
        aye: bool,
    ) -> Result<Receipt> {
        let call = self.sube.prepare_call(
            "communities/vote",
            &Text(&format!(
                "(membership_id:{membership};poll_index:{referendum};vote:Vote::Standard({aye}))"
            )),
        )?;
        self.submit_with(&call, authority).await
    }
}

/// Where a community referendum stands, from `CommunityReferenda`'s
/// `ReferendumInfoFor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Referendum {
    /// Voting is open. It decides once its decision deposit is placed and
    /// its track's preparation period has passed.
    Ongoing {
        /// Whether its decision deposit is placed.
        deposit: bool,
        /// Whether it is deciding.
        deciding: bool,
    },
    /// Passed at this relay-chain block; its call is scheduled to run after.
    Approved {
        /// The block it passed at.
        since: u32,
    },
    /// Did not pass by the end of its decision period.
    Rejected,
    /// Cancelled by an origin allowed to.
    Cancelled,
    /// Never started deciding before its timeout.
    TimedOut,
    /// Killed by an origin allowed to.
    Killed,
}

impl Referendum {
    /// Read from `ReferendumInfoFor`'s value as scales renders it in JSON:
    /// an externally tagged enum.
    pub(crate) fn from_json(value: &serde_json::Value) -> Result<Self> {
        let unexpected = || Error::Decode(format!("referendum info {value}"));
        let (variant, fields) = match value {
            serde_json::Value::String(variant) => (variant.as_str(), &serde_json::Value::Null),
            serde_json::Value::Object(map) if map.len() == 1 => map
                .iter()
                .next()
                .map(|(variant, fields)| (variant.as_str(), fields))
                .ok_or_else(unexpected)?,
            _ => return Err(unexpected()),
        };
        let present = |field: &str| {
            fields
                .get(field)
                .map(|value| !value.is_null())
                .ok_or_else(unexpected)
        };
        Ok(match variant {
            "Ongoing" => Self::Ongoing {
                deposit: present("decision_deposit")?,
                deciding: present("deciding")?,
            },
            "Approved" => Self::Approved {
                since: fields
                    .get(0)
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|since| u32::try_from(since).ok())
                    .ok_or_else(unexpected)?,
            },
            "Rejected" => Self::Rejected,
            "Cancelled" => Self::Cancelled,
            "TimedOut" => Self::TimedOut,
            "Killed" => Self::Killed,
            _ => return Err(unexpected()),
        })
    }
}

impl Receipt {
    /// The index of the community referendum this transaction submitted.
    #[must_use]
    pub fn referendum(&self) -> Option<u32> {
        self.events
            .iter()
            .find(|event| event.pallet == "CommunityReferenda" && event.variant == "Submitted")?
            .fields
            .as_deref()?
            .strip_prefix("Event::Submitted(index:")?
            .split(';')
            .next()?
            .parse()
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use crate::{Event, Receipt};

    fn receipt(events: Vec<Event>) -> Receipt {
        Receipt {
            block: [0; 32],
            index: 0,
            failure: None,
            events,
        }
    }

    #[test]
    fn a_receipt_names_the_referendum_it_submitted() {
        let submitted = Event {
            pallet: "CommunityReferenda".into(),
            variant: "Submitted".into(),
            // As the fork's runtime reports it.
            fields: Some(
                "Event::Submitted(index:78;track:281804800;proposal:Bounded::Inline(0x470b))"
                    .into(),
            ),
        };
        assert_eq!(receipt(vec![submitted.clone()]).referendum(), Some(78));
        let other = Event {
            pallet: "Referenda".into(),
            ..submitted
        };
        assert_eq!(receipt(vec![other]).referendum(), None);
    }
}
