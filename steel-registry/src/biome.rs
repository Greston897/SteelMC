use std::sync::OnceLock;

use rustc_hash::FxHashMap;
use simdnbt::ToNbtTag;
use simdnbt::owned::NbtTag;
use steel_utils::Identifier;

use crate::TaggedRegistryExt;
use crate::sound_event::SoundEventRef;
use crate::{REGISTRY, RegistryTags};

#[derive(Debug)]
pub struct Biome {
    pub key: Identifier,
    pub has_precipitation: bool,
    pub temperature: f32,
    pub downfall: f32,
    pub temperature_modifier: TemperatureModifier,
    pub effects: BiomeEffects,
    pub creature_spawn_probability: f32,
    pub spawners: FxHashMap<String, Vec<SpawnerData>>,
    pub spawn_costs: FxHashMap<Identifier, SpawnCost>,
    pub carvers: Vec<Identifier>,
    pub features: Vec<Vec<Identifier>>,
    /// Syncable-only `attributes` map (JSON object string, filtered at build
    /// time to `.syncable()` environment attributes) for `Biome.NETWORK_CODEC`.
    pub network_attributes_json: &'static str,
    /// Cached registry ID, set during registration for O(1) lookup on hot paths.
    pub id: OnceLock<usize>,
}

impl Biome {
    /// Returns `true` if this biome is tagged with the given tag.
    pub fn has_tag(&'static self, tag: &Identifier) -> bool {
        REGISTRY.biomes.is_in_tag(self, tag)
    }
}

#[derive(Debug)]
pub struct BiomeEffects {
    pub fog_color: i32,
    pub sky_color: i32,
    pub water_color: i32,
    pub water_fog_color: i32,
    pub foliage_color: Option<i32>,
    pub grass_color: Option<i32>,
    pub dry_foliage_color: Option<i32>,
    pub grass_color_modifier: GrassColorModifier,
    pub music: Option<Vec<WeightedMusic>>,
    pub ambient_sound: Option<SoundEventRef>,
    pub additions_sound: Option<AdditionsSound>,
    pub mood_sound: Option<MoodSound>,
    pub particle: Option<Particle>,
}

#[derive(Debug)]
pub struct SpawnerData {
    pub entity_type: Identifier,
    pub weight: i32,
    pub min_count: i32,
    pub max_count: i32,
}

#[derive(Debug)]
pub struct SpawnCost {
    pub energy_budget: f64,
    pub charge: f64,
}

#[derive(Debug, Default)]
pub enum TemperatureModifier {
    #[default]
    None,
    Frozen,
}

#[derive(Debug)]
pub enum GrassColorModifier {
    None,
    DarkForest,
    Swamp,
}

#[derive(Debug)]
pub struct WeightedMusic {
    pub data: Music,
    pub weight: i32,
}

#[derive(Debug)]
pub struct Music {
    pub replace_current_music: bool,
    pub max_delay: i32,
    pub min_delay: i32,
    pub sound: SoundEventRef,
}

#[derive(Debug)]
pub struct AdditionsSound {
    pub sound: SoundEventRef,
    pub tick_chance: f64,
}

#[derive(Debug)]
pub struct MoodSound {
    pub sound: SoundEventRef,
    pub tick_delay: i32,
    pub block_search_extent: i32,
    pub offset: f64,
}

#[derive(Debug)]
pub struct Particle {
    pub options: ParticleOptions,
    pub probability: f32,
}

#[derive(Debug)]
pub struct ParticleOptions {
    pub particle_type: Identifier,
}

impl Biome {
    /// Vanilla MC 26.3 `Biome.NETWORK_CODEC`:
    /// `{has_precipitation, temperature, temperature_modifier?, downfall,
    /// effects: {water_color, foliage_color?, dry_foliage_color?,
    /// grass_color?, grass_color_modifier?}, attributes?}`.
    ///
    /// Spawners, spawn costs, carvers, features, and non-synced effect fields
    /// (`fog_color`, `sky_color`, music, sounds, particles, ...) are
    /// server-only and never sent — a vanilla 26.3 client rejects them.
    #[must_use]
    pub fn to_network_nbt(&self) -> NbtTag {
        use simdnbt::owned::NbtCompound;
        let mut compound = NbtCompound::new();
        compound.insert("has_precipitation", self.has_precipitation);
        compound.insert("temperature", self.temperature);
        if matches!(self.temperature_modifier, TemperatureModifier::Frozen) {
            compound.insert("temperature_modifier", "frozen");
        }
        compound.insert("downfall", self.downfall);

        // Effects (network subset only)
        let mut effects = NbtCompound::new();
        effects.insert("water_color", self.effects.water_color);
        if let Some(fc) = self.effects.foliage_color {
            effects.insert("foliage_color", fc);
        }
        if let Some(dfc) = self.effects.dry_foliage_color {
            effects.insert("dry_foliage_color", dfc);
        }
        if let Some(gc) = self.effects.grass_color {
            effects.insert("grass_color", gc);
        }
        match self.effects.grass_color_modifier {
            GrassColorModifier::None => {}
            GrassColorModifier::DarkForest => {
                effects.insert("grass_color_modifier", "dark_forest");
            }
            GrassColorModifier::Swamp => {
                effects.insert("grass_color_modifier", "swamp");
            }
        }
        compound.insert("effects", NbtTag::Compound(effects));

        // Syncable environment attributes (pre-filtered JSON from the build script).
        if !self.network_attributes_json.is_empty()
            && self.network_attributes_json != "{}"
            && let Ok(value) =
                serde_json::from_str::<serde_json::Value>(self.network_attributes_json)
            && let Ok(NbtTag::Compound(attributes)) = steel_utils::nbt::json_to_nbt(&value)
            && !attributes.is_empty()
        {
            compound.insert("attributes", NbtTag::Compound(attributes));
        }

        NbtTag::Compound(compound)
    }

    /// Full direct codec including server-only fields (`temperature_modifier`
    /// when `none`, full `effects`, `carvers`, `features`) and the 26.3
    /// `gameplay/natural_mob_spawns` / `gameplay/creature_world_gen_spawn_probability`
    /// environment attributes. Used for persistence and datapack round-trips —
    /// never sent on the wire.
    #[must_use]
    pub fn to_direct_nbt_tag(&self) -> NbtTag {
        use simdnbt::owned::{NbtCompound, NbtList};
        let mut compound = NbtCompound::new();
        compound.insert("has_precipitation", self.has_precipitation);
        compound.insert("temperature", self.temperature);
        compound.insert("downfall", self.downfall);
        compound.insert(
            "temperature_modifier",
            match self.temperature_modifier {
                TemperatureModifier::None => "none",
                TemperatureModifier::Frozen => "frozen",
            },
        );

        // Effects (full direct form)
        let mut effects = NbtCompound::new();
        effects.insert("fog_color", self.effects.fog_color);
        effects.insert("sky_color", self.effects.sky_color);
        effects.insert("water_color", self.effects.water_color);
        effects.insert("water_fog_color", self.effects.water_fog_color);
        if let Some(fc) = self.effects.foliage_color {
            effects.insert("foliage_color", fc);
        }
        if let Some(gc) = self.effects.grass_color {
            effects.insert("grass_color", gc);
        }
        if let Some(dfc) = self.effects.dry_foliage_color {
            effects.insert("dry_foliage_color", dfc);
        }
        match self.effects.grass_color_modifier {
            GrassColorModifier::None => {}
            GrassColorModifier::DarkForest => {
                effects.insert("grass_color_modifier", "dark_forest");
            }
            GrassColorModifier::Swamp => {
                effects.insert("grass_color_modifier", "swamp");
            }
        }
        if let Some(ambient_sound) = &self.effects.ambient_sound {
            let s = ambient_sound.key.to_string();
            effects.insert("ambient_sound", s.as_str());
        }
        if let Some(additions) = &self.effects.additions_sound {
            let mut a = NbtCompound::new();
            let s = additions.sound.key.to_string();
            a.insert("sound", s.as_str());
            a.insert("tick_chance", additions.tick_chance);
            effects.insert("additions_sound", NbtTag::Compound(a));
        }
        if let Some(mood) = &self.effects.mood_sound {
            let mut m = NbtCompound::new();
            let s = mood.sound.key.to_string();
            m.insert("sound", s.as_str());
            m.insert("tick_delay", mood.tick_delay);
            m.insert("block_search_extent", mood.block_search_extent);
            m.insert("offset", mood.offset);
            effects.insert("mood_sound", NbtTag::Compound(m));
        }
        if let Some(particle) = &self.effects.particle {
            let mut p = NbtCompound::new();
            let mut opts = NbtCompound::new();
            let s = particle.options.particle_type.to_string();
            opts.insert("type", s.as_str());
            p.insert("options", NbtTag::Compound(opts));
            p.insert("probability", particle.probability);
            effects.insert("particle", NbtTag::Compound(p));
        }
        if let Some(music_list) = &self.effects.music {
            let music_nbt: Vec<NbtCompound> = music_list
                .iter()
                .map(|wm| {
                    let mut wmc = NbtCompound::new();
                    let mut data = NbtCompound::new();
                    data.insert("replace_current_music", wm.data.replace_current_music);
                    data.insert("max_delay", wm.data.max_delay);
                    data.insert("min_delay", wm.data.min_delay);
                    let s = wm.data.sound.key.to_string();
                    data.insert("sound", s.as_str());
                    wmc.insert("data", NbtTag::Compound(data));
                    wmc.insert("weight", wm.weight);
                    wmc
                })
                .collect();
            effects.insert("music", NbtTag::List(NbtList::Compound(music_nbt)));
        }
        compound.insert("effects", NbtTag::Compound(effects));

        // 26.3 moved natural spawns, their costs and initial-creature probability
        // out of the top-level biome object into environment attributes.
        let mut attributes = if !self.network_attributes_json.is_empty()
            && self.network_attributes_json != "{}"
            && let Ok(value) =
                serde_json::from_str::<serde_json::Value>(self.network_attributes_json)
            && let Ok(NbtTag::Compound(attributes)) = steel_utils::nbt::json_to_nbt(&value)
        {
            attributes
        } else {
            NbtCompound::new()
        };

        let mut spawns_by_category = NbtCompound::new();
        for (category, entries) in &self.spawners {
            let category_entries: Vec<NbtCompound> = entries
                .iter()
                .map(|sd| {
                    let mut entry = NbtCompound::new();
                    let entity_type = sd.entity_type.to_string();
                    entry.insert("type", entity_type.as_str());
                    entry.insert("weight", sd.weight);
                    if sd.min_count == sd.max_count {
                        entry.insert("count", sd.min_count);
                    } else {
                        let mut count = NbtCompound::new();
                        count.insert("type", "minecraft:uniform");
                        count.insert("min_inclusive", sd.min_count);
                        count.insert("max_inclusive", sd.max_count);
                        entry.insert("count", NbtTag::Compound(count));
                    }
                    entry
                })
                .collect();
            spawns_by_category.insert(
                category.as_str(),
                NbtTag::List(NbtList::Compound(category_entries)),
            );
        }

        let mut spawn_costs = NbtCompound::new();
        for (entity_type, cost) in &self.spawn_costs {
            let mut cost_compound = NbtCompound::new();
            cost_compound.insert("charge", cost.charge);
            cost_compound.insert("energy_budget", cost.energy_budget);
            let entity_type = entity_type.to_string();
            spawn_costs.insert(entity_type.as_str(), NbtTag::Compound(cost_compound));
        }

        let mut spawn_settings = NbtCompound::new();
        spawn_settings.insert("spawns_by_category", NbtTag::Compound(spawns_by_category));
        spawn_settings.insert("spawn_costs", NbtTag::Compound(spawn_costs));
        let mut natural_mob_spawns = NbtCompound::new();
        natural_mob_spawns.insert("modifier", "overlay");
        natural_mob_spawns.insert("argument", NbtTag::Compound(spawn_settings));
        attributes.insert(
            "minecraft:gameplay/natural_mob_spawns",
            NbtTag::Compound(natural_mob_spawns),
        );
        // The vanilla attribute default is 0.1; the five biomes overriding it
        // in 26.3 all have a lower explicit value.
        if self.creature_spawn_probability.to_bits() != 0.1_f32.to_bits() {
            attributes.insert(
                "minecraft:gameplay/creature_world_gen_spawn_probability",
                NbtTag::Float(self.creature_spawn_probability),
            );
        }
        compound.insert("attributes", NbtTag::Compound(attributes));

        // Carvers (all treated as "air" step)
        let mut carvers_compound = NbtCompound::new();
        let air_carvers: Vec<String> = self
            .carvers
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        carvers_compound.insert("air", NbtTag::List(NbtList::from(air_carvers)));
        compound.insert("carvers", NbtTag::Compound(carvers_compound));

        // Features (list of lists)
        let features_nbt: Vec<NbtList> = self
            .features
            .iter()
            .map(|step| {
                let step_strings: Vec<String> =
                    step.iter().map(std::string::ToString::to_string).collect();
                NbtList::from(step_strings)
            })
            .collect();
        compound.insert("features", NbtTag::List(NbtList::List(features_nbt)));

        NbtTag::Compound(compound)
    }
}

impl ToNbtTag for &Biome {
    fn to_nbt_tag(self) -> NbtTag {
        self.to_network_nbt()
    }
}

pub type BiomeRef = &'static Biome;

pub struct BiomeRegistry {
    biomes_by_id: Vec<BiomeRef>,
    biomes_by_key: FxHashMap<Identifier, usize>,
    tags: RegistryTags,
    allows_registering: bool,
}

impl BiomeRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            biomes_by_id: Vec::new(),
            biomes_by_key: FxHashMap::default(),
            tags: RegistryTags::default(),
            allows_registering: true,
        }
    }
}

impl BiomeRegistry {
    pub fn register(&mut self, entry: BiomeRef) -> usize {
        assert!(
            self.allows_registering,
            "Cannot register Biome after registry has been frozen"
        );
        let id = self.biomes_by_id.len();
        let cached = entry.id.get_or_init(|| id);
        assert_eq!(*cached, id, "biome registered with conflicting id");
        self.biomes_by_id.push(entry);
        self.biomes_by_key.insert(entry.key.clone(), id);
        id
    }

    pub fn iter(&self) -> impl Iterator<Item = (usize, BiomeRef)> + '_ {
        self.biomes_by_id
            .iter()
            .enumerate()
            .map(|(id, &entry)| (id, entry))
    }
}

impl Default for BiomeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

crate::impl_registry_ext!(BiomeRegistry, Biome, biomes_by_id, biomes_by_key);
crate::impl_tagged_registry!(BiomeRegistry, biomes_by_key, "biome");

crate::impl_registry_entry_eq!(Biome);

impl crate::RegistryEntry for Biome {
    fn key(&self) -> &Identifier {
        &self.key
    }

    fn try_id(&self) -> Option<usize> {
        self.id.get().copied()
    }
}
