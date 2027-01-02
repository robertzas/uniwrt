//! Wi-Fi vocabulary: bands, channel widths and 802.11 standards, named as OpenWrt names them.

use serde::{Deserialize, Serialize};

/// The 2.4 GHz channels that don't overlap: 1/6/11, or 1/5/9/13 where 13 is allowed.
pub const G2_SETS: [&[u16]; 2] = [&[1, 6, 11], &[1, 5, 9, 13]];

/// A frequency band, serialized as UCI's `band` option values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Band {
    /// 2.4 GHz
    #[serde(rename = "2g")]
    G2,
    #[serde(rename = "5g")]
    G5,
    #[serde(rename = "6g")]
    G6,
    #[serde(rename = "60g")]
    G60,
}

impl Band {
    /// Whether `channel` is a 20 MHz channel number of this band, matching the channels the UI
    /// offers (`web/src/lib/radio.ts`, `BAND_CHANNELS`).
    pub fn has_channel(self, channel: u16) -> bool {
        match self {
            Self::G2 => (1..=14).contains(&channel),
            Self::G5 => {
                ((36..=64).contains(&channel) || (100..=144).contains(&channel))
                    && channel.is_multiple_of(4)
                    || (149..=177).contains(&channel) && channel % 4 == 1
            }
            Self::G6 => (1..=233).contains(&channel) && (channel == 2 || channel % 4 == 1),
            Self::G60 => (1..=6).contains(&channel),
        }
    }

    /// Whether this band has channels `width` wide, matching the widths the UI offers
    /// (`web/src/lib/radio.ts`, `BAND_WIDTHS`).
    pub fn has_width(self, width: ChannelWidth) -> bool {
        match self {
            Self::G2 => width <= ChannelWidth::Mhz40,
            Self::G5 => width <= ChannelWidth::Mhz160,
            Self::G6 | Self::G60 => true,
        }
    }

    /// Whether `channel` and `width` form a configuration this band supports: one of its channels
    /// at a width it has. The site's validation accepts every such combination the UI offers;
    /// the RF planner's non-overlapping layouts ([`channel_blocks`]) may be narrower.
    pub fn has_block(self, channel: u16, width: ChannelWidth) -> bool {
        self.has_channel(channel) && self.has_width(width)
    }

    /// The band's standard blocks of 20 MHz channels at `width`, each in ascending order. These
    /// are the RF planner's layouts, not every combination [`has_block`] accepts.
    pub fn channel_blocks(self, width: ChannelWidth) -> Vec<Vec<u16>> {
        let n = usize::from(width.mhz() / 20);
        let runs: Vec<Vec<u16>> = match self {
            Self::G2 => {
                if n != 1 {
                    return Vec::new();
                }
                let mut all: Vec<u16> = G2_SETS.iter().flat_map(|s| s.iter().copied()).collect();
                all.sort_unstable();
                all.dedup();
                return all.into_iter().map(|channel| vec![channel]).collect();
            }
            // Two runs, each bonded from its first channel: 36–64 and 100–144, then 149–177;
            // above channel 161 only 20 MHz channels exist, so wider blocks stop at 161.
            Self::G5 => vec![
                (36..=64).step_by(4).collect(),
                (100..=144).step_by(4).collect(),
                (149..=if n == 1 { 177 } else { 161 }).step_by(4).collect(),
            ],
            Self::G6 => vec![(1..=233).step_by(4).collect()],
            Self::G60 => return Vec::new(),
        };
        let mut out = Vec::new();
        for run in &runs {
            let mut push = |offset: usize| {
                for chunk in run.get(offset..).unwrap_or_default().chunks_exact(n) {
                    out.push(chunk.to_vec());
                }
            };
            push(0);
            // 320 MHz on 6 GHz comes in two layouts, the second shifted by 160 MHz.
            if self == Self::G6 && width == ChannelWidth::Mhz320 {
                push(n / 2);
            }
        }
        out
    }

    /// The band a frequency lies in.
    pub const fn of_frequency(mhz: u32) -> Option<Self> {
        match mhz {
            2400..=2500 => Some(Self::G2),
            4900..=5924 => Some(Self::G5),
            5925..=7125 => Some(Self::G6),
            57000..=72000 => Some(Self::G60),
            _ => None,
        }
    }

    /// The IEEE channel number of a frequency in this band.
    pub fn channel(self, mhz: u32) -> Option<u16> {
        let number = match self {
            Self::G2 if mhz == 2484 => 14,
            Self::G2 => mhz.checked_sub(2407)? / 5,
            Self::G5 => mhz.checked_sub(5000)? / 5,
            Self::G6 if mhz == 5935 => 2,
            Self::G6 => mhz.checked_sub(5950)? / 5,
            Self::G60 => mhz.checked_sub(56160)? / 2160,
        };
        u16::try_from(number).ok()
    }

    /// The center frequency of a 20 MHz channel (2.16 GHz on 60 GHz) of this band.
    pub fn frequency(self, channel: u16) -> u32 {
        let channel = u32::from(channel);
        match self {
            Self::G2 if channel == 14 => 2484,
            Self::G2 => 2407 + 5 * channel,
            Self::G5 => 5000 + 5 * channel,
            Self::G6 if channel == 2 => 5935,
            Self::G6 => 5950 + 5 * channel,
            Self::G60 => 56160 + 2160 * channel,
        }
    }
}

/// A channel width, serialized as its width in MHz.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(type = "20 | 40 | 80 | 160 | 320")
)]
#[serde(try_from = "u16", into = "u16")]
pub enum ChannelWidth {
    Mhz20,
    Mhz40,
    Mhz80,
    Mhz160,
    Mhz320,
}

impl ChannelWidth {
    pub const fn mhz(self) -> u16 {
        match self {
            Self::Mhz20 => 20,
            Self::Mhz40 => 40,
            Self::Mhz80 => 80,
            Self::Mhz160 => 160,
            Self::Mhz320 => 320,
        }
    }
}

impl From<ChannelWidth> for u16 {
    fn from(width: ChannelWidth) -> Self {
        width.mhz()
    }
}

impl TryFrom<u16> for ChannelWidth {
    type Error = String;

    fn try_from(mhz: u16) -> Result<Self, Self::Error> {
        Ok(match mhz {
            20 => Self::Mhz20,
            40 => Self::Mhz40,
            80 => Self::Mhz80,
            160 => Self::Mhz160,
            320 => Self::Mhz320,
            _ => return Err(format!("unsupported channel width {mhz} MHz")),
        })
    }
}

/// An 802.11 PHY standard, ordered from oldest to newest, serialized by its PHY name (the prefix
/// of UCI `htmode` values such as `HE80`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum WifiStandard {
    /// 802.11a/b/g
    Legacy,
    /// 802.11n, Wi-Fi 4
    Ht,
    /// 802.11ac, Wi-Fi 5
    Vht,
    /// 802.11ax, Wi-Fi 6/6E
    He,
    /// 802.11be, Wi-Fi 7
    Eht,
}

impl WifiStandard {
    /// The Wi-Fi Alliance generation number; legacy standards have none.
    pub const fn generation(self) -> Option<u8> {
        match self {
            Self::Legacy => None,
            Self::Ht => Some(4),
            Self::Vht => Some(5),
            Self::He => Some(6),
            Self::Eht => Some(7),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{from_str, json, to_value};

    use super::{Band, ChannelWidth, WifiStandard};

    #[test]
    fn serde_names_match_openwrt() {
        assert_eq!(
            to_value([Band::G2, Band::G5, Band::G6, Band::G60]).unwrap(),
            json!(["2g", "5g", "6g", "60g"])
        );
        assert_eq!(to_value(ChannelWidth::Mhz160).unwrap(), json!(160));
        assert_eq!(from_str::<ChannelWidth>("40").unwrap(), ChannelWidth::Mhz40);
        assert!(from_str::<ChannelWidth>("30").is_err());
        assert_eq!(to_value(WifiStandard::Vht).unwrap(), json!("vht"));
    }

    #[test]
    fn frequencies_map_to_channels_and_back() {
        let cases = [
            (2412, 1),
            (2484, 14),
            (5180, 36),
            (5825, 165),
            (5955, 1),
            (5935, 2),
            (6415, 93),
        ];
        for (mhz, number) in cases {
            let band = Band::of_frequency(mhz).unwrap();
            assert_eq!(band.channel(mhz), Some(number), "{mhz}");
            assert_eq!(band.frequency(number), mhz, "{number}");
        }
        assert_eq!(Band::of_frequency(902), None);
        assert_eq!(Band::G5.channel(4920), None);
    }

    #[test]
    fn standards_order_by_age() {
        assert!(WifiStandard::Legacy < WifiStandard::Ht && WifiStandard::He < WifiStandard::Eht);
        assert_eq!(WifiStandard::He.generation(), Some(6));
        assert_eq!(WifiStandard::Legacy.generation(), None);
    }

    /// The channels and widths the UI offers, read from the real `web/src/lib/radio.ts` so UI and
    /// Rust drift fails this test rather than a copied table.
    const RADIO_TS: &str = include_str!("../../../web/src/lib/radio.ts");

    const ALL_WIDTHS: [ChannelWidth; 5] = [
        ChannelWidth::Mhz20,
        ChannelWidth::Mhz40,
        ChannelWidth::Mhz80,
        ChannelWidth::Mhz160,
        ChannelWidth::Mhz320,
    ];

    fn ts_object(name: &str) -> Vec<(String, String)> {
        let marker = format!("export const {name}");
        let start = RADIO_TS
            .find(&marker)
            .unwrap_or_else(|| panic!("{name} in web/src/lib/radio.ts"));
        let rest = &RADIO_TS[start..];
        let open = rest.find('{').unwrap_or_else(|| panic!("{name} object"));
        let body = &rest[open + 1..];
        let end = body.find("};").unwrap_or_else(|| panic!("{name} end"));
        body[..end]
            .lines()
            .filter_map(|line| {
                let (key, value) = line.trim().split_once(':')?;
                Some((
                    key.trim().trim_matches('"').to_owned(),
                    value.trim().trim_end_matches(',').trim().to_owned(),
                ))
            })
            .collect()
    }

    fn ts_entry(name: &str, band: &str) -> String {
        ts_object(name)
            .into_iter()
            .find_map(|(key, value)| (key == band).then_some(value))
            .unwrap_or_else(|| panic!("{name}.{band}"))
    }

    fn eval_range(expr: &str) -> Vec<u16> {
        let args = expr
            .trim()
            .strip_prefix("range(")
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap_or_else(|| panic!("range expression {expr:?}"));
        let numbers: Vec<u16> = args
            .split(',')
            .map(|arg| {
                arg.trim()
                    .parse()
                    .unwrap_or_else(|_| panic!("range arg {arg:?}"))
            })
            .collect();
        let (from, to, step) = (numbers[0], numbers[1], numbers[2]);
        (from..=to).step_by(usize::from(step)).collect()
    }

    fn eval_channels(expr: &str) -> Vec<u16> {
        let expr = expr.trim();
        let Some(list) = expr
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        else {
            return eval_range(expr);
        };
        let mut channels = Vec::new();
        let mut start = 0;
        let mut depth = 0_u32;
        for (index, ch) in list
            .char_indices()
            .chain(std::iter::once((list.len(), ',')))
        {
            match ch {
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    let item = list[start..index].trim();
                    if !item.is_empty() {
                        let range = item.strip_prefix("...").unwrap_or(item);
                        channels.extend(eval_range(range));
                    }
                    start = index + ch.len_utf8();
                }
                _ => {}
            }
        }
        channels
    }

    fn ui_channels(band: Band) -> Vec<u16> {
        let key = match band {
            Band::G2 => "2g",
            Band::G5 => "5g",
            Band::G6 => "6g",
            Band::G60 => return Vec::new(),
        };
        eval_channels(&ts_entry("BAND_CHANNELS", key))
    }

    fn ui_widths(band: Band) -> Vec<ChannelWidth> {
        let key = match band {
            Band::G2 => "2g",
            Band::G5 => "5g",
            Band::G6 => "6g",
            Band::G60 => return Vec::new(),
        };
        let expr = ts_entry("BAND_WIDTHS", key);
        expr.trim()
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or_else(|| panic!("widths {expr:?}"))
            .split(',')
            .filter_map(|item| {
                let item = item.trim();
                (!item.is_empty())
                    .then(|| ChannelWidth::try_from(item.parse::<u16>().ok()?).ok())
                    .flatten()
            })
            .collect()
    }

    #[test]
    fn every_ui_offered_channel_and_width_combination_is_valid() {
        for band in [Band::G2, Band::G5, Band::G6] {
            let widths = ui_widths(band);
            for channel in ui_channels(band) {
                assert!(band.has_channel(channel), "{band:?} {channel}");
                for width in ALL_WIDTHS {
                    assert_eq!(
                        band.has_block(channel, width),
                        widths.contains(&width),
                        "{band:?} {channel} @ {} MHz",
                        width.mhz()
                    );
                }
            }
            for width in ALL_WIDTHS {
                assert_eq!(
                    band.has_width(width),
                    widths.contains(&width),
                    "{band:?} @ {} MHz",
                    width.mhz()
                );
            }
        }
        // The Rust predicate offers exactly the UI's channels, no more and no fewer.
        for band in [Band::G2, Band::G5, Band::G6] {
            let offered = ui_channels(band);
            for channel in 0..=255 {
                assert_eq!(
                    band.has_channel(channel),
                    offered.contains(&channel),
                    "{band:?} channel {channel}"
                );
            }
        }
        // The UI choices that used to be refused.
        for (band, channel, width) in [
            (Band::G2, 2, ChannelWidth::Mhz40),
            (Band::G2, 12, ChannelWidth::Mhz40),
            (Band::G5, 132, ChannelWidth::Mhz160),
            (Band::G5, 144, ChannelWidth::Mhz160),
            (Band::G6, 233, ChannelWidth::Mhz320),
        ] {
            assert!(
                band.has_block(channel, width),
                "{band:?} {channel} @ {} MHz",
                width.mhz()
            );
        }
    }

    #[test]
    fn channel_14_and_6_ghz_channel_2_are_accepted() {
        // Legal 2.4 GHz channel 14 (Japan), and the 6 GHz channel 2 the frequency map knows.
        assert!(Band::G2.has_channel(14));
        assert!(Band::G2.has_block(14, ChannelWidth::Mhz20));
        assert_eq!(Band::G2.frequency(14), 2484);
        assert_eq!(Band::G2.channel(2484), Some(14));
        assert!(Band::G6.has_channel(2));
        assert!(Band::G6.has_block(2, ChannelWidth::Mhz20));
        assert_eq!(Band::G6.frequency(2), 5935);
        assert_eq!(Band::G6.channel(5935), Some(2));
    }

    #[test]
    fn non_ui_channels_and_unsupported_widths_are_rejected() {
        for (band, channel, width) in [
            (Band::G2, 0, ChannelWidth::Mhz20),
            (Band::G2, 15, ChannelWidth::Mhz20),
            (Band::G2, 6, ChannelWidth::Mhz80),
            (Band::G2, 6, ChannelWidth::Mhz320),
            (Band::G5, 0, ChannelWidth::Mhz20),
            (Band::G5, 32, ChannelWidth::Mhz20),
            (Band::G5, 37, ChannelWidth::Mhz20),
            (Band::G5, 68, ChannelWidth::Mhz20),
            (Band::G5, 96, ChannelWidth::Mhz80),
            (Band::G5, 98, ChannelWidth::Mhz20),
            (Band::G5, 179, ChannelWidth::Mhz20),
            (Band::G5, 36, ChannelWidth::Mhz320),
            (Band::G6, 0, ChannelWidth::Mhz20),
            (Band::G6, 3, ChannelWidth::Mhz20),
            (Band::G6, 235, ChannelWidth::Mhz20),
        ] {
            assert!(
                !band.has_block(channel, width),
                "{band:?} {channel} @ {} MHz should be rejected",
                width.mhz()
            );
        }
    }
}
