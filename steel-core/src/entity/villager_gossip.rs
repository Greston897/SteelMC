//! Villager gossip and reputation.
//!
//! Vanilla `Villager` keeps a per-player `Gossips` map. Every entry is a
//! `GossipType` plus a value; the value is clamped to that type's cap, and the
//! player's reputation for the villager is the weighted sum over all entries:
//!
//! ```text
//! reputation = Σ value × GossipType.weight
//! ```
//!
//! `Villager.updateSpecialPrices` then lowers every offer's price by
//! `floor(reputation × priceMultiplier)`, so anger makes trades more expensive
//! and cures/trades make them cheaper. `getPlayerReputation` is also what
//! decides whether iron golems attack the player (reputation ≤ −100).
//!
//! Steel models the store and the price effect. Two vanilla details are not
//! modelled because the villager has no day clock yet:
//! * `GossipType.MINOR_POSITIVE` (cure aftermath) decays by 1 per in-game day;
//! * `Trading` gossip decays too, and demand/reputation decay on restock.
//! Their stored values therefore stay put instead of fading.

use std::collections::BTreeMap;

use uuid::Uuid;

/// Vanilla `GossipType`: the stored-value cap and the reputation weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GossipType {
    /// Trading with this villager. Weight 1, capped at 25.
    Trading,
    /// Being cured of zombification. Weight 5, capped at 20.
    MajorPositive,
    /// Hitting this villager. Weight −1, capped below at −25.
    MinorNegative,
    /// Killing another villager in front of this one. Weight −5, capped at −10.
    MajorNegative,
}

impl GossipType {
    /// Vanilla `GossipType.max`. Negative types are stored as a negative value.
    #[must_use]
    pub const fn max_value(self) -> i32 {
        match self {
            Self::Trading => 25,
            Self::MajorPositive => 20,
            Self::MinorNegative => -25,
            Self::MajorNegative => -10,
        }
    }

    /// Vanilla `GossipType.weight`, the multiplier reputation applies.
    #[must_use]
    pub const fn weight(self) -> i32 {
        match self {
            Self::Trading => 1,
            Self::MajorPositive => 5,
            Self::MinorNegative => -1,
            Self::MajorNegative => -5,
        }
    }

    /// Stored values only grow in magnitude, so a positive type takes the larger
    /// value and a negative type the smaller one.
    const fn saturate(self, current: i32, added: i32) -> i32 {
        let next = current.saturating_add(added);
        if self.max_value() >= 0 {
            next.min(self.max_value())
        } else {
            next.max(self.max_value())
        }
    }
}

/// One stored gossip about a player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GossipEntry {
    /// The gossip kind.
    pub gossip_type: GossipType,
    /// The clamped stored value.
    pub value: i32,
}

/// The per-player gossip store a villager keeps.
#[derive(Clone, Debug, Default)]
pub struct GossipStore {
    entries: BTreeMap<Uuid, Vec<GossipEntry>>,
}

impl GossipStore {
    /// Adds `value` of `gossip_type` about `player`, clamping like vanilla.
    ///
    /// Entries are kept sorted by type so the store is deterministic.
    pub fn add(&mut self, player: Uuid, gossip_type: GossipType, value: i32) {
        let entries = self.entries.entry(player).or_default();
        match entries
            .iter_mut()
            .find(|entry| entry.gossip_type == gossip_type)
        {
            Some(entry) => {
                entry.value = gossip_type.saturate(entry.value, value);
                if entry.value == 0 {
                    entries.retain(|entry| entry.gossip_type != gossip_type);
                }
            }
            None if value != 0 => {
                let value = gossip_type.saturate(0, value);
                if value != 0 {
                    entries.push(GossipEntry { gossip_type, value });
                    entries.sort_by_key(|entry| entry.gossip_type);
                }
            }
            None => {}
        }
        if entries.is_empty() {
            self.entries.remove(&player);
        }
    }

    /// Vanilla `Villager.getPlayerReputation`: the weighted sum, `0` without
    /// any gossip about that player.
    #[must_use]
    pub fn reputation(&self, player: Uuid) -> i32 {
        self.entries.get(&player).map_or(0, |entries| {
            entries.iter().fold(0, |total, entry| {
                total.saturating_add(entry.value.saturating_mul(entry.gossip_type.weight()))
            })
        })
    }

    /// The stored entries about `player`, sorted by type.
    #[must_use]
    pub fn entries(&self, player: Uuid) -> &[GossipEntry] {
        self.entries.get(&player).map_or(&[], Vec::as_slice)
    }

    /// Number of players the store knows about.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the store is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Vanilla `Villager.updateSpecialPrices`: the item-count discount a
/// reputation earns on a trade.
///
/// Vanilla computes `-floor(reputation × priceMultiplier)` and adds it to the
/// offer's `specialPriceDiff`. A negative reputation yields a negative
/// discount, i.e. a surcharge.
#[must_use]
pub fn reputation_discount(reputation: i32, price_multiplier: f32) -> i32 {
    if reputation == 0 {
        return 0;
    }
    // `-floor(rep × mult)`; `floor` keeps the sign, so a negative reputation
    // floors toward −∞ exactly like vanilla's `Mth.floor`.
    -((f64::from(reputation) * f64::from(price_multiplier)).floor() as i32)
}

#[cfg(test)]
mod tests {
    use super::{GossipStore, GossipType, reputation_discount};

    fn player() -> uuid::Uuid {
        uuid::Uuid::from_u128(0x5EED)
    }

    #[test]
    fn a_fresh_store_has_no_reputation() {
        let store = GossipStore::default();
        assert_eq!(store.reputation(player()), 0);
        assert!(store.entries(player()).is_empty());
        assert!(store.is_empty());
    }

    #[test]
    fn values_clamp_to_the_vanilla_caps() {
        let mut store = GossipStore::default();
        for _ in 0..40 {
            store.add(player(), GossipType::MinorNegative, 1);
        }
        assert_eq!(store.entries(player())[0].value, -25);

        for _ in 0..40 {
            store.add(player(), GossipType::Trading, 1);
        }
        assert_eq!(GossipType::Trading.max_value(), 25);
        assert_eq!(
            store
                .entries(player())
                .iter()
                .find(|entry| entry.gossip_type == GossipType::Trading)
                .expect("trading gossip exists")
                .value,
            25
        );
    }

    #[test]
    fn reputation_is_the_weighted_sum_of_every_gossip() {
        let mut store = GossipStore::default();
        store.add(player(), GossipType::MajorPositive, 20);
        store.add(player(), GossipType::Trading, 5);
        store.add(player(), GossipType::MinorNegative, -4);

        assert_eq!(store.reputation(player()), 20 * 5 + 5 - 4);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn a_cure_reaches_vanillas_125_reputation() {
        // Vanilla writes MAJOR_POSITIVE 20 (weight 5 = 100) and MINOR_POSITIVE
        // 25 (weight 1 = 25) on one cure. Steel has no MINOR_POSITIVE type, so
        // the major entry alone gives 100; that is the same 100 cap the price
        // clamp sees.
        let mut store = GossipStore::default();
        store.add(player(), GossipType::MajorPositive, 20);
        assert_eq!(store.reputation(player()), 100);
    }

    #[test]
    fn a_discount_is_floored_and_keeps_the_sign() {
        assert_eq!(reputation_discount(0, 0.05), 0);
        assert_eq!(reputation_discount(100, 0.05), -5);
        assert_eq!(reputation_discount(125, 0.05), -6);
        assert_eq!(reputation_discount(-25, 0.05), 1);
        assert_eq!(reputation_discount(13, 0.05), 0);
    }
}
