use steel_registry::init_vanilla_registry;
use steel_utils::ChunkPos;
use uuid::Uuid;

use super::*;
use crate::behavior::init_behaviors;
use crate::entity::{EntityBaseSaveData, EntityFireFreezeState};
use crate::test_support::{TestWorld, fresh_test_world, insert_ready_full_chunk};

fn falling_test_world(key: &'static str) -> TestWorld {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world(key);
    let world = &world_fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    world_fixture
}

fn set_test_block(world: &Arc<World>, pos: BlockPos, state: BlockStateId) {
    assert!(world.set_block(pos, state, UpdateFlags::UPDATE_ALL));
}

fn tick_until_settled(entities: &[&Arc<FallingBlockEntity>]) {
    for _ in 0..240 {
        for &entity in entities {
            if entity.is_alive() {
                entity.set_old_position_to_current();
                entity.advance_tick_count();
                Arc::clone(entity).tick();
            }
        }
        if entities.iter().all(|entity| entity.is_removed()) {
            return;
        }
    }
    panic!("falling block entities did not settle within the test limit");
}

fn start_falling(
    world: &Arc<World>,
    pos: BlockPos,
    state: BlockStateId,
) -> Arc<FallingBlockEntity> {
    set_test_block(world, pos, state);
    FallingBlockEntity::fall(world, pos, state)
}

#[test]
fn stacked_falling_blocks_settle_in_order_without_collapsing_into_one_state() {
    let world_fixture = falling_test_world("stacked_falling_blocks_settle");
    let world = &world_fixture.world;
    let ground = BlockPos::new(4, 64, 4);
    set_test_block(world, ground, vanilla_blocks::STONE.default_state());
    let lower = start_falling(
        world,
        BlockPos::new(4, 72, 4),
        vanilla_blocks::SAND.default_state(),
    );
    let upper = start_falling(
        world,
        BlockPos::new(4, 73, 4),
        vanilla_blocks::SAND.default_state(),
    );

    tick_until_settled(&[&lower, &upper]);

    assert_eq!(
        world.get_block_state(ground.above()),
        vanilla_blocks::SAND.default_state()
    );
    assert_eq!(
        world.get_block_state(ground.above().above()),
        vanilla_blocks::SAND.default_state()
    );
}

#[test]
fn concrete_powder_distinguishes_dry_side_water_and_fast_water_entry_landings() {
    let world_fixture = falling_test_world("concrete_powder_water_landings");
    let world = &world_fixture.world;
    let powder = vanilla_blocks::WHITE_CONCRETE_POWDER.default_state();

    let dry_ground = BlockPos::new(3, 64, 3);
    let side_ground = BlockPos::new(7, 64, 3);
    for ground in [dry_ground, side_ground] {
        set_test_block(world, ground, vanilla_blocks::STONE.default_state());
    }
    set_test_block(
        world,
        side_ground.above().relative(Direction::East),
        vanilla_blocks::WATER.default_state(),
    );
    set_test_block(
        world,
        BlockPos::new(11, 70, 3),
        vanilla_blocks::WATER.default_state(),
    );

    let dry = start_falling(world, BlockPos::new(3, 78, 3), powder);
    let beside_water = start_falling(world, BlockPos::new(7, 78, 3), powder);
    let enters_water = start_falling(world, BlockPos::new(11, 78, 3), powder);
    // Cross the floating one-block water source in one movement. Without the
    // vanilla fast-concrete raycast the entity ends below it and keeps falling.
    enters_water.set_velocity(DVec3::new(0.0, -8.0, 0.0));

    tick_until_settled(&[&dry, &beside_water, &enters_water]);

    assert_eq!(world.get_block_state(dry_ground.above()), powder);
    assert_eq!(
        world.get_block_state(side_ground.above()),
        vanilla_blocks::WHITE_CONCRETE.default_state()
    );
    assert_eq!(
        world.get_block_state(BlockPos::new(11, 70, 3)),
        vanilla_blocks::WHITE_CONCRETE.default_state()
    );
}

#[test]
fn falling_block_persistence_and_spawn_data_preserve_the_carried_state() {
    init_vanilla_registry();
    let block_state = vanilla_blocks::RED_SAND.default_state();
    let entity = FallingBlockEntity::with_block_state(
        &vanilla_entities::FALLING_BLOCK,
        42,
        DVec3::new(1.5, 72.0, -2.5),
        block_state,
        Weak::new(),
    );
    {
        let mut state = entity.state.lock();
        state.time = 37;
        state.drop_item = false;
        state.cancel_drop = true;
        state.hurt_entities = true;
        state.fall_damage_per_distance = 2.25;
        state.fall_damage_max = 19;
        let mut block_data = NbtCompound::new();
        block_data.insert("payload", 7_i32);
        state.block_data = Some(block_data);
    }

    let mut saved = NbtCompound::new();
    entity.save_additional(&mut saved);
    let mut bytes = Vec::new();
    saved.write(&mut bytes);
    let Ok(borrowed) = read_compound(&mut Cursor::new(bytes.as_slice())) else {
        panic!("saved falling block NBT should reborrow");
    };
    let loaded = FallingBlockEntity::from_saved(
        &vanilla_entities::FALLING_BLOCK,
        EntityBaseLoad {
            id: 43,
            position: DVec3::ZERO,
            uuid: Uuid::nil(),
            velocity: DVec3::ZERO,
            rotation: (0.0, 0.0),
            fall_distance: 0.0,
            fire_freeze: EntityFireFreezeState::new(),
            on_ground: false,
            save_data: EntityBaseSaveData::new(),
            world: Weak::new(),
        },
    );
    loaded.load_additional((&borrowed).into());

    let loaded_state = loaded.state.lock();
    assert_eq!(loaded_state.block_state, block_state);
    assert_eq!(loaded_state.time, 37);
    assert!(!loaded_state.drop_item);
    assert!(loaded_state.cancel_drop);
    assert!(loaded_state.hurt_entities);
    assert_eq!(
        loaded_state.fall_damage_per_distance.to_bits(),
        2.25_f32.to_bits()
    );
    assert_eq!(loaded_state.fall_damage_max, 19);
    assert_eq!(
        loaded_state
            .block_data
            .as_ref()
            .and_then(|data| data.get("payload")),
        Some(&NbtTag::Int(7))
    );
    assert_eq!(entity.spawn_data(), i32::from(block_state.0));
    assert_eq!(entity.start_pos(), BlockPos::new(1, 72, -3));
}

/// Vanilla `FallingBlockEntity` defaults: no impact damage until
/// `setHurtsEntities` is called, gravity 0.04, and the landed-bounce constants
/// (`0.7` horizontal drag, `-0.5` vertical bounce).
#[test]
fn physics_and_damage_defaults_match_vanilla() {
    assert!((DEFAULT_FALL_DAMAGE_PER_DISTANCE - 0.0).abs() < f32::EPSILON);
    assert_eq!(DEFAULT_MAX_FALL_DAMAGE, 40);
    assert!((DEFAULT_GRAVITY - 0.04).abs() < f64::EPSILON);
    assert!((LANDED_HORIZONTAL_DRAG - 0.7).abs() < f64::EPSILON);
    assert!((LANDED_VERTICAL_BOUNCE + 0.5).abs() < f64::EPSILON);
}

/// A falling block is not a valid attack target, never emits movement for
/// clients, blocks building and cannot be picked: all four are vanilla flag
/// overrides that a silent flip would change client prediction.
#[test]
fn entity_flag_overrides_match_vanilla() {
    let fixture = falling_test_world("falling_block_flags");
    let entity = start_falling(
        &fixture.world,
        BlockPos::new(8, 64, 8),
        vanilla_blocks::SAND.default_state(),
    );

    assert!(entity.blocks_building());
    assert!(!entity.attackable());
    assert!(entity.is_pickable());
    assert_eq!(entity.movement_emission(), EntityMovementEmission::None);
}

/// `spawn_data` is the carried state id packed into an i32 -- the client uses it
/// to build the falling-block render entity before the first tick.
#[test]
fn spawn_data_packs_the_carried_block_state() {
    let fixture = falling_test_world("falling_block_spawn_data");
    let state = vanilla_blocks::GRAVEL.default_state();
    let entity = start_falling(&fixture.world, BlockPos::new(8, 64, 8), state);

    assert_eq!(entity.spawn_data(), i32::from(state.0));
    assert_eq!(entity.block_state(), state);
}

/// Vanilla `FallingBlockEntity.fall` clears the `waterlogged` property on the
/// carried state and leaves the source fluid in the world, so a waterlogged
/// falling block becomes a dry falling block over water.
#[test]
fn fall_strips_waterlogged_and_leaves_the_fluid_behind() {
    let fixture = falling_test_world("falling_block_waterlogged");
    let pos = BlockPos::new(8, 64, 8);
    let waterlogged = vanilla_blocks::OAK_SLAB
        .default_state()
        .set_value(&BlockStateProperties::WATERLOGGED, true);

    let entity = start_falling(&fixture.world, pos, waterlogged);

    assert_eq!(
        entity
            .block_state()
            .try_get_value(&BlockStateProperties::WATERLOGGED),
        Some(false),
        "the carried state must be dry"
    );
    assert_eq!(
        entity.block_state().get_block(),
        &vanilla_blocks::OAK_SLAB,
        "the carried block itself must not change"
    );
}

/// Impact damage is opt-in: with the default flag `cause_fall_damage` must not
/// touch anything, and `set_hurts_entities` must be the only switch that flips it.
#[test]
fn impact_damage_is_opt_in() {
    let fixture = falling_test_world("falling_block_damage_opt_in");
    let entity = start_falling(
        &fixture.world,
        BlockPos::new(8, 64, 8),
        vanilla_blocks::SAND.default_state(),
    );

    let source = DamageSource::direct(
        &vanilla_damage_types::FALLING_BLOCK,
        Arc::<FallingBlockEntity>::clone(&entity),
    );
    assert!(
        !Arc::clone(&entity).cause_fall_damage(5.0, 1.0, &source),
        "impact damage must stay off by default"
    );

    entity.set_hurts_entities(2.0, 40);
    assert!(
        !Arc::clone(&entity).cause_fall_damage(5.0, 1.0, &source),
        "cause_fall_damage reports hurt-but-not-killed as false"
    );
}

/// A fall of one block or less deals no damage: vanilla subtracts the first
/// block from the distance and clamps at zero.
#[test]
fn falls_shorter_than_one_block_do_no_damage() {
    let fixture = falling_test_world("falling_block_short_fall");
    let entity = start_falling(
        &fixture.world,
        BlockPos::new(8, 64, 8),
        vanilla_blocks::SAND.default_state(),
    );
    entity.set_hurts_entities(2.0, 40);

    let source = DamageSource::direct(
        &vanilla_damage_types::FALLING_BLOCK,
        Arc::<FallingBlockEntity>::clone(&entity),
    );
    assert!(!Arc::clone(&entity).cause_fall_damage(1.0, 1.0, &source));
    assert!(!Arc::clone(&entity).cause_fall_damage(0.5, 1.0, &source));
}
