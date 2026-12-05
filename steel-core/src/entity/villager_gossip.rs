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
//!  * `GossipType.MINOR_POSITIVE` (cure aftermath) decays by 1 per in-game day;
//!  * `Trading` gossip decays too, and demand/reputation decay on restock.
//!
//! Their stored values therefore stay put instead of fading.

use std::collections::BTreeMap;

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::{NbtCompound, NbtList, NbtTag};
use steel_utils::UuidExt as _;
use steel_utils::nbt::NbtValueInput as _;
use uuid::Uuid;

/// Vanilla `GossipType`: the stored-value cap and the reputation weight.
///
/// Vanilla always stores a non-negative magnitude and puts the sign in the
/// weight, so a hit files `MINOR_NEGATIVE 25` and the reputation drops by 25.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GossipType {
    /// Trading with this villager. Weight 1, capped at 25.
    Trading,
    /// Being cured of zombification. Weight 5, capped at 20.
    MajorPositive,
    /// The cure aftermath. Weight 1, capped at 25.
    MinorPositive,
    /// Hitting this villager. Weight −1, capped at 200.
    MinorNegative,
    /// Killing another villager in front of this one. Weight −5, capped at 100.
    MajorNegative,
}

impl GossipType {
    /// Vanilla `GossipType.max`: the cap on the stored magnitude.
    #[must_use]
    pub const fn max_value(self) -> i32 {
        match self {
            Self::Trading | Self::MinorPositive => 25,
            Self::MajorPositive => 20,
            Self::MinorNegative => 200,
            Self::MajorNegative => 100,
        }
    }

    /// Vanilla `GossipType.weight`, the multiplier reputation applies.
    #[must_use]
    pub const fn weight(self) -> i32 {
        match self {
            Self::Trading | Self::MinorPositive => 1,
            Self::MajorPositive => 5,
            Self::MinorNegative => -1,
            Self::MajorNegative => -5,
        }
    }

    /// Vanilla `GossipType` serialized name: the JSON codec writes the lowercased
    /// enum constant, and `Gossips` stores exactly that string.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Trading => "trading",
            Self::MajorPositive => "major_positive",
            Self::MinorPositive => "minor_positive",
            Self::MinorNegative => "minor_negative",
            Self::MajorNegative => "major_negative",
        }
    }

    /// Parses the NBT form, ignoring unknown names like vanilla's lenient codec.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "trading" => Some(Self::Trading),
            "major_positive" => Some(Self::MajorPositive),
            "minor_positive" => Some(Self::MinorPositive),
            "minor_negative" => Some(Self::MinorNegative),
            "major_negative" => Some(Self::MajorNegative),
            _ => None,
        }
    }

    /// Vanilla `GossipContainer.add` clamps the stored magnitude to
    /// `GossipType.max`; the sign of the effect lives in the weight.
    fn saturate(self, current: i32, added: i32) -> i32 {
        current.saturating_add(added).clamp(0, self.max_value())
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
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

    /// The players this store remembers, in key order.
    pub fn players(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.entries.keys().copied()
    }

    /// Vanilla `Gossips`-shaped NBT: one compound per player with `Target`
    /// (int-array UUID), `Type` (lowercased name) and `Value`.
    #[must_use]
    pub fn to_nbt(&self) -> NbtList {
        let mut gossip_entries = Vec::with_capacity(self.entries.len());
        for player in self.players() {
            let target = player.to_int_array().to_vec();
            for entry in self.entries(player) {
                let mut compound = NbtCompound::new();
                compound.insert("Target", NbtTag::IntArray(target.clone()));
                compound.insert("Type", NbtTag::String(entry.gossip_type.key().into()));
                compound.insert("Value", entry.value);
                gossip_entries.push(compound);
            }
        }
        NbtList::Compound(gossip_entries)
    }

    /// Rebuilds a store from vanilla `Gossips` NBT.
    ///
    /// Malformed entries are skipped the way vanilla's lenient codec drops them,
    /// and a value of zero is not stored because an empty gossip is the same as
    /// no gossip.
    #[must_use]
    pub fn from_nbt(nbt: BorrowedNbtCompoundView<'_, '_>) -> Self {
        let mut store = Self::default();
        let Some(compounds) = nbt.list("Gossips").and_then(|list| list.compounds()) else {
            return store;
        };
        for compound in compounds {
            let Some(player) = compound
                .int_array("Target")
                .and_then(|target| Uuid::from_int_array(&target))
            else {
                continue;
            };
            let Some(gossip_type) = compound
                .string("Type")
                .and_then(|name| GossipType::from_key(&name.to_string()))
            else {
                continue;
            };
            let Some(value) = compound.int_value("Value") else {
                continue;
            };
            store.add(player, gossip_type, value);
        }
        store
    }
}

/// Vanilla `Villager.updateSpecialPrices`: the item-count discount a
/// reputation earns on a trade.
///
/// Vanilla computes `-floor(reputation × priceMultiplier)` and adds it to the
/// offer's `specialPriceDiff`. A negative reputation yields a negative
/// discount, i.e. a surcharge.
///
/// The product stays in `f32` on purpose: vanilla's expression is
/// `Mth.floor(reputation * priceMultiplier)` with a `float` reputation, so
/// `-100 × 0.05f32` is exactly `-5.0` and the surcharge is 5. Widening to
/// `f64` first would expose the `0.05f32` rounding (`0.050000000745…`) and
/// return 6.
#[must_use]
pub fn reputation_discount(reputation: i32, price_multiplier: f32) -> i32 {
    if reputation == 0 {
        return 0;
    }
    // `-floor(rep × mult)` in vanilla's `float` domain; `floor` keeps the sign,
    // so a negative reputation floors toward −∞ exactly like `Mth.floor`.
    -((reputation as f32 * price_multiplier).floor() as i32)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use simdnbt::borrow::read_compound;
    use simdnbt::owned::{NbtCompound, NbtList, NbtTag};
    use steel_utils::UuidExt as _;

    use super::{GossipStore, GossipType, reputation_discount};

    /// Serializes an owned compound and re-reads it, the way a chunk reload does.
    fn reload(nbt: &NbtCompound) -> GossipStore {
        let mut bytes = Vec::new();
        nbt.write(&mut bytes);
        let borrowed =
            read_compound(&mut Cursor::new(&bytes)).unwrap_or_else(|e| panic!("reborrow: {e}"));
        GossipStore::from_nbt((&borrowed).into())
    }

    fn player() -> uuid::Uuid {
        uuid::Uuid::from_u128(0x5EED)
    }

    #[test]
    fn a_fresh_store_has_no_reputation() {
        let store = GossipStore::default();
        assert_eq!(store.reputation(player()), 0);
        assert_eq!(store.entries(player()).len(), 0);
        assert_eq!(store.len(), 0, "a fresh store holds no gossip");
    }

    #[test]
    fn values_clamp_to_the_vanilla_caps() {
        let mut store = GossipStore::default();
        // Vanilla stores a magnitude: 40 hits cap `MINOR_NEGATIVE` at 200.
        for _ in 0..40 {
            store.add(player(), GossipType::MinorNegative, 25);
        }
        assert_eq!(
            store
                .entries(player())
                .iter()
                .find(|entry| entry.gossip_type == GossipType::MinorNegative)
                .expect("hit gossip exists")
                .value,
            GossipType::MinorNegative.max_value()
        );
        assert_eq!(GossipType::MinorNegative.max_value(), 200);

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
        store.add(player(), GossipType::MinorNegative, 4);

        assert_eq!(store.reputation(player()), 20 * 5 + 5 - 4);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn a_cure_reaches_vanillas_125_reputation() {
        // Vanilla writes MAJOR_POSITIVE 20 (weight 5 = 100) and MINOR_POSITIVE
        // 25 (weight 1 = 25) on one cure.
        let mut store = GossipStore::default();
        store.add(player(), GossipType::MajorPositive, 20);
        store.add(player(), GossipType::MinorPositive, 25);
        assert_eq!(store.reputation(player()), 125);
    }

    #[test]
    fn a_discount_is_floored_and_keeps_the_sign() {
        assert_eq!(reputation_discount(0, 0.05), 0);
        assert_eq!(reputation_discount(100, 0.05), -5);
        assert_eq!(reputation_discount(125, 0.05), -6);
        // `floor(-1.25) = -2`, so the surcharge rounds up like vanilla.
        assert_eq!(reputation_discount(-25, 0.05), 2);
        assert_eq!(reputation_discount(-100, 0.05), 5);
        assert_eq!(reputation_discount(13, 0.05), 0);
    }

    #[test]
    fn gossip_survives_a_save_and_load_round_trip() {
        let player = player();
        let other = uuid::Uuid::from_u128(0xBEEF);
        let mut store = GossipStore::default();
        store.add(player, GossipType::MajorPositive, 20);
        store.add(player, GossipType::Trading, 7);
        store.add(other, GossipType::MinorNegative, 13);

        let mut nbt = NbtCompound::new();
        nbt.insert("Gossips", store.to_nbt());
        let reloaded = reload(&nbt);

        assert_eq!(reloaded.reputation(player), store.reputation(player));
        assert_eq!(reloaded.reputation(other), store.reputation(other));
        assert_eq!(reloaded.entries(player), store.entries(player));
        assert_eq!(reloaded.len(), 2);
    }

    #[test]
    fn unknown_gossip_names_and_missing_targets_are_skipped() {
        let mut unknown = NbtCompound::new();
        unknown.insert("Target", NbtTag::IntArray(player().to_int_array().to_vec()));
        unknown.insert("Type", NbtTag::String("not_a_gossip".into()));
        unknown.insert("Value", 4);

        let mut no_target = NbtCompound::new();
        no_target.insert("Type", NbtTag::String("trading".into()));
        no_target.insert("Value", 2);

        let mut nbt = NbtCompound::new();
        nbt.insert("Gossips", NbtList::Compound(vec![unknown, no_target]));

        let store = reload(&nbt);
        assert_eq!(store.len(), 0, "malformed entries must not create gossip");
    }

    #[test]
    fn a_null_gossip_list_yields_an_empty_store() {
        let nbt = NbtCompound::new();
        assert_eq!(reload(&nbt).len(), 0);
    }
}
