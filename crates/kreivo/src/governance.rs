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
