//! Spawner `SpawnData` and its optional light and equipment rules.

use simdnbt::borrow::NbtCompound as NbtCompoundView;
use simdnbt::borrow::NbtTag as BorrowedNbtTag;
use simdnbt::owned::NbtCompound;
use steel_utils::nbt::NbtNumeric;
use steel_utils::{BlockPos, Identifier};

use crate::chunk::light::{LightLayer, MAX_LIGHT_LEVEL};
use crate::inventory::equipment::EquipmentSlot;
use crate::world::World;

/// Inclusive light range used by custom spawner rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightRange {
    /// Lowest allowed light level.
    pub min: i32,
    /// Highest allowed light level.
    pub max: i32,
}

impl LightRange {
    pub(super) const DEFAULT: Self = Self {
        min: 0,
        max: MAX_LIGHT_LEVEL as i32,
    };
    fn from_nbt(tag: Option<BorrowedNbtTag<'_, '_>>) -> Option<Self> {
        let Some(tag) = tag else {
            return Some(Self::DEFAULT);
        };
        // Vanilla's inclusive-range codec accepts one integer or a compound;
        // lists and NBT arrays are not alternative spellings of this codec.
        let (min, max) = if let Some(value) = tag.codec_i32() {
            (value, value)
        } else if let Some(compound) = tag.compound() {
            let optional_bound = |key: &str, default: i32| {
                compound
                    .get(key)
                    .map_or(Some(default), |tag| tag.codec_i32())
            };
            (
                optional_bound("min_inclusive", Self::DEFAULT.min)?,
                optional_bound("max_inclusive", Self::DEFAULT.max)?,
            )
        } else {
            return None;
        };
        (min >= Self::DEFAULT.min && max <= Self::DEFAULT.max && min <= max)
            .then_some(Self { min, max })
    }

    fn to_nbt(self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.insert("min_inclusive", self.min);
        nbt.insert("max_inclusive", self.max);
        nbt
    }

    /// Returns whether `value` is in this range.
    #[must_use]
    pub const fn contains(self, value: u8) -> bool {
        value as i32 >= self.min && value as i32 <= self.max
    }
}

/// Optional light restrictions stored in a spawner's `SpawnData`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomSpawnRules {
    /// Allowed block light range.
    pub block_light_limit: LightRange,
    /// Allowed sky light range.
    pub sky_light_limit: LightRange,
}

impl CustomSpawnRules {
    pub(super) fn from_nbt(nbt: &NbtCompoundView<'_, '_>) -> Option<Self> {
        Some(Self {
            block_light_limit: LightRange::from_nbt(nbt.get("block_light_limit"))?,
            sky_light_limit: LightRange::from_nbt(nbt.get("sky_light_limit"))?,
        })
    }

    fn to_nbt(self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.insert("block_light_limit", self.block_light_limit.to_nbt());
        nbt.insert("sky_light_limit", self.sky_light_limit.to_nbt());
        nbt
    }

    /// Returns whether the world lighting at `pos` satisfies this rule.
    #[must_use]
    pub fn is_valid_position(&self, world: &World, pos: BlockPos) -> bool {
        self.block_light_limit
            .contains(world.light_value_at(LightLayer::Block, pos))
            && self
                .sky_light_limit
                .contains(world.effective_sky_brightness(pos))
    }
}

/// Equipment loot-table configuration attached to spawner data.
#[derive(Debug, Clone, PartialEq)]
pub struct EquipmentTable {
    /// Loot table used to roll the spawned mob's equipment.
    pub loot_table: Identifier,
    /// Per-slot drop chances for the rolled equipment.
    pub slot_drop_chances: Vec<(EquipmentSlot, f32)>,
}

impl EquipmentTable {
    fn from_nbt(nbt: &NbtCompoundView<'_, '_>) -> Option<Self> {
        let loot_table = nbt.string("loot_table")?.to_str().parse().ok()?;
        let mut slot_drop_chances = Vec::new();
        match nbt.get("slot_drop_chances") {
            Some(tag) if tag.codec_f32().is_some() => {
                let chance = tag.codec_f32()?;
                for slot in EquipmentSlot::ALL {
                    slot_drop_chances.push((slot, chance));
                }
            }
            Some(tag) => {
                for (name, value) in tag.compound().iter().flat_map(NbtCompoundView::iter) {
                    let name = name.to_str();
                    let Some(slot) = EquipmentSlot::by_name(name.as_ref()) else {
                        continue;
                    };
                    let Some(chance) = value.codec_f32() else {
                        continue;
                    };
                    slot_drop_chances.push((slot, chance));
                }
            }
            None => {}
        }

        Some(Self {
            loot_table,
            slot_drop_chances,
        })
    }

    fn to_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.insert("loot_table", self.loot_table.to_string());
        if !self.slot_drop_chances.is_empty() {
            let all_slots = EquipmentSlot::ALL;
            let scalar = self.slot_drop_chances.len() == all_slots.len()
                && all_slots.iter().all(|slot| {
                    self.slot_drop_chances
                        .iter()
                        .find(|(entry_slot, _)| entry_slot == slot)
                        .is_some_and(|(_, chance)| {
                            self.slot_drop_chances
                                .first()
                                .is_some_and(|(_, first)| chance.to_bits() == first.to_bits())
                        })
                });
            if scalar {
                if let Some((_, chance)) = self.slot_drop_chances.first() {
                    nbt.insert("slot_drop_chances", *chance);
                }
            } else {
                let mut chances = NbtCompound::new();
                for (slot, chance) in &self.slot_drop_chances {
                    chances.insert(slot.name(), *chance);
                }
                nbt.insert("slot_drop_chances", chances);
            }
        }
        nbt
    }

    /// Returns the configured drop chance for a slot, if one was supplied.
    #[must_use]
    pub fn drop_chance(&self, slot: EquipmentSlot) -> Option<f32> {
        self.slot_drop_chances
            .iter()
            .find(|(entry_slot, _)| *entry_slot == slot)
            .map(|(_, chance)| *chance)
    }
}

/// One weighted `SpawnPotentials` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct WeightedSpawnData {
    /// Relative selection weight of this entry.
    pub weight: i32,
    /// Spawn data used when this entry is selected.
    pub data: SpawnData,
}

/// Entity and optional rules used by a spawner.
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnData {
    /// Entity NBT, including its `id`.
    pub entity_to_spawn: NbtCompound,
    /// Optional light restrictions for the spawn position.
    pub custom_spawn_rules: Option<CustomSpawnRules>,
    /// Optional equipment loot table for the spawned mob.
    pub equipment: Option<EquipmentTable>,
}

impl Default for SpawnData {
    fn default() -> Self {
        Self {
            entity_to_spawn: NbtCompound::new(),
            custom_spawn_rules: None,
            equipment: None,
        }
    }
}

impl SpawnData {
    pub(super) fn from_nbt(nbt: &NbtCompoundView<'_, '_>) -> Option<Self> {
        let mut entity_to_spawn = nbt.compound("entity")?.to_owned();
        normalize_entity_id(&mut entity_to_spawn);
        let custom_spawn_rules = nbt
            .compound("custom_spawn_rules")
            .and_then(|rules| CustomSpawnRules::from_nbt(&rules));
        let equipment = nbt
            .compound("equipment")
            .and_then(|equipment| EquipmentTable::from_nbt(&equipment));
        Some(Self {
            entity_to_spawn,
            custom_spawn_rules,
            equipment,
        })
    }

    pub(super) fn to_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.insert("entity", self.entity_to_spawn.clone());
        if let Some(rules) = self.custom_spawn_rules {
            nbt.insert("custom_spawn_rules", rules.to_nbt());
        }
        if let Some(equipment) = &self.equipment {
            nbt.insert("equipment", equipment.to_nbt());
        }
        nbt
    }
}

fn normalize_entity_id(entity: &mut NbtCompound) {
    let id = entity
        .string("id")
        .and_then(|id| id.to_str().parse::<Identifier>().ok());
    while entity.remove("id").is_some() {}
    if let Some(id) = id {
        entity.insert("id", id.to_string());
    }
}
