//! Potion-API — `org.bukkit.potion.PotionEffect`, `PotionEffectType`, `PotionData`.
//! Paper добавляет `PotionEffectTypeCategory`, Steel повторяет 1:1.
//! Отличие от `effect.rs`: здесь `PotionEffect` как на игроке, с `PotionData` для зелий.

use steel_utils::Identifier;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PotionEffectCategory { Beneficial, Harmful, Neutral }

#[derive(Debug, Clone)]
pub struct PotionEffectType {
    pub key: Identifier,
    pub category: PotionEffectCategory,
    pub color: u32,
    pub instant: bool,
}

impl PotionEffectType {
    pub fn new(key: Identifier, category: PotionEffectCategory, color: u32) -> Self { Self { key, category, color, instant: false } }
    pub fn instant(mut self, v: bool) -> Self { self.instant = v; self }
}

#[derive(Debug, Clone)]
pub struct PotionEffect {
    pub ty: Identifier,
    pub duration: i32,
    pub amplifier: i32,
    pub ambient: bool,
    pub particles: bool,
    pub icon: bool,
}

impl PotionEffect {
    pub fn new(ty: Identifier, duration: i32, amplifier: i32) -> Self {
        Self { ty, duration, amplifier, ambient: false, particles: true, icon: true }
    }
    pub fn ambient(mut self, v: bool) -> Self { self.ambient = v; self }
    pub fn with_particles(mut self, v: bool) -> Self { self.particles = v; self }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PotionType { Water, Mundane, Thick, Awkward, NightVision, Invisibility, Jump, FireResistance, Speed, Slowness, WaterBreathing, InstantHeal, InstantDamage, Poison, Regeneration, Strength, Weakness, Luck, TurtleMaster, SlowFalling, Custom }

#[derive(Debug, Clone)]
pub struct PotionData {
    pub ty: PotionType,
    pub extended: bool,
    pub upgraded: bool,
}

impl PotionData {
    pub fn new(ty: PotionType) -> Self { Self { ty, extended: false, upgraded: false } }
}

pub trait PotionHandler: Send + Sync + 'static {
    fn on_effect_add(&self, entity: i32, effect: &PotionEffect) -> bool { let _ = (entity, effect); true }
    fn on_effect_remove(&self, entity: i32, ty: &Identifier) -> bool { let _ = (entity, ty); true }
    fn on_drink(&self, player: uuid::Uuid, data: &PotionData) -> bool { let _ = (player, data); true }
}
