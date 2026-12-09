//! The referendum track the fork's community starts with.

use std::str::FromStr;

/// A share in parts per billion, as Kreivo's `Perbill`.
const BILLION: u32 = 1_000_000_000;

/// Relay-chain blocks in a minute: one every six seconds.
const MINUTE: u32 = 10;
const DAY: u32 = 24 * 60 * MINUTE;

/// How the community's referenda decide: Kreivo's `TrackInfo`, set when the
/// fork registers the community. The community may change it later on the
/// chain; the provider reads referenda, never these values.
///
/// Periods count relay-chain blocks, Kreivo's clock for referenda. A fork's
/// clock follows the wall clock and also moves a block with every
/// transaction, so a busy fork shortens them. Shares are parts per billion
/// and fall linearly over the decision period, from the first value to the
/// second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Track {
    /// How long a referendum waits, once its decision deposit is placed,
    /// before it starts deciding.
    pub prepare: u32,
    /// How long it decides before it is rejected.
    pub decision: u32,
    /// How long it must keep passing to be approved.
    pub confirm: u32,
    /// How many of the community's referenda may decide at once.
    pub max_deciding: u32,
    /// The share of ayes among the votes needed to pass.
    pub approval: (u32, u32),
    /// The share of all members voting aye needed to pass.
    pub support: (u32, u32),
}

impl Default for Track {
    /// Two days to prepare, five to decide, ten minutes to confirm; approval
    /// from 100 % to 50 % and support from 50 % to 1 %.
    fn default() -> Self {
        Self {
            prepare: 2 * DAY,
            decision: 5 * DAY,
            confirm: 10 * MINUTE,
            max_deciding: 100,
            approval: (BILLION, BILLION / 2),
            support: (BILLION / 2, BILLION / 100),
        }
    }
}

/// Why a track setting was refused.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid track setting: {0}")]
pub struct InvalidTrack(String);

impl FromStr for Track {
    type Err = InvalidTrack;

    /// Settings over the defaults, separated by commas: `prepare`,
    /// `decision` and `confirm` in blocks, `deciding` as a count, and
    /// `approval` and `support` as two percentages, such as `50-1` or
    /// `50-0.5`.
    fn from_str(settings: &str) -> Result<Self, Self::Err> {
        let mut track = Self::default();
        for setting in settings.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let invalid = || InvalidTrack(setting.to_owned());
            let (name, value) = setting.split_once('=').ok_or_else(invalid)?;
            let blocks = || {
                value
                    .parse::<u32>()
                    .ok()
                    .filter(|blocks| *blocks > 0)
                    .ok_or_else(invalid)
            };
            let shares = || {
                let (from, to) = value.split_once('-').ok_or_else(invalid)?;
                let (from, to) = (
                    percent(from).ok_or_else(invalid)?,
                    percent(to).ok_or_else(invalid)?,
                );
                if to > from {
                    return Err(invalid());
                }
                Ok((from, to))
            };
            match name.trim() {
                "prepare" => track.prepare = blocks()?,
                "decision" => track.decision = blocks()?,
                "confirm" => track.confirm = blocks()?,
                "deciding" => track.max_deciding = blocks()?,
                "approval" => track.approval = shares()?,
                "support" => track.support = shares()?,
                _ => return Err(invalid()),
            }
        }
        Ok(track)
    }
}

/// A percentage of at most 100 with up to seven decimals, in parts per
/// billion.
fn percent(text: &str) -> Option<u32> {
    let (whole, fraction) = text.trim().split_once('.').unwrap_or((text.trim(), ""));
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || fraction.len() > 7 || !digits(whole) || !digits(fraction) {
        return None;
    }
    let whole: u32 = whole.parse().ok()?;
    let fraction: u32 = if fraction.is_empty() {
        0
    } else {
        format!("{fraction:0<7}").parse().ok()?
    };
    let parts = whole.checked_mul(BILLION / 100)?.checked_add(fraction)?;
    (parts <= BILLION).then_some(parts)
}

impl Track {
    /// The `TrackInfo` of a community named `name`, in sube's text format.
    /// A referendum's call may run one block after approval.
    pub(crate) fn info(&self, name: &str) -> String {
        // Kreivo stores a track's name in 25 bytes.
        let mut padded = [0_u8; 25];
        for (byte, value) in padded.iter_mut().zip(name.bytes()) {
            *byte = value;
        }
        let curve = |(ceil, floor): (u32, u32)| {
            format!("Curve::LinearDecreasing(length:{BILLION};floor:{floor};ceil:{ceil})")
        };
        format!(
            "(name:0x{};max_deciding:{};decision_deposit:0;prepare_period:{};decision_period:{};\
             confirm_period:{};min_enactment_period:1;min_approval:{};min_support:{})",
            padded
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
            self.max_deciding,
            self.prepare,
            self.decision,
            self.confirm,
            curve(self.approval),
            curve(self.support),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{BILLION, InvalidTrack, Track, percent};

    #[test]
    fn settings_change_the_defaults_they_name() -> Result<(), InvalidTrack> {
        let track: Track = "prepare=2, confirm=3,support=20-0.5".parse()?;
        assert_eq!(
            track,
            Track {
                prepare: 2,
                confirm: 3,
                support: (BILLION / 5, BILLION / 200),
                ..Track::default()
            }
        );
        assert_eq!("".parse::<Track>()?, Track::default());
        Ok(())
    }

    #[test]
    fn a_setting_out_of_range_is_refused() {
        for bad in [
            "prepare=0",
            "decision=-1",
            "support=1-50",
            "approval=101-50",
            "approval=50",
            "quorum=3",
            "prepare",
            "support=0.12345678-0",
        ] {
            assert!(bad.parse::<Track>().is_err(), "{bad}");
        }
    }

    #[test]
    fn percentages_are_parts_per_billion() {
        assert_eq!(percent("100"), Some(BILLION));
        assert_eq!(percent("1"), Some(10_000_000));
        assert_eq!(percent("0.5"), Some(5_000_000));
        assert_eq!(percent("0.0000001"), Some(1));
        assert_eq!(percent("100.1"), None);
        assert_eq!(percent(".5"), None);
        assert_eq!(percent("+5"), None);
    }

    /// The encoding Kreivo's `communitiesManager.register` takes, as the
    /// fork registers the community.
    #[test]
    fn the_default_track_in_sube_text() {
        assert_eq!(
            Track::default().info("Digesta"),
            "(name:0x44696765737461000000000000000000000000000000000000;max_deciding:100;\
             decision_deposit:0;prepare_period:28800;decision_period:72000;confirm_period:100;\
             min_enactment_period:1;\
             min_approval:Curve::LinearDecreasing(length:1000000000;floor:500000000;ceil:1000000000);\
             min_support:Curve::LinearDecreasing(length:1000000000;floor:10000000;ceil:500000000))"
        );
    }
}
