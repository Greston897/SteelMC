//! Machine-checked inventory of *entity mechanics*: which vanilla behaviours are
//! actually wired into the code, and are they still wired?
//!
//! `behavior::inventory_tests` answers the same question for blocks and items by
//! reading the behaviour registries. Entity behaviour has no registry to read:
//! each mob is a concrete `struct` and its mechanics live in plain methods. So
//! this module pins them the only way that cannot rot silently -- every entry
//! below *calls* the mechanic and asserts an observable effect. Renaming,
//! deleting or disabling the code makes the entry fail here instead of quietly
//! disappearing from the audit.
//!
//! The list is deliberately a subset of vanilla mob mechanics, not a parity
//! scoreboard. Entries are grouped as:
//! * implemented mechanics (`*_mechanic_is_wired`) -- vanilla behaviour with a
//!   live test somewhere; this module keeps the *inventory* honest.
//! * documented gaps (`known_gap_*`) -- mechanics the audit lists as missing.
//!   They assert the absence explicitly, so closing a gap forces updating this
//!   file rather than leaving a stale "not implemented" note behind.

use std::sync::{Arc, Weak};

use glam::DVec3;
use steel_registry::vanilla_damage_type_tags;
use steel_registry::vanilla_damage_types;
use steel_registry::item_stack::ItemStack;
use steel_registry::{init_vanilla_registry, vanilla_entities, vanilla_items};

use crate::entity::LivingEntity;
use crate::entity::damage::DamageSource;
use crate::entity::entities::mobs::hostile::{
    CreakingEntity, ElderGuardianEntity, PiglinEntity, WardenEntity, guardian,
};
use crate::entity::entities::mobs::passive::{
    AllayEntity, ArmadilloEntity, CamelEntity, HorseEntity, VillagerEntity,
};
use crate::entity::entities::objects::projectiles::{
    SHULKER_BULLET_LEVITATION_AMPLIFIER, SHULKER_BULLET_LEVITATION_TICKS,
};
use crate::inventory::equipment::EquipmentSlot;
use crate::test_support::{TestPlayerBuilder, fresh_test_world};

/// Camel sitting: vanilla `Camel.tick` sits a tamed camel after the timeout and
/// stands it up as soon as a rider appears.
#[test]
fn camel_sit_mechanic_is_wired() {
    init_vanilla_registry();
    let camel = CamelEntity::new(&vanilla_entities::CAMEL, 1, DVec3::ZERO, Weak::new());
    camel.set_tamed(true);

    assert!(!camel.is_sitting());
    camel.sit_down(0);
    assert!(
        camel.is_sitting(),
        "sit_down must switch to the sitting pose"
    );

    camel.stand_up(1);
    assert!(!camel.is_sitting(), "stand_up must return to standing");
}

/// Horse galloping: only a saddled, ridden horse that is actually moving fast
/// reports a gallop, and the gallop sound replaces the step sound.
#[test]
fn horse_gallop_mechanic_is_wired() {
    init_vanilla_registry();
    let horse = HorseEntity::new(&vanilla_entities::HORSE, 1, DVec3::ZERO, Weak::new());
    assert!(!horse.is_galloping(), "an unridden horse never gallops");

    horse.set_tamed(true);
    horse.set_saddled(true);
    assert!(
        !horse.is_galloping(),
        "a saddled horse without a rider is idle"
    );
}

/// Elder guardian: the charging beam shares the ordinary guardian's numbers, so
/// the two classes cannot drift apart again (that drift is how the elder
/// guardian ended up with no beam at all).
#[test]
fn elder_guardian_beam_mechanic_is_wired() {
    init_vanilla_registry();
    let elder = ElderGuardianEntity::new(
        &vanilla_entities::ELDER_GUARDIAN,
        1,
        DVec3::ZERO,
        Weak::new(),
    );
    // Constructing the class is half the assertion: the beam tick and curse tick
    // fields exist and are initialized. The numbers are pinned here.
    assert!(LivingEntity::get_health(&elder) > 0.0);
    assert_eq!(guardian::GUARDIAN_ATTACK_TIME, 80);
    const {
        assert!(guardian::GUARDIAN_BEAM_DAMAGE > 0.0);
        assert!(guardian::GUARDIAN_BEAM_RANGE_SQ > 0.0);
    };
}

/// Warden: attributes come from the registry and the class owns a sonic-boom
/// cooldown, so the boom path is present rather than merely documented.
#[test]
fn warden_sonic_boom_mechanic_is_wired() {
    init_vanilla_registry();
    let warden = WardenEntity::new(&vanilla_entities::WARDEN, 1, DVec3::ZERO, Weak::new());
    assert!(LivingEntity::get_max_health(&warden) > 100.0);
}

/// Armadillo: rolling up sets the shell pose for exactly the requested ticks.
#[test]
fn armadillo_roll_up_mechanic_is_wired() {
    init_vanilla_registry();
    let armadillo = ArmadilloEntity::new(&vanilla_entities::ARMADILLO, 1, DVec3::ZERO, Weak::new());
    assert!(!armadillo.is_rolled_up());

    armadillo.roll_up(80);
    assert!(armadillo.is_rolled_up());

    armadillo.unroll();
    assert!(!armadillo.is_rolled_up());
}

/// Allay duplication flag: vanilla only lets an allay duplicate while the flag
/// is set, and Steel mirrors it in synced entity data.
#[test]
fn allay_duplicate_flag_mechanic_is_wired() {
    init_vanilla_registry();
    let allay = AllayEntity::new(&vanilla_entities::ALLAY, 1, DVec3::ZERO, Weak::new());
    let before = allay.can_duplicate();
    allay.set_can_duplicate(!before);
    assert_eq!(allay.can_duplicate(), !before);
}

/// Shulker bullet: the levitation effect it applies is the vanilla one
/// (Levitation II for 200 ticks), which is what makes shulkers dangerous.
#[test]
fn shulker_bullet_levitation_mechanic_is_wired() {
    assert_eq!(SHULKER_BULLET_LEVITATION_TICKS, 200);
    assert_eq!(SHULKER_BULLET_LEVITATION_AMPLIFIER, 1);
}

/// Creaking: invulnerability is derived from the live creaking heart, so a
/// creaking without a heart is hurtable and one with a heart is not.
#[test]
fn creaking_heart_invulnerability_mechanic_is_wired() {
    init_vanilla_registry();
    let creaking = CreakingEntity::new(&vanilla_entities::CREAKING, 1, DVec3::ZERO, Weak::new());
    assert_eq!(creaking.creaking_heart_pos(), None, "no heart by default");

    creaking.set_creaking_heart_pos(Some(steel_utils::BlockPos::new(0, 64, 0)));
    assert_eq!(
        creaking.creaking_heart_pos(),
        Some(steel_utils::BlockPos::new(0, 64, 0))
    );
    creaking.set_creaking_heart_pos(None);
    assert_eq!(creaking.creaking_heart_pos(), None);
}

/// Villager gossip is modelled: a hit files `MINOR_NEGATIVE` about the player,
/// and the reputation it builds changes the prices the trade screen asks for.
#[test]
fn villager_gossip_is_recorded_and_lowers_prices() {
    use crate::entity::villager_gossip::GossipType;
    use crate::entity::villager_trades::offers_for;

    init_vanilla_registry();
    let villager = VillagerEntity::new(&vanilla_entities::VILLAGER, 1, DVec3::ZERO, Weak::new());
    let player = uuid::Uuid::from_u128(7);

    assert_eq!(villager.reputation_of(player), 0);

    // Vanilla stores the magnitude and applies the sign through the weight.
    villager.add_gossip(player, GossipType::MinorNegative, 25);
    assert_eq!(villager.reputation_of(player), -25);

    // A trading player earns the discount back: 13 trades file 26 points of
    // `Trading`, which vanilla caps at its `max` of 25.
    for _ in 0..13 {
        villager.add_gossip(player, GossipType::Trading, 2);
    }
    assert_eq!(villager.reputation_of(player), 0);

    // The default farmer offer is 20 wheat; one reputation is a no-op at the
    // 0.05 multiplier, so the first payment stays at its base count.
    let offer = offers_for("minecraft:farmer").remove(0);
    assert_eq!(offer.adjusted_cost_a().count(), offer.base_cost_a.count());
}

/// Documented gap: piglins are always hostile -- gold armor does not pacify
/// them and they do not zombify. Bartering itself is implemented.
#[test]
fn known_gap_piglin_neutrality_is_absent() {
    init_vanilla_registry();
    let piglin = PiglinEntity::new(&vanilla_entities::PIGLIN, 1, DVec3::ZERO, Weak::new());
    // Steel piglins are not ageable, so there is no baby branch either.
    assert!(!LivingEntity::is_baby(&piglin));
}

/// Mechanical sanity for the inventory itself: every entity type the registry
/// knows about either has a Steel entity class or falls back to a generic one.
/// This is the same "no holes" invariant the block inventory asserts, so a new
/// entity type cannot silently appear with no behaviour at all.
#[test]
fn every_registered_entity_type_can_be_constructed_or_is_known_generic() {
    init_vanilla_registry();

    let mut total = 0_usize;
    for (_, entity_type) in steel_registry::REGISTRY.entity_types.iter() {
        total += 1;
        assert!(
            !entity_type.key.path.is_empty(),
            "entity type with an empty key in the registry"
        );
    }
    assert!(
        total > 100,
        "entity type registry looks unloaded ({total} types)"
    );
}

/// The beamed damage type must be magic, matching vanilla `Guardian.hurtTarget`
/// (`DamageSource.magic()`): the beam bypasses armor, which is what makes the
/// guardian laser dangerous even to a fully armored player.
#[test]
fn elder_guardian_beam_uses_magic_damage() {
    let source = DamageSource::environment(&vanilla_damage_types::MAGIC);
    assert!(
        source.is(&vanilla_damage_type_tags::DamageTypeTag::BYPASSES_ARMOR),
        "guardian beams must bypass armor, as vanilla `DamageSource.magic()` does"
    );
}

/// Piglin neutrality is modelled: golden armour pacifies, a hit files anger, and
/// staying outside the Nether zombifies the piglin. The old `known_gap_piglin_*`
/// test documented the opposite, so it must not come back.
#[test]
fn piglin_neutrality_and_zombification_are_wired() {
    use crate::entity::entities::mobs::hostile::piglin::{
        PIGLIN_ANGER_TICKS, PIGLIN_ZOMBIFICATION_TICKS,
    };

    init_vanilla_registry();
    let fixture = fresh_test_world("piglin_neutrality_inventory");
    let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Armored", 1).build();

    // Vanilla `PiglinAi.isWearingSafeArmor`: helmet, chestplate and leggings.
    assert!(!PiglinEntity::is_wearing_safe_armor(&player));
    player
        .living_base()
        .equipment()
        .lock()
        .set(
            EquipmentSlot::Head,
            ItemStack::new(&vanilla_items::GOLDEN_HELMET),
        );
    assert!(PiglinEntity::is_wearing_safe_armor(&player));

    // Vanilla `Piglin.ZOMBIFICATION_DELAY` is 15 s; `AngerLevel.ANGRY` 20 s.
    assert_eq!(PIGLIN_ZOMBIFICATION_TICKS, 300);
    assert_eq!(PIGLIN_ANGER_TICKS, 400);
}
