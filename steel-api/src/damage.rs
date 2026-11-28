//! Damage-API — `org.bukkit.damage` + `DamageSource` (1.20+).
//! Ваниль хранит `damage_type` registry, Paper даёт `EntityDamageEvent#getDamageSource()`.
//! Steel повторяет 1:1.

use steel_utils::Identifier;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DamageScaling { Never, WhenCausedByLivingNonPlayer, Always }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DamageEffects { Hurt, Thorns, Drowning, Burning, Poking, Freezing }

#[derive(Debug, Clone)]
pub struct DamageType {
    pub key: Identifier,
    pub scaling: DamageScaling,
    pub effects: DamageEffects,
    pub exhaustion: f32,
}

impl DamageType {
    pub fn new(key: Identifier, scaling: DamageScaling, effects: DamageEffects) -> Self {
        Self { key, scaling, effects, exhaustion: 0.1 }
    }
}

#[derive(Debug, Clone)]
pub struct DamageSource {
    pub ty: Identifier,
    pub causing_entity: Option<i32>,
    pub direct_entity: Option<i32>,
    pub position: Option<glam::DVec3>,
}

impl DamageSource {
    pub fn generic(ty: Identifier) -> Self { Self { ty, causing_entity: None, direct_entity: None, position: None } }
    pub fn mob_attack(attacker: i32) -> Self {
        Self { ty: Identifier::new_static("minecraft", "mob_attack"), causing_entity: Some(attacker), direct_entity: Some(attacker), position: None }
    }
    pub fn player_attack(attacker: i32) -> Self {
        Self { ty: Identifier::new_static("minecraft", "player_attack"), causing_entity: Some(attacker), direct_entity: Some(attacker), position: None }
    }
    pub fn with_position(mut self, pos: glam::DVec3) -> Self { self.position = Some(pos); self }
}

pub trait DamageHandler: Send + Sync + 'static {
    fn on_damage(&self, entity: i32, source: &DamageSource, amount: f32) -> f32 { let _ = (entity, source); amount }
}
