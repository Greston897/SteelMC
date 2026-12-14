//! Registered block dispatch and scheduled-tick integration, not helper-only tests.
use super::*;
use crate::behavior::PlacementOrientation;
use crate::block_entity::BlockEntity as _;
use crate::bootstrap::init_globals;
use crate::chunk::chunk_holder::TickingReadiness::EntityTicking;
use crate::chunk::chunk_ticket_manager::ChunkTicketLevel;
use crate::inventory::container::{Container as _, SimpleContainer};
use crate::test_support::{TestWorld, fresh_test_world, insert_ready_full_chunk, tick_test_world};
use simdnbt::owned::NbtCompound;
use steel_registry::ItemStackTemplate;
use steel_registry::data_components::ItemContainerContents;
use steel_registry::data_components::components::{BlockEntityData, CustomData, PotDecorations};
use steel_registry::data_components::vanilla_components::{BLOCK_ENTITY_DATA, CONTAINER};
use steel_registry::vanilla_blocks;
use steel_registry::vanilla_enchantments::SILK_TOUCH;
use steel_registry::vanilla_game_rules::TNT_EXPLODES;
use steel_utils::{BlockLocalAabb, ChunkPos};

const SOURCE: BlockPos = BlockPos::new(8, 64, 8);
const TARGET: BlockPos = BlockPos::new(9, 64, 8);

fn fixture(name: &str, stack: ItemStack) -> (TestWorld, ContainerRef) {
    init_globals();
    let fixture = fresh_test_world(name);
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(SOURCE));
    world.set_block(
        SOURCE,
        vanilla_blocks::DISPENSER
            .default_state()
            .set_value(&BlockStateProperties::FACING, Direction::East),
        UpdateFlags::UPDATE_ALL,
    );
    let container = world
        .get_block_entity(SOURCE)
        .expect("the block entity should exist")
        .container_ref()
        .expect("the container should be present");
    container.lock().set_item(0, stack);
    (fixture, container)
}

fn pulse(world: &Arc<World>) {
    world.set_block(
        SOURCE.above(),
        vanilla_blocks::REDSTONE_BLOCK.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    for tick in 0..3 {
        tick_test_world(world, tick, true);
    }
    tick_test_world(world, 3, true);
}

#[test]
fn dispenser_keeps_brush_when_no_armadillo_is_present() {
    let (fixture, container) = fixture(
        "dispenser_brush_without_armadillo",
        ItemStack::new(&vanilla_items::BRUSH),
    );
    fixture.world.set_block(
        TARGET.below(),
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    fixture.world.set_block(
        TARGET,
        vanilla_blocks::SUSPICIOUS_SAND.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    pulse(&fixture.world);
    let guard = container.lock();
    assert_eq!(guard.get_item(0).item(), &*vanilla_items::BRUSH);
    assert_eq!(guard.get_item(0).count(), 1);
    assert_eq!(
        fixture.world.get_block_state(TARGET).get_block(),
        &vanilla_blocks::SUSPICIOUS_SAND
    );
}

#[test]
fn dispenser_brushes_an_adult_armadillo() {
    use crate::entity::entities::mobs::passive::ArmadilloEntity;
    use crate::entity::next_entity_id;
    use steel_registry::data_components::vanilla_components::DAMAGE;

    let (fixture, container) = fixture(
        "dispenser_brush_armadillo",
        ItemStack::new(&vanilla_items::BRUSH),
    );
    let world = &fixture.world;
    let armadillo = Arc::new(ArmadilloEntity::new(
        &vanilla_entities::ARMADILLO,
        next_entity_id(),
        DVec3::new(9.5, 64.0, 8.5),
        Arc::downgrade(world),
    ));
    world.try_add_entity(armadillo).expect("add armadillo");
    // Exercise the dispenser directly so the mob cannot wander before the pulse.
    assert!(dispense_from(world, SOURCE, world.get_block_state(SOURCE)));
    assert_eq!(container.lock().get_item(0).get(DAMAGE).copied(), Some(16));
    let drops = world.get_entities_in_aabb(&steel_utils::WorldAabb::new(
        9.0, 63.0, 8.0, 10.0, 66.0, 9.0,
    ));
    assert!(drops.iter().any(|entity| {
        entity
            .as_ref()
            .downcast_ref::<ItemEntity>()
            .is_some_and(|item| item.get_item().item() == &*vanilla_items::ARMADILLO_SCUTE)
    }));
}

#[test]
fn powered_dispenser_grows_wheat_and_consumes_exactly_one_bone_meal() {
    let (fixture, container) = fixture(
        "dispenser_bonemeal_wheat",
        ItemStack::with_count(&vanilla_items::BONE_MEAL, 3),
    );
    let world = &fixture.world;
    world.set_block(
        TARGET.below(),
        vanilla_blocks::FARMLAND.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    world.set_block(
        TARGET,
        vanilla_blocks::WHEAT.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    pulse(world);
    assert!(
        world
            .get_block_state(TARGET)
            .get_value(&BlockStateProperties::AGE_7)
            > 0
    );
    assert_eq!(container.lock().get_item(0).count(), 2);
}

#[test]
fn failed_bone_meal_dispense_keeps_inventory_intact() {
    let (fixture, container) = fixture(
        "dispenser_bonemeal_invalid",
        ItemStack::with_count(&vanilla_items::BONE_MEAL, 3),
    );
    pulse(&fixture.world);
    assert_eq!(container.lock().get_item(0).count(), 3);
}

#[test]
fn bottles_fill_from_source_flowing_water_and_waterlogged_blocks_without_draining() {
    use steel_registry::data_components::vanilla_components::POTION_CONTENTS;
    let targets = [
        vanilla_blocks::WATER.default_state(),
        vanilla_blocks::WATER
            .default_state()
            .set_value(&BlockStateProperties::LEVEL, 3),
        vanilla_blocks::OAK_SLAB
            .default_state()
            .set_value(&BlockStateProperties::WATERLOGGED, true),
    ];
    for target in targets {
        let (fixture, container) = fixture(
            "dispenser_bottle_water",
            ItemStack::new(&vanilla_items::GLASS_BOTTLE),
        );
        let world = &fixture.world;
        world.set_block(
            TARGET.below(),
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        world.set_block(TARGET, target, UpdateFlags::UPDATE_ALL);
        pulse(world);
        let filled = container.lock().get_item(0).clone();
        assert!(filled.is(&vanilla_items::POTION));
        assert!(filled.get(POTION_CONTENTS).is_some());
        assert_eq!(world.get_block_state(TARGET), target);
    }
}

#[test]
fn bottle_collects_honey_resets_hive_and_stores_stack_remainder() {
    let (fixture, container) = fixture(
        "dispenser_bottle_honey",
        ItemStack::with_count(&vanilla_items::GLASS_BOTTLE, 2),
    );
    let world = &fixture.world;
    world.set_block(
        TARGET,
        vanilla_blocks::BEEHIVE
            .default_state()
            .set_value(&BlockStateProperties::LEVEL_HONEY, 5),
        UpdateFlags::UPDATE_ALL,
    );
    pulse(world);
    assert_eq!(
        world
            .get_block_state(TARGET)
            .get_value(&BlockStateProperties::LEVEL_HONEY),
        0
    );
    assert!(
        container
            .lock()
            .get_item(0)
            .is(&vanilla_items::GLASS_BOTTLE)
    );
    assert_eq!(container.lock().get_item(0).count(), 1);
    assert!(
        container
            .lock()
            .get_item(1)
            .is(&vanilla_items::HONEY_BOTTLE)
    );
    assert_eq!(container.lock().get_item(1).count(), 1);
}

#[test]
fn dispenser_flint_lights_candles_cakes_campfires_and_always_wears_on_blocked_targets() {
    use steel_registry::data_components::vanilla_components::DAMAGE;
    let targets = [
        vanilla_blocks::CANDLE.default_state(),
        vanilla_blocks::CANDLE_CAKE.default_state(),
        vanilla_blocks::CAMPFIRE
            .default_state()
            .set_value(&BlockStateProperties::LIT, false),
        vanilla_blocks::SOUL_CAMPFIRE
            .default_state()
            .set_value(&BlockStateProperties::LIT, false),
        vanilla_blocks::CANDLE
            .default_state()
            .set_value(&BlockStateProperties::WATERLOGGED, true),
        vanilla_blocks::STONE.default_state(),
    ];
    for (index, target) in targets.into_iter().enumerate() {
        let (fixture, container) = fixture(
            "dispenser_flint_targets",
            ItemStack::new(&vanilla_items::FLINT_AND_STEEL),
        );
        let world = &fixture.world;
        world.set_block(
            TARGET.below(),
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        world.set_block(TARGET, target, UpdateFlags::UPDATE_ALL);
        pulse(world);
        assert_eq!(
            container.lock().get_item(0).get(DAMAGE),
            Some(&1),
            "target {index}"
        );
        let actual = world.get_block_state(TARGET);
        if index < 4 {
            assert!(
                actual.get_value(&BlockStateProperties::LIT),
                "target {index}"
            );
        } else {
            assert_eq!(actual, target);
        }
    }
}

#[test]
fn hopper_power_edges_and_playing_jukebox_refresh_enabled_state_and_ticker() {
    use crate::block_entity::BlockEntity as _;
    use crate::block_entity::entities::{HopperBlockEntity, JukeboxBlockEntity};
    init_globals();
    for prepowered in [false, true] {
        let fixture = fresh_test_world("hopper_power_edges");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::from_block_pos(SOURCE));
        if prepowered {
            world.set_block(
                SOURCE.east(),
                vanilla_blocks::REDSTONE_BLOCK.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
        }
        world.set_block(
            SOURCE,
            vanilla_blocks::HOPPER.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        assert_eq!(
            world
                .get_block_state(SOURCE)
                .get_value(&BlockStateProperties::ENABLED),
            !prepowered
        );
        world.set_block(
            SOURCE.east(),
            vanilla_blocks::REDSTONE_BLOCK.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        assert!(
            !world
                .get_block_state(SOURCE)
                .get_value(&BlockStateProperties::ENABLED)
        );
        world.set_block(
            SOURCE.east(),
            vanilla_blocks::AIR.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        assert!(
            world
                .get_block_state(SOURCE)
                .get_value(&BlockStateProperties::ENABLED)
        );
        world.set_block(
            SOURCE.above(),
            vanilla_blocks::JUKEBOX.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        let entity = world
            .get_block_entity(SOURCE.above())
            .expect("the block entity should exist");
        let jukebox = entity
            .downcast_ref::<JukeboxBlockEntity>()
            .expect("the block entity should have the expected type");
        jukebox.set_the_item(ItemStack::new(&vanilla_items::MUSIC_DISC_13));
        assert!(
            !world
                .get_block_state(SOURCE)
                .get_value(&BlockStateProperties::ENABLED)
        );
        for tick in 0..16 {
            tick_test_world(world, tick, true);
        }
        assert!(jukebox.is_record_playing());
        let entity = world
            .get_block_entity(SOURCE)
            .expect("the block entity should exist");
        let hopper = entity
            .downcast_ref::<HopperBlockEntity>()
            .expect("the block entity should have the expected type");
        assert!(
            hopper
                .container_ref()
                .expect("the container should be present")
                .lock()
                .get_item(0)
                .is_empty()
        );
        jukebox.finish_hopper_extraction();
        assert!(
            world
                .get_block_state(SOURCE)
                .get_value(&BlockStateProperties::ENABLED)
        );
    }
}

#[test]
fn powered_dispenser_initializes_firework_lifetime_source_and_straight_angled_flight() {
    use steel_registry::data_components::{
        components::Fireworks,
        vanilla_components::{CUSTOM_NAME, FIREWORKS},
    };
    for facing in [Direction::East, Direction::Up] {
        let mut stack = ItemStack::with_count(&vanilla_items::FIREWORK_ROCKET, 2);
        stack.set(
            FIREWORKS,
            Fireworks::new(2, Vec::new()).expect("the firework should be created"),
        );
        stack.set(CUSTOM_NAME, TextComponent::plain("Dispensed rocket"));
        init_globals();
        let fixture = fresh_test_world("dispenser_firework_initialized");
        let world = &fixture.world;
        let chunk_pos = ChunkPos::from_block_pos(SOURCE);
        let holder = insert_ready_full_chunk(world, chunk_pos);
        holder.set_simulation_level(Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK));
        holder.transition_ticking_readiness(EntityTicking);
        world.update_entity_chunk_visibility(chunk_pos, holder.entity_visibility());
        let _ = world.chunk_map.rebuild_ticking_chunk_snapshot();
        world.set_block(
            SOURCE,
            vanilla_blocks::DISPENSER
                .default_state()
                .set_value(&BlockStateProperties::FACING, facing),
            UpdateFlags::UPDATE_ALL,
        );
        let container = world
            .get_block_entity(SOURCE)
            .expect("the block entity should exist")
            .container_ref()
            .expect("the container should be present");
        container.lock().set_item(0, stack);
        world.set_block(
            SOURCE.below(),
            vanilla_blocks::REDSTONE_BLOCK.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        for tick in 0..8 {
            tick_test_world(world, tick, true);
        }
        assert_eq!(container.lock().get_item(0).count(), 1);
        let rockets: Vec<_> = world
            .get_entities_in_aabb(&steel_utils::WorldAabb::new(
                1.0, 60.0, 1.0, 15.0, 80.0, 15.0,
            ))
            .into_iter()
            .filter(|entity| entity.entity_type() == &vanilla_entities::FIREWORK_ROCKET)
            .collect();
        assert_eq!(
            rockets.len(),
            1,
            "rocket must survive more than its first tick"
        );
        let rocket = rockets[0]
            .downcast_ref::<FireworkRocketEntity>()
            .expect("the block entity should have the expected type");
        assert!(rocket.is_shot_at_angle());
        assert_eq!(
            rocket.get_item().get(CUSTOM_NAME),
            Some(&TextComponent::plain("Dispensed rocket"))
        );
        assert_eq!(
            rocket
                .get_item()
                .get(FIREWORKS)
                .expect("the component should be present")
                .flight_duration(),
            2
        );
        let axis_speed = if facing == Direction::East {
            rocket.velocity().x
        } else {
            rocket.velocity().y
        };
        assert!(
            (0.45..0.55).contains(&axis_speed),
            "{facing:?}: {}",
            rocket.velocity()
        );
        assert!(if facing == Direction::East {
            rocket.position().x > 10.0
        } else {
            rocket.position().y > 66.0
        });
    }
}

#[test]
fn ordinary_dispenser_items_use_vanilla_spawn_offset_and_triangular_velocity() {
    use steel_utils::random::legacy_random::LegacyRandom;
    for facing in [
        Direction::Down,
        Direction::Up,
        Direction::North,
        Direction::South,
        Direction::West,
        Direction::East,
    ] {
        for seed in 0..128 {
            let mut random = LegacyRandom::from_seed(seed);
            let mut expected_random = LegacyRandom::from_seed(seed);
            let (actual_pos, actual_velocity) = default_item_launch(SOURCE, facing, &mut random);
            let (dx, dy, dz) = facing.offset();
            let vertical = dy != 0;
            let expected_pos = DVec3::new(
                8.5 + f64::from(dx) * 0.7,
                64.5 + f64::from(dy) * 0.7 - if vertical { 0.125 } else { 0.15625 },
                8.5 + f64::from(dz) * 0.7,
            );
            let power = expected_random.next_f64() * 0.1 + 0.2;
            let deviation = 0.017_227_5 * 6.0;
            let expected_velocity = DVec3::new(
                expected_random.triangle(f64::from(dx) * power, deviation),
                expected_random.triangle(0.2, deviation),
                expected_random.triangle(f64::from(dz) * power, deviation),
            );
            assert_eq!(actual_pos, expected_pos);
            assert_eq!(actual_velocity, expected_velocity);
            assert!(actual_velocity.x.abs() < 0.404);
            assert!(actual_velocity.z.abs() < 0.404);
            assert!((0.096..0.304).contains(&actual_velocity.y));
        }
    }
}

#[test]
fn jack_o_lantern_is_ejected_as_a_slow_item_not_a_projectile_or_golem() {
    let (fixture, container) = fixture(
        "dispenser_default_item_velocity",
        ItemStack::new(&vanilla_items::JACK_O_LANTERN),
    );
    let world = &fixture.world;
    assert!(dispense_from(world, SOURCE, world.get_block_state(SOURCE)));
    assert!(container.lock().get_item(0).is_empty());
    let entities = world.get_entities_in_aabb(&steel_utils::WorldAabb::new(
        7.0, 63.0, 7.0, 11.0, 67.0, 10.0,
    ));
    let items: Vec<_> = entities
        .iter()
        .filter_map(|entity| entity.downcast_ref::<ItemEntity>())
        .collect();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].position(), DVec3::new(9.2, 64.34375, 8.5));
    assert!(items[0].velocity().x < 0.404);
    assert_eq!(items[0].get_item().item(), &*vanilla_items::JACK_O_LANTERN);
}

/// Vanilla `ProjectileDispenseBehavior` for the fire charge: the projectile
/// spawns at `DispenserBlock.getDispensePosition(source, 1.0, Vec3.ZERO)` and
/// flies along the normalized, noised facing direction (`FireChargeItem.shoot`
/// is a no-op, so the velocity comes from `asProjectile`).
#[test]
fn dispenser_fire_charge_launches_a_small_fireball_with_vanilla_position_and_speed() {
    use crate::entity::Entity as _;
    use crate::entity::ThrowableItemProjectile as _;
    use crate::entity::entities::SmallFireballEntity;

    let (fixture, container) = fixture(
        "dispenser_fire_charge_launch",
        ItemStack::with_count(&vanilla_items::FIRE_CHARGE, 2),
    );
    let world = &fixture.world;
    assert!(dispense_from(world, SOURCE, world.get_block_state(SOURCE)));

    assert_eq!(
        container.lock().get_item(0).count(),
        1,
        "the dispenser consumes exactly one fire charge"
    );

    let entities = world.get_entities_in_aabb(&steel_utils::WorldAabb::new(
        7.0, 62.0, 7.0, 12.0, 68.0, 10.0,
    ));
    let fireballs: Vec<_> = entities
        .iter()
        .filter_map(|entity| entity.downcast_ref::<SmallFireballEntity>())
        .collect();
    assert_eq!(fireballs.len(), 1);

    let fireball = fireballs[0];
    let position = fireball.position();
    assert!(
        (position.x - 9.5).abs() < 1.0e-6
            && (position.y - 64.5).abs() < 1.0e-6
            && (position.z - 8.5).abs() < 1.0e-6,
        "the fireball spawns one block in front of the dispenser: {position:?}"
    );

    let velocity = fireball.velocity();
    let speed = velocity.length();
    assert!(
        (speed - 1.0).abs() < 1.0e-6,
        "the fireball flies at unit speed: {speed}"
    );
    assert!(
        velocity.x > 0.88,
        "the fireball flies along the dispenser facing: {velocity:?}"
    );

    let item = fireball.get_item();
    assert_eq!(item.item(), &*vanilla_items::FIRE_CHARGE);
    assert_eq!(item.count(), 1);
}

/// Vanilla `WindChargeItem.asProjectile` keeps the raw noised facing vector as
/// the delta movement; it is deliberately *not* normalized.
#[test]
fn dispenser_wind_charge_keeps_the_unnormalized_launch_velocity() {
    use crate::entity::Entity as _;
    use crate::entity::entities::WindChargeEntity;

    let (fixture, container) = fixture(
        "dispenser_wind_charge_launch",
        ItemStack::with_count(&vanilla_items::WIND_CHARGE, 1),
    );
    let world = &fixture.world;
    assert!(dispense_from(world, SOURCE, world.get_block_state(SOURCE)));
    assert!(container.lock().get_item(0).is_empty());

    let entities = world.get_entities_in_aabb(&steel_utils::WorldAabb::new(
        7.0, 62.0, 7.0, 12.0, 68.0, 10.0,
    ));
    let charges: Vec<_> = entities
        .iter()
        .filter_map(|entity| entity.downcast_ref::<WindChargeEntity>())
        .collect();
    assert_eq!(charges.len(), 1);

    let velocity = charges[0].velocity();
    assert!(
        (velocity.x - 1.0).abs() <= 0.114_850_000_000_000_01,
        "the wind charge keeps the raw facing step: {velocity:?}"
    );
    assert!(
        (velocity.y).abs() <= 0.114_850_000_000_000_01
            && (velocity.z).abs() <= 0.114_850_000_000_000_01,
        "the wind charge spread only affects the facing axis: {velocity:?}"
    );
    assert!(
        velocity.length() > 0.88 && velocity.length() < 1.12,
        "the wind charge speed matches the unnormalized facing vector: {velocity:?}"
    );
}

/// Vanilla `ProjectileItem.DispenseConfig.DEFAULT`: the projectile spawns at
/// `getDispensePosition(source, 0.7, (0, 0.1, 0))` and is shot with power
/// `1.1` and uncertainty `6.0`.
#[test]
fn dispenser_arrow_uses_the_default_vanilla_launch_config() {
    use crate::entity::Entity as _;
    use crate::entity::entities::ArrowEntity;
    use crate::entity::entities::objects::projectiles::AbstractArrow as _;

    let (fixture, container) = fixture(
        "dispenser_arrow_launch",
        ItemStack::with_count(&vanilla_items::ARROW, 1),
    );
    let world = &fixture.world;
    assert!(dispense_from(world, SOURCE, world.get_block_state(SOURCE)));
    assert!(container.lock().get_item(0).is_empty());

    let entities = world.get_entities_in_aabb(&steel_utils::WorldAabb::new(
        7.0, 62.0, 7.0, 12.0, 68.0, 10.0,
    ));
    let arrows: Vec<_> = entities
        .iter()
        .filter_map(|entity| entity.downcast_ref::<ArrowEntity>())
        .collect();
    assert_eq!(arrows.len(), 1);

    let arrow = arrows[0];
    let position = arrow.position();
    assert!(
        (position.x - 9.2).abs() < 1.0e-6
            && (position.y - 64.6).abs() < 1.0e-6
            && (position.z - 8.5).abs() < 1.0e-6,
        "the arrow spawns at the vanilla default dispense position: {position:?}"
    );

    let velocity = arrow.velocity();
    let speed = velocity.length();
    // Vanilla `Projectile.getMovementToShoot` adds a triangular deviation of
    // `0.0172275 * uncertainty` to the normalized facing direction, so the
    // launch speed and direction stay inside a known envelope around the
    // default power instead of hitting an exact value.
    let deviation = 0.017_227_5_f64 * 6.0_f64;
    let lowest = 1.1 * (1.0 - deviation);
    let highest =
        1.1 * ((1.0 + deviation) * (1.0 + deviation) + 2.0 * deviation * deviation).sqrt();
    assert!(
        speed >= lowest && speed <= highest,
        "the arrow is shot with the default power of 1.1: {velocity:?}"
    );
    assert!(velocity.x >= lowest, "the arrow flies east: {velocity:?}");

    let item = arrow.pickup_item();
    assert_eq!(item.item(), &*vanilla_items::ARROW);
    assert_eq!(item.count(), 1);
}

/// Vanilla `EnderpearlItem` is a plain `Item`, not a `ProjectileItem`, so the
/// dispenser ejects it as an ordinary item instead of launching a projectile.
#[test]
fn dispenser_ender_pearl_is_ejected_as_an_item_not_a_projectile() {
    let (fixture, container) = fixture(
        "dispenser_ender_pearl",
        ItemStack::with_count(&vanilla_items::ENDER_PEARL, 1),
    );
    let world = &fixture.world;
    assert!(dispense_from(world, SOURCE, world.get_block_state(SOURCE)));
    assert!(container.lock().get_item(0).is_empty());

    let entities = world.get_entities_in_aabb(&steel_utils::WorldAabb::new(
        7.0, 62.0, 7.0, 12.0, 68.0, 10.0,
    ));
    let items: Vec<_> = entities
        .iter()
        .filter_map(|entity| entity.downcast_ref::<ItemEntity>())
        .collect();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].get_item().item(), &*vanilla_items::ENDER_PEARL);
}

/// Vanilla `FlintAndSteelDispenseItemBehavior` primes TNT and only removes the
/// block when the prime was accepted. The tool only wears when the behavior
/// succeeded.
#[test]
fn dispenser_flint_and_steel_priming_tnt_removes_the_block_and_wears_the_tool() {
    use steel_registry::data_components::vanilla_components::DAMAGE;

    let (fixture, container) = fixture(
        "dispenser_flint_tnt",
        ItemStack::new(&vanilla_items::FLINT_AND_STEEL),
    );
    let world = &fixture.world;
    world.set_block(
        TARGET,
        vanilla_blocks::TNT.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    assert!(dispense_from(world, SOURCE, world.get_block_state(SOURCE)));

    assert!(
        world.get_block_state(TARGET).is_air(),
        "a successfully primed TNT block is removed"
    );
    assert_eq!(container.lock().get_item(0).get(DAMAGE), Some(&1));
}

/// When the TNT prime is rejected the TNT stays, the tool is not damaged and
/// the dispenser plays the failure event.
#[test]
fn dispenser_flint_and_steel_keeps_the_tnt_when_priming_is_rejected() {
    use steel_registry::data_components::vanilla_components::DAMAGE;

    let (fixture, container) = fixture(
        "dispenser_flint_tnt_rejected",
        ItemStack::new(&vanilla_items::FLINT_AND_STEEL),
    );
    let world = &fixture.world;
    world.set_block(
        TARGET,
        vanilla_blocks::TNT.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    world.set_game_rule(&TNT_EXPLODES, false);

    assert!(!dispense_from(world, SOURCE, world.get_block_state(SOURCE)));
    assert!(
        !world.get_block_state(TARGET).is_air(),
        "a rejected TNT prime keeps the block"
    );
    // Vanilla only damages the tool when the behavior succeeded, so the stack
    // keeps the `minecraft:damage` value of the vanilla item prototype.
    assert_eq!(container.lock().get_item(0).get(DAMAGE), Some(&0));
}

#[test]
fn dispenser_places_shulker_boxes_with_the_expected_facing_and_keeps_blocked_items() {
    for (support, expected_facing) in [(true, Direction::Up), (false, Direction::East)] {
        let (fixture, container) = fixture(
            "dispenser_shulker_placement",
            ItemStack::new(&vanilla_items::SHULKER_BOX),
        );
        let world = &fixture.world;
        if support {
            world.set_block(
                TARGET.below(),
                vanilla_blocks::STONE.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
        }
        pulse(world);
        let state = world.get_block_state(TARGET);
        assert_eq!(state.get_block(), &vanilla_blocks::SHULKER_BOX);
        assert_eq!(
            state.get_value(&BlockStateProperties::FACING),
            expected_facing
        );
        assert!(container.lock().get_item(0).is_empty());
    }

    let (fixture, container) = fixture(
        "dispenser_shulker_blocked",
        ItemStack::new(&vanilla_items::SHULKER_BOX),
    );
    fixture.world.set_block(
        TARGET,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    pulse(&fixture.world);
    assert_eq!(
        fixture.world.get_block_state(TARGET).get_block(),
        &vanilla_blocks::STONE
    );
    assert_eq!(container.lock().get_item(0).count(), 1);
}

fn crafter_fixture(name: &str) -> (TestWorld, ContainerRef, ContainerRef) {
    init_globals();
    let fixture = fresh_test_world(name);
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(SOURCE));
    world.set_block(
        TARGET,
        vanilla_blocks::BARREL.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    world.set_block(
        SOURCE,
        vanilla_blocks::CRAFTER
            .default_state()
            .set_value(&BlockStateProperties::ORIENTATION, FrontAndTop::EastUp),
        UpdateFlags::UPDATE_ALL,
    );
    let output = world
        .get_block_entity(TARGET)
        .and_then(ContainerRef::from_block_entity)
        .expect("output barrel");
    let grid = world
        .get_block_entity(SOURCE)
        .and_then(ContainerRef::from_block_entity)
        .expect("crafter grid");
    (fixture, grid, output)
}

#[test]
fn crafter_rising_edge_crafts_on_the_fourth_game_tick() {
    let (fixture, grid, output) = crafter_fixture("crafter_four_tick_activation");
    let world = &fixture.world;
    {
        let mut guard = grid.lock();
        guard.set_item(0, ItemStack::with_count(&vanilla_items::OAK_PLANKS, 2));
        guard.set_item(3, ItemStack::with_count(&vanilla_items::OAK_PLANKS, 2));
    }
    world.set_block(
        SOURCE.above(),
        vanilla_blocks::REDSTONE_BLOCK.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    assert!(world.has_scheduled_block_tick(SOURCE, &vanilla_blocks::CRAFTER));
    let holder = world.get_block_entity(SOURCE).expect("crafter entity");
    let crafter = holder
        .downcast_ref::<CrafterBlockEntity>()
        .expect("crafter");
    assert_eq!(crafter.triggered(), 1);

    for tick in 0..3 {
        tick_test_world(world, tick, true);
    }
    assert!(output.lock().get_item(0).is_empty());
    tick_test_world(world, 3, true);
    assert!(ItemStack::is_same_item_same_components(
        output.lock().get_item(0),
        &ItemStack::with_count(&vanilla_items::STICK, 4),
    ));
    assert_eq!(grid.lock().get_item(0).count(), 1);
    assert_eq!(grid.lock().get_item(3).count(), 1);
    assert!(
        world
            .get_block_state(SOURCE)
            .get_value(&BlockStateProperties::CRAFTING)
    );

    crafter.set_crafting_ticks_remaining(6);
    for _ in 0..5 {
        crafter.tick(world);
    }
    assert!(
        world
            .get_block_state(SOURCE)
            .get_value(&BlockStateProperties::CRAFTING)
    );
    crafter.tick(world);
    assert!(
        !world
            .get_block_state(SOURCE)
            .get_value(&BlockStateProperties::CRAFTING)
    );
}

#[test]
fn crafter_falling_edge_does_not_cancel_an_already_scheduled_craft() {
    let (fixture, grid, output) = crafter_fixture("crafter_falling_edge_scheduled");
    let world = &fixture.world;
    {
        let mut guard = grid.lock();
        guard.set_item(0, ItemStack::new(&vanilla_items::OAK_PLANKS));
        guard.set_item(3, ItemStack::new(&vanilla_items::OAK_PLANKS));
    }
    world.set_block(
        SOURCE.above(),
        vanilla_blocks::REDSTONE_BLOCK.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    world.set_block(
        SOURCE.above(),
        vanilla_blocks::AIR.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    assert!(
        !world
            .get_block_state(SOURCE)
            .get_value(&BlockStateProperties::TRIGGERED)
    );
    for tick in 0..4 {
        tick_test_world(world, tick, true);
    }
    assert_eq!(output.lock().get_item(0).count(), 4);
}

#[test]
fn crafter_dispenses_main_result_before_slot_ordered_remainders() {
    let (fixture, grid, output) = crafter_fixture("crafter_result_and_remainders");
    {
        let mut guard = grid.lock();
        for slot in 0..3 {
            guard.set_item(slot, ItemStack::new(&vanilla_items::MILK_BUCKET));
        }
        guard.set_item(3, ItemStack::new(&vanilla_items::SUGAR));
        guard.set_item(4, ItemStack::new(&vanilla_items::EGG));
        guard.set_item(5, ItemStack::new(&vanilla_items::SUGAR));
        for slot in 6..9 {
            guard.set_item(slot, ItemStack::new(&vanilla_items::WHEAT));
        }
    }
    let holder = fixture
        .world
        .get_block_entity(SOURCE)
        .expect("crafter entity");
    let crafter = holder
        .downcast_ref::<CrafterBlockEntity>()
        .expect("crafter");
    assert!(crafter.dispense_from(&fixture.world));
    let output = output.lock();
    assert!(output.get_item(0).is(&vanilla_items::CAKE));
    // Each `dispenseItem` call uses `HopperBlockEntity.addItem`; empty buckets
    // stack to 16, so the three slot-ordered remainders merge into slot 1.
    let buckets = output.get_item(1);
    assert!(buckets.is(&vanilla_items::BUCKET));
    assert_eq!(buckets.count(), 3);
    assert!(output.items()[2..].iter().all(ItemStack::is_empty));
    assert!(grid.lock().items().iter().all(ItemStack::is_empty));
}

#[test]
fn system_insertion_is_one_slot_ordered_pass_not_merge_all_then_empty() {
    use steel_utils::locks::IntoShared as _;

    let destination = SimpleContainer::from_items(vec![
        ItemStack::with_count(&vanilla_items::STONE, 60),
        ItemStack::empty(),
        ItemStack::with_count(&vanilla_items::STONE, 1),
    ])
    .into_shared();
    let target = ContainerTarget::Containers {
        containers: smallvec::smallvec![ContainerRef::from(&destination)],
        block_entity: None,
        is_crafter: false,
    };
    let mut moving = ItemStack::with_count(&vanilla_items::STONE, 10);
    assert!(try_insert_into_container(
        &target,
        Direction::Up,
        &mut moving,
    ));
    assert!(moving.is_empty());
    let destination = destination.lock();
    assert_eq!(destination.get_item(0).count(), 64);
    assert_eq!(destination.get_item(1).count(), 6);
    assert_eq!(destination.get_item(2).count(), 1);
}

#[test]
fn double_chest_target_is_right_then_left_from_either_half_and_notifies_both() {
    use steel_registry::blocks::properties::ChestType;

    use crate::chunk::{Chunk, status::ChunkStatus};

    init_globals();
    let fixture = fresh_test_world("crafter_double_chest_compound_target");
    let world = &fixture.world;
    // Facing north: LEFT connects east to RIGHT. Put the pair across a chunk
    // boundary so each half has an independently observable dirty flag.
    let left_pos = BlockPos::new(15, 64, 8);
    let right_pos = BlockPos::new(16, 64, 8);
    let left_chunk = insert_ready_full_chunk(world, ChunkPos::from_block_pos(left_pos));
    let right_chunk = insert_ready_full_chunk(world, ChunkPos::from_block_pos(right_pos));
    let facing_north = vanilla_blocks::CHEST
        .default_state()
        .set_value(&BlockStateProperties::HORIZONTAL_FACING, Direction::North);
    world.set_block(
        left_pos,
        facing_north.set_value(&BlockStateProperties::CHEST_TYPE, ChestType::Left),
        UpdateFlags::UPDATE_ALL,
    );
    world.set_block(
        right_pos,
        facing_north.set_value(&BlockStateProperties::CHEST_TYPE, ChestType::Right),
        UpdateFlags::UPDATE_ALL,
    );
    assert_eq!(
        world
            .get_block_state(left_pos)
            .get_value(&BlockStateProperties::CHEST_TYPE),
        ChestType::Left
    );
    assert_eq!(
        world
            .get_block_state(right_pos)
            .get_value(&BlockStateProperties::CHEST_TYPE),
        ChestType::Right
    );

    let left = ContainerRef::from_block_entity(
        world.get_block_entity(left_pos).expect("left chest entity"),
    )
    .expect("left chest container");
    let right = ContainerRef::from_block_entity(
        world
            .get_block_entity(right_pos)
            .expect("right chest entity"),
    )
    .expect("right chest container");
    {
        let mut right_guard = right.lock();
        right_guard.set_item(0, ItemStack::with_count(&vanilla_items::STONE, 63));
        // Leave no earlier empty RIGHT slots: the ordered 54-slot pass must
        // top up RIGHT 0, skip full RIGHT 1..26, then continue into LEFT 0.
        for slot in 1..27 {
            right_guard.set_item(slot, ItemStack::with_count(&vanilla_items::STONE, 64));
        }
    }

    for queried in [left_pos, right_pos] {
        let target = container_target_at(world, queried).expect("compound chest target");
        let ContainerTarget::Containers { containers, .. } = target else {
            panic!("chest target must expose its composed containers");
        };
        assert_eq!(containers.len(), 2);
        assert_eq!(containers[0].container_id(), right.container_id());
        assert_eq!(containers[1].container_id(), left.container_id());
    }

    left_chunk
        .try_chunk(ChunkStatus::Full)
        .expect("left full chunk")
        .clear_dirty();
    right_chunk
        .try_chunk(ChunkStatus::Full)
        .expect("right full chunk")
        .clear_dirty();
    let target = container_target_at(world, left_pos).expect("compound target from LEFT");
    let mut moving = ItemStack::with_count(&vanilla_items::STONE, 64);
    assert!(try_insert_into_container(
        &target,
        Direction::Down,
        &mut moving,
    ));
    assert!(moving.is_empty());
    // Vanilla's single ordered pass tops up RIGHT slot 0 before putting the
    // remaining 63 into LEFT slot 0, even though the LEFT half was queried.
    assert_eq!(right.lock().get_item(0).count(), 64);
    assert_eq!(left.lock().get_item(0).count(), 63);
    assert!(
        left_chunk
            .try_chunk(ChunkStatus::Full)
            .is_some_and(Chunk::is_dirty)
    );
    assert!(
        right_chunk
            .try_chunk(ChunkStatus::Full)
            .is_some_and(Chunk::is_dirty)
    );
}

fn decorated_pot_fixture(name: &str) -> (TestWorld, SharedBlockEntity) {
    init_globals();
    let fixture = fresh_test_world(name);
    insert_ready_full_chunk(&fixture.world, ChunkPos::from_block_pos(SOURCE));
    fixture.world.set_block(
        SOURCE,
        vanilla_blocks::DECORATED_POT.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    let block_entity = fixture
        .world
        .get_block_entity(SOURCE)
        .expect("decorated pot block entity");
    (fixture, block_entity)
}

fn distinct_pot_decorations() -> PotDecorations {
    PotDecorations::new(
        Some(ItemStackTemplate::new(&vanilla_items::BRICK)),
        Some(ItemStackTemplate::new(&vanilla_items::ANGLER_POTTERY_SHERD)),
        Some(ItemStackTemplate::new(&vanilla_items::ARCHER_POTTERY_SHERD)),
        Some(ItemStackTemplate::new(
            &vanilla_items::ARMS_UP_POTTERY_SHERD,
        )),
    )
}

#[test]
fn decorated_pot_block_loot_selects_intact_components_or_ordered_dynamic_sherds() {
    let (fixture, block_entity) = decorated_pot_fixture("decorated_pot_block_loot");
    let pot = block_entity
        .downcast_ref::<DecoratedPotBlockEntity>()
        .unwrap();
    let decorations = distinct_pot_decorations();
    pot.set_decorations(decorations.clone());
    pot.set_the_item(ItemStack::with_count(&vanilla_items::DIAMOND, 3));

    let context = crate::behavior::block::BlockLootContext::new(&fixture.world, SOURCE)
        .with_block_entity(Some(block_entity.as_ref()));
    let intact = context.get_drops(fixture.world.get_block_state(SOURCE));
    assert_eq!(intact.len(), 1, "contents spill separately on BE removal");
    assert!(intact[0].is(&vanilla_items::DECORATED_POT));
    assert_eq!(intact[0].get(POT_DECORATIONS), Some(&decorations));

    let cracked_state = fixture
        .world
        .get_block_state(SOURCE)
        .set_value(&BlockStateProperties::CRACKED, true);
    let cracked = context.get_drops(cracked_state);
    let expected = [
        &vanilla_items::ANGLER_POTTERY_SHERD,
        &vanilla_items::BRICK,
        &vanilla_items::ARMS_UP_POTTERY_SHERD,
        &vanilla_items::ARCHER_POTTERY_SHERD,
    ];
    assert_eq!(cracked.len(), expected.len());
    for (drop, expected) in cracked.iter().zip(expected) {
        assert!(drop.is(expected));
        assert_eq!(drop.count(), 1);
    }

    pot.set_decorations(PotDecorations::EMPTY);
    assert!(
        context.get_drops(cracked_state).is_empty(),
        "an empty dynamic sherd drop still wins over the intact-pot alternative"
    );
}

#[test]
fn op_only_block_entity_payload_is_ignored_without_a_game_master_player() {
    let (fixture, _) = decorated_pot_fixture("op_only_block_entity_payload");
    let world = &fixture.world;
    let support = TARGET.below();
    assert!(world.set_block(
        support,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_ALL,
    ));

    let mut payload = NbtCompound::new();
    payload.insert(
        "Book",
        ItemStack::new(&vanilla_items::WRITTEN_BOOK).to_nbt_tag_ref(),
    );
    let custom_data = CustomData::try_from_compound(payload).unwrap();
    let mut placing_stack = ItemStack::new(&vanilla_items::LECTERN);
    placing_stack.set(
        BLOCK_ENTITY_DATA,
        BlockEntityData::new(&vanilla_block_entity_types::LECTERN, custom_data),
    );
    let source = PlacementSource::direct(
        None,
        InteractionHand::MainHand,
        &mut placing_stack,
        PlacementOrientation::Directional {
            direction: Direction::North,
        },
        false,
    );
    let context = BlockPlaceContext::new(
        world,
        source,
        &BlockHitResult {
            location: DVec3::new(9.5, 64.0, 8.5),
            direction: Direction::Up,
            block_pos: support,
            miss: false,
            inside: false,
            world_border_hit: false,
        },
    );
    assert_eq!(
        BlockItem::new(&vanilla_blocks::LECTERN).place(context),
        InteractionResult::Success
    );
    let lectern = world.get_block_entity(TARGET).unwrap();
    assert!(!lectern.save_custom_only().contains("Book"));
}

#[test]
fn decorated_pot_empty_hand_wobbles_without_unpacking_deferred_loot() {
    let (fixture, block_entity) = decorated_pot_fixture("decorated_pot_empty_hand_loot");
    let world = &fixture.world;
    let mut payload = NbtCompound::new();
    payload.insert("LootTable", "minecraft:chests/simple_dungeon");
    payload.insert("LootTableSeed", 23_i64);
    block_entity.load_with_owned_components(&payload).unwrap();

    let player =
        crate::test_support::TestPlayerBuilder::new(Arc::clone(world), "PotUser", 901).build();
    let mut inventory =
        InventoryAccess::new(Arc::clone(&player.inventory), InteractionHand::MainHand);
    let hit = BlockHitResult {
        block_pos: SOURCE,
        direction: Direction::Up,
        location: DVec3::new(8.5, 65.0, 8.5),
        miss: false,
        inside: false,
        world_border_hit: false,
    };
    assert_eq!(
        DecoratedPotBlock::new(&vanilla_blocks::DECORATED_POT).use_without_item(
            world.get_block_state(SOURCE),
            world,
            SOURCE,
            &player,
            &hit,
            &mut inventory,
        ),
        InteractionResult::Success
    );

    let pot = block_entity
        .downcast_ref::<DecoratedPotBlockEntity>()
        .unwrap();
    assert_eq!(
        pot.loot_table().as_deref(),
        Some("minecraft:chests/simple_dungeon")
    );
    assert!(
        block_entity
            .container_ref()
            .unwrap()
            .lock()
            .get_item(0)
            .is_empty()
    );
    assert_eq!(
        pot.wobble_state().map(|(_, style)| style),
        Some(WobbleStyle::Negative)
    );
}

#[test]
fn decorated_pot_comparator_and_hopper_share_the_single_content_slot() {
    let (fixture, block_entity) = decorated_pot_fixture("decorated_pot_comparator_hopper");
    let world = &fixture.world;
    let pot = block_entity
        .downcast_ref::<DecoratedPotBlockEntity>()
        .unwrap();
    pot.set_the_item(ItemStack::with_count(&vanilla_items::DIAMOND, 5));
    assert_eq!(container_signal(world, SOURCE), 2);

    let below = SOURCE.below();
    world.set_block(
        below,
        vanilla_blocks::HOPPER.default_state(),
        UpdateFlags::UPDATE_ALL,
    );
    let output_entity = world.get_block_entity(below).unwrap();
    let output = output_entity.downcast_ref::<HopperBlockEntity>().unwrap();
    assert!(output.suck_in_items(world, below));
    assert_eq!(pot.the_item().count(), 4);
    assert_eq!(
        output.container_ref().unwrap().lock().get_item(0).count(),
        1
    );
    assert_eq!(container_signal(world, SOURCE), 1);

    let above = SOURCE.above();
    world.set_block(
        above,
        vanilla_blocks::HOPPER
            .default_state()
            .set_value(&BlockStateProperties::FACING_HOPPER, Direction::Down),
        UpdateFlags::UPDATE_ALL,
    );
    let input_entity = world.get_block_entity(above).unwrap();
    let input = input_entity.downcast_ref::<HopperBlockEntity>().unwrap();
    input
        .container_ref()
        .unwrap()
        .lock()
        .set_item(0, ItemStack::with_count(&vanilla_items::DIAMOND, 2));
    assert!(input.try_move_items(world, above));
    assert_eq!(pot.the_item().count(), 5);
    assert_eq!(input.container_ref().unwrap().lock().get_item(0).count(), 1);

    pot.set_the_item(ItemStack::with_count(&vanilla_items::DIAMOND, 64));
    assert_eq!(container_signal(world, SOURCE), 15);
    assert!(output.suck_in_items(world, below));
    assert_eq!(pot.the_item().count(), 63);
    assert_eq!(
        output.container_ref().unwrap().lock().get_item(0).count(),
        2
    );
}

#[test]
fn decorated_pot_wobble_block_events_record_positive_and_negative_styles() {
    let (fixture, block_entity) = decorated_pot_fixture("decorated_pot_wobble_events");
    let world = &fixture.world;
    let pot = block_entity
        .downcast_ref::<DecoratedPotBlockEntity>()
        .unwrap();

    let positive_tick = world.game_time() + 1;
    pot.wobble(WobbleStyle::Positive);
    tick_test_world(world, 0, true);
    assert_eq!(
        pot.wobble_state(),
        Some((positive_tick, WobbleStyle::Positive))
    );

    let negative_tick = world.game_time() + 1;
    pot.wobble(WobbleStyle::Negative);
    tick_test_world(world, 1, true);
    assert_eq!(
        pot.wobble_state(),
        Some((negative_tick, WobbleStyle::Negative))
    );
}

#[test]
fn decorated_pot_projectile_shatters_into_sherds_and_spills_contents() {
    let (fixture, block_entity) = decorated_pot_fixture("decorated_pot_projectile_shatter");
    let world = &fixture.world;
    let pot = block_entity
        .downcast_ref::<DecoratedPotBlockEntity>()
        .unwrap();
    pot.set_decorations(distinct_pot_decorations());
    pot.set_the_item(ItemStack::with_count(&vanilla_items::DIAMOND, 3));

    let arrow = ArrowEntity::new(
        &vanilla_entities::ARROW,
        next_entity_id(),
        DVec3::new(8.5, 65.0, 8.5),
        Arc::downgrade(world),
    );
    let hit = ClipHitResult {
        location: DVec3::new(8.5, 65.0, 8.5),
        direction: Direction::Up,
        block_pos: SOURCE,
        miss: false,
        inside: false,
        world_border_hit: false,
    };
    DecoratedPotBlock::new(&vanilla_blocks::DECORATED_POT).on_projectile_hit(
        world.get_block_state(SOURCE),
        world,
        &hit,
        &arrow,
    );

    assert!(world.get_block_state(SOURCE).is_air());
    let items: Vec<ItemStack> = world
        .get_entities_in_aabb(&steel_utils::WorldAabb::new(
            7.0, 63.0, 7.0, 10.0, 66.0, 10.0,
        ))
        .iter()
        .filter_map(|entity| entity.downcast_ref::<ItemEntity>())
        .map(ItemEntity::get_item)
        .collect();
    assert_eq!(items.len(), 5, "four sherds plus the contained stack");
    for expected in [
        &vanilla_items::ANGLER_POTTERY_SHERD,
        &vanilla_items::BRICK,
        &vanilla_items::ARMS_UP_POTTERY_SHERD,
        &vanilla_items::ARCHER_POTTERY_SHERD,
    ] {
        assert!(items.iter().any(|stack| stack.is(expected)));
    }
    assert!(
        items
            .iter()
            .any(|stack| stack.is(&vanilla_items::DIAMOND) && stack.count() == 3)
    );
    assert!(
        !items
            .iter()
            .any(|stack| stack.is(&vanilla_items::DECORATED_POT))
    );
}

#[test]
fn decorated_pot_tool_gate_requires_break_tag_and_respects_silk_touch() {
    init_globals();
    assert!(!shatters_decorated_pot(&ItemStack::empty()));
    assert!(!shatters_decorated_pot(&ItemStack::new(
        &vanilla_items::DIAMOND
    )));
    let mut sword = ItemStack::new(&vanilla_items::DIAMOND_SWORD);
    assert!(shatters_decorated_pot(&sword));
    sword.upgrade_enchantment(SILK_TOUCH.key.clone(), 1);
    assert!(!shatters_decorated_pot(&sword));
    assert!(shatters_decorated_pot(&ItemStack::new(
        &vanilla_items::TRIDENT
    )));
    assert!(shatters_decorated_pot(&ItemStack::new(
        &vanilla_items::MACE
    )));
}

#[test]
fn decorated_pot_shape_and_shatter_flags_match_vanilla() {
    init_globals();
    let expected = [BlockLocalAabb::new(
        0.0625, 0.0, 0.0625, 0.9375, 1.0, 0.9375,
    )];
    let state = vanilla_blocks::DECORATED_POT.default_state();
    assert_eq!(
        state.get_static_collision_shape().boxes(),
        expected.as_slice()
    );
    assert_eq!(
        state.get_static_outline_shape().boxes(),
        expected.as_slice()
    );
    assert_eq!(state.get_static_visual_shape().boxes(), expected.as_slice());

    assert_eq!(DECORATED_POT_SHATTER_FLAGS.bits(), 260);
    assert!(DECORATED_POT_SHATTER_FLAGS.contains(UpdateFlags::UPDATE_INVISIBLE));
    assert!(
        DECORATED_POT_SHATTER_FLAGS.contains(UpdateFlags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS)
    );
    assert!(!DECORATED_POT_SHATTER_FLAGS.contains(UpdateFlags::UPDATE_CLIENTS));
}

#[test]
fn decorated_pot_placement_loads_custom_data_before_item_components() {
    let (fixture, _) = decorated_pot_fixture("decorated_pot_component_placement");
    let world = &fixture.world;
    let support = TARGET.below();
    assert!(world.set_block(
        support,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_ALL,
    ));

    let mut payload = NbtCompound::new();
    payload.insert("LootTable", "minecraft:chests/simple_dungeon");
    payload.insert("LootTableSeed", 17_i64);
    let custom_data = CustomData::try_from_compound(payload).unwrap();
    let decorations = distinct_pot_decorations();
    let contents = ItemContainerContents::new(vec![Some(ItemStackTemplate::with_count(
        &vanilla_items::DIAMOND,
        7,
    ))])
    .unwrap();
    let mut placing_stack = ItemStack::new(&vanilla_items::DECORATED_POT);
    placing_stack.set(
        BLOCK_ENTITY_DATA,
        BlockEntityData::new(&vanilla_block_entity_types::DECORATED_POT, custom_data),
    );
    placing_stack.set(POT_DECORATIONS, decorations.clone());
    placing_stack.set(CONTAINER, contents);

    let source = PlacementSource::direct(
        None,
        InteractionHand::MainHand,
        &mut placing_stack,
        PlacementOrientation::Directional {
            direction: Direction::North,
        },
        false,
    );
    let context = BlockPlaceContext::new(
        world,
        source,
        &BlockHitResult {
            location: DVec3::new(
                f64::from(TARGET.x()) + 0.5,
                f64::from(TARGET.y()),
                f64::from(TARGET.z()) + 0.5,
            ),
            direction: Direction::Up,
            block_pos: support,
            miss: false,
            inside: false,
            world_border_hit: false,
        },
    );
    assert_eq!(
        BlockItem::new(&vanilla_blocks::DECORATED_POT).place(context),
        InteractionResult::Success
    );
    assert!(placing_stack.is_empty());

    let block_entity = world.get_block_entity(TARGET).unwrap();
    let pot = block_entity
        .downcast_ref::<DecoratedPotBlockEntity>()
        .unwrap();
    assert_eq!(
        pot.loot_table().as_deref(),
        Some("minecraft:chests/simple_dungeon")
    );
    assert_eq!(pot.decorations(), decorations);
    let raw_item = pot.container_ref().unwrap().lock().get_item(0).clone();
    assert!(raw_item.is(&vanilla_items::DIAMOND));
    assert_eq!(raw_item.count(), 7);
}
