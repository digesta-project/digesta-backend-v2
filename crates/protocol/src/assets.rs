//! The payment asset: an asset of Kreivo's Assets pallet that the Dao chooses,
//! and the minimum of it every account keeps.
use parity_scale_codec::{Decode, Encode};
use serde::{Deserialize, Serialize};

/// Where an asset of Kreivo's Assets pallet comes from: Kreivo's
/// `FungibleAssetLocation`, in the same SCALE encoding.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Encode, Decode,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(
    clippy::cast_possible_truncation,
    reason = "Three fixed SCALE variants."
)]
pub enum AssetLocation {
    /// Created on Kreivo, with this index.
    #[codec(index = 0)]
    Here(u32),
    /// An asset of a sibling parachain's pallet.
    #[codec(index = 1)]
    Sibling(Para),
    /// An asset of another consensus system.
    #[codec(index = 2)]
    External {
        /// The consensus system.
        network: NetworkId,
        /// The parachain asset within it, if not its native asset.
        child: Option<Para>,
    },
}

/// An asset of a parachain's pallet.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Encode, Decode,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Para {
    /// The parachain.
    pub id: u16,
    /// The pallet's index there.
    pub pallet: u8,
    /// The asset's index in the pallet.
    pub index: u32,
}

/// A consensus system Kreivo names assets of.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Encode, Decode,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(
    clippy::cast_possible_truncation,
    reason = "Three fixed SCALE variants."
)]
pub enum NetworkId {
    /// Polkadot.
    #[codec(index = 0)]
    Polkadot,
    /// Kusama.
    #[codec(index = 1)]
    Kusama,
    /// An Ethereum chain.
    #[codec(index = 2)]
    Ethereum {
        /// Its chain ID.
        #[serde(rename = "chainId")]
        chain_id: u64,
    },
}

/// The asset a Dao or a Project pays in, and the minimum of it each account
/// keeps, as the contracts store them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaymentAsset {
    /// The asset.
    pub asset: AssetLocation,
    /// Raw units every account keeps.
    #[serde(with = "units")]
    pub minimum: u128,
}

/// The payment asset with how to show its amounts: raw units divided by
/// `10^decimals`, named by `symbol`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaymentAssetView {
    /// The asset.
    pub asset: AssetLocation,
    /// Raw units every account keeps.
    #[serde(with = "units")]
    pub minimum: u128,
    /// The asset's symbol on the chain.
    pub symbol: String,
    /// The asset's decimals on the chain.
    pub decimals: u8,
}

/// Raw units as a decimal string, as `Money` is.
mod units {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub(super) fn serialize<S: Serializer>(value: &u128, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<u128, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.is_empty()
            || !text.bytes().all(|b| b.is_ascii_digit())
            || (text.len() > 1 && text.starts_with('0'))
        {
            return Err(D::Error::custom("invalid amount"));
        }
        text.parse().map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The encoding Kreivo's runtime and the contracts use.
    #[test]
    fn locations_encode_as_kreivos() {
        assert_eq!(AssetLocation::Here(1).encode(), [0, 1, 0, 0, 0]);
        assert_eq!(
            AssetLocation::External {
                network: NetworkId::Polkadot,
                child: None
            }
            .encode(),
            [2, 0, 0]
        );
        assert_eq!(
            AssetLocation::Sibling(Para {
                id: 1000,
                pallet: 50,
                index: 1984
            })
            .encode(),
            [1, 0xe8, 0x03, 50, 0xc0, 0x07, 0, 0]
        );
    }

    #[test]
    fn locations_and_minimums_read_as_json() -> Result<(), serde_json::Error> {
        let view = PaymentAsset {
            asset: AssetLocation::Here(1),
            minimum: 10,
        };
        assert_eq!(
            serde_json::to_value(view)?,
            serde_json::json!({"asset": {"here": 1}, "minimum": "10"})
        );
        let external: AssetLocation = serde_json::from_value(serde_json::json!(
            {"external": {"network": {"ethereum": {"chainId": 1}}, "child": null}}
        ))?;
        assert_eq!(
            external,
            AssetLocation::External {
                network: NetworkId::Ethereum { chain_id: 1 },
                child: None
            }
        );
        assert!(
            serde_json::from_value::<PaymentAsset>(
                serde_json::json!({"asset": {"here": 1}, "minimum": "010"})
            )
            .is_err()
        );
        Ok(())
    }
}
