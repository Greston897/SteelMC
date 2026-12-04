use std::sync::Arc;

use crate::{
    behavior::{
        BlockBehavior, BlockHitResult, BlockPlaceContext, BlockStateBehaviorExt as _,
        InteractionResult, InventoryAccess, PlacementSource,
    },
    entity::{Entity, ai::path::PathComputationType, damage::DamageSource, dismount_helper},
    player::Player,
    world::{ExplosionInteraction, ExplosionOptions, LevelReader, ScheduledTickAccess, World},
};
use glam::DVec3;
use steel_macros::block_behavior;
use steel_registry::blocks::properties::{BedPart, BoolProperty, EnumProperty};
use steel_registry::blocks::{
    BlockRef, block_state_ext::BlockStateExt, properties::BlockStateProperties,
};
use steel_registry::{vanilla_blocks, vanilla_custom_stats, vanilla_damage_types};
use steel_utils::{
    BlockPos, BlockStateId, Direction, WorldAabb, axis::Axis, translations, types::UpdateFlags,
};

const BED_PART: &EnumProperty<BedPart> = &BlockStateProperties::BED_PART;
const FACING: &EnumProperty<Direction> = &BlockStateProperties::HORIZONTAL_FACING;
const OCCUPIED: &BoolProperty = &BlockStateProperties::OCCUPIED;
const EXPLOSION_RADIUS: f32 = 5.0;

/// Behavior for beds
#[block_behavior]
pub struct BedBlock {
    pub(super) block: BlockRef,
}

impl BedBlock {
    /// Wakes and displaces any living entity sleeping on the bed at `head_pos`.
    ///
    /// Vanilla `BedBlock.kickVillagerOutOfBed` handles villagers specifically;
    /// Steel stores the sleeping position on every living entity, so this covers
    /// villagers, players and any other sleeper uniformly.
    fn kick_sleeping_entities_out(world: &Arc<World>, head_pos: BlockPos) {
        let box_ = WorldAabb::new(
            f64::from(head_pos.x()),
            f64::from(head_pos.y()),
            f64::from(head_pos.z()),
            f64::from(head_pos.x()) + 1.0,
            f64::from(head_pos.y()) + 1.0,
            f64::from(head_pos.z()) + 1.0,
        );
        for entity in world.get_entities_in_aabb(&box_) {
            let Some(living) = entity.as_living_entity() else {
                continue;
            };
            if living.sleeping_pos() != Some(head_pos) {
                continue;
            }
            // Vanilla wakes the sleeper then pushes it off the bed; players keep
            // their bed settings and only lose the sleeping position.
            living.clear_sleeping_pos();
            entity.push_impulse(DVec3::new(0.0, 0.25, 0.0));
        }
    }

    /// Creates a bed block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    pub(super) fn head_state_and_pos(
        &self,
        world: &Arc<World>,
        state: BlockStateId,
        pos: BlockPos,
    ) -> Option<(BlockStateId, BlockPos)> {
        let part = state.get_value(BED_PART);
        let other_pos = Self::neighbor_direction(part, state.get_value(FACING)).relative(pos);
        let other_state = world.get_block_state(other_pos);
        if other_state.get_block() != self.block || other_state.get_value(BED_PART) == part {
            return None;
        }

        match part {
            BedPart::Head => Some((state, pos)),
            BedPart::Foot => Some((other_state, other_pos)),
        }
    }

    /// Removes both halves and explodes at the head, used when the bed rule destroys beds on use.
    fn destroy_on_use(&self, head_state: BlockStateId, world: &Arc<World>, head_pos: BlockPos) {
        world.remove_block(head_pos, false);
        let foot_pos = head_state.get_value(FACING).opposite().relative(head_pos);
        if world.get_block_state(foot_pos).get_block() == self.block {
            world.remove_block(foot_pos, false);
        }

        let (x, y, z) = head_pos.get_center();
        let center = DVec3::new(x, y, z);
        let mut options =
            ExplosionOptions::new(center, EXPLOSION_RADIUS, ExplosionInteraction::Block);
        options.damage_source = Some(
            DamageSource::environment(&vanilla_damage_types::BAD_RESPAWN_POINT)
                .with_source_position(center),
        );
        options.fire = true;
        world.explode(options);
    }

    const fn neighbor_direction(part: BedPart, facing: Direction) -> Direction {
        match part {
            BedPart::Foot => facing,
            BedPart::Head => facing.opposite(),
        }
    }

    pub(crate) fn find_standup_position(
        world: &Arc<World>,
        entity: &dyn Entity,
        forward_dir: Direction,
        block_pos: BlockPos,
    ) -> Option<DVec3> {
        Self::find_standup_position_with_yaw(
            world,
            entity,
            forward_dir,
            block_pos,
            entity.rotation().0,
        )
    }

    pub(crate) fn find_standup_position_with_yaw(
        world: &Arc<World>,
        entity: &dyn Entity,
        forward_dir: Direction,
        block_pos: BlockPos,
        yaw: f32,
    ) -> Option<DVec3> {
        let right = forward_dir.rotate_y_clockwise();
        let side = if right.is_facing_yaw(yaw) {
            right.opposite()
        } else {
            right
        };

        if world.get_block_state(block_pos.below()).is_bed() {
            Self::find_bunk_bed_standup_position(world, entity, forward_dir, side, block_pos)
        } else {
            let offsets = Self::bed_standup_offsets(forward_dir, side);

            if let Some(safe_pos) =
                Self::find_standup_position_at_offset(world, entity, block_pos, &offsets, true)
            {
                return Some(safe_pos);
            }

            Self::find_standup_position_at_offset(world, entity, block_pos, &offsets, false)
        }
    }

    fn find_bunk_bed_standup_position(
        world: &Arc<World>,
        entity: &dyn Entity,
        forward_dir: Direction,
        side_dir: Direction,
        block_pos: BlockPos,
    ) -> Option<DVec3> {
        let offsets = Self::bed_surround_standup_offsets(forward_dir, side_dir);
        let below = block_pos.below();
        let above_offsets = Self::bed_above_standup_offsets(forward_dir);

        for check_dangerous in [true, false] {
            for (pos, offsets) in [
                (block_pos, offsets.as_slice()),
                (below, offsets.as_slice()),
                (block_pos, above_offsets.as_slice()),
            ] {
                if let Some(pos) = Self::find_standup_position_at_offset(
                    world,
                    entity,
                    pos,
                    offsets,
                    check_dangerous,
                ) {
                    return Some(pos);
                }
            }
        }

        None
    }

    fn find_standup_position_at_offset(
        world: &Arc<World>,
        entity: &dyn Entity,
        pos: BlockPos,
        offsets: &[(i32, i32)],
        check_dangerous: bool,
    ) -> Option<DVec3> {
        for &(off_x, off_z) in offsets {
            let offset_pos = BlockPos::new(pos.x() + off_x, pos.y(), pos.z() + off_z);
            if let Some(position) = dismount_helper::find_safe_dismount_location(
                world,
                entity,
                offset_pos,
                check_dangerous,
            ) {
                return Some(position);
            }
        }

        None
    }

    #[must_use]
    const fn bed_standup_offsets(forward: Direction, side: Direction) -> [(i32, i32); 12] {
        let surround = Self::bed_surround_standup_offsets(forward, side);
        let above = Self::bed_above_standup_offsets(forward);

        [
            surround[0],
            surround[1],
            surround[2],
            surround[3],
            surround[4],
            surround[5],
            surround[6],
            surround[7],
            surround[8],
            surround[9],
            above[0],
            above[1],
        ]
    }

    #[must_use]
    const fn bed_surround_standup_offsets(forward: Direction, side: Direction) -> [(i32, i32); 10] {
        let (fx, fz) = forward.offset_xz();
        let (sx, sz) = side.offset_xz();

        [
            (sx, sz),
            (sx - fx, sz - fz),
            (sx - fx * 2, sz - fz * 2),
            (-fx * 2, -fz * 2),
            (-sx - fx * 2, -sz - fz * 2),
            (-sx - fx, -sz - fz),
            (-sx, -sz),
            (-sx + fx, -sz + fz),
            (fx, fz),
            (sx + fx, sz + fz),
        ]
    }

    #[must_use]
    const fn bed_above_standup_offsets(forward: Direction) -> [(i32, i32); 2] {
        let (fx, fz) = forward.offset_xz();
        [(0, 0), (-fx, -fz)]
    }
}

impl BlockBehavior for BedBlock {
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let facing = context.horizontal_direction();
        let head_pos = facing.relative(context.place_pos());
        let head_state = context.world.get_block_state(head_pos);
        if !head_state.can_be_replaced(context)
            || !context.world.is_block_within_world_border(head_pos)
        {
            return None;
        }

        Some(self.block.default_state().set_value(FACING, facing))
    }

    fn is_pathfindable(
        &self,
        _state: BlockStateId,
        _computation_type: PathComputationType,
    ) -> bool {
        false
    }

    fn is_bed(&self) -> bool {
        true
    }

    fn get_sleep_height(
        &self,
        state: BlockStateId,
        _world: &dyn LevelReader,
        _pos: BlockPos,
    ) -> Option<f64> {
        let shape = state.get_static_outline_shape();
        (!shape.is_empty()).then(|| shape.max(Axis::Y))
    }

    fn player_will_destroy(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
    ) -> BlockStateId {
        if !player.has_infinite_materials() || state.get_value(BED_PART) != BedPart::Foot {
            return state;
        }

        let facing = state.get_value(FACING);
        let head_pos = Self::neighbor_direction(BedPart::Foot, facing).relative(pos);
        let head_state = world.get_block_state(head_pos);
        if head_state.get_block() != self.block || head_state.get_value(BED_PART) != BedPart::Head {
            return state;
        }

        world.set_block(
            head_pos,
            vanilla_blocks::AIR.default_state(),
            UpdateFlags::UPDATE_ALL | UpdateFlags::UPDATE_SUPPRESS_DROPS,
        );
        world.destroy_block_effect(head_pos, u32::from(head_state.0), Some(player.id()));
        state
    }

    fn update_shape(
        &self,
        state: BlockStateId,
        _world: &dyn ScheduledTickAccess,
        _pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        let part = state.get_value(BED_PART);
        let facing = state.get_value(FACING);
        if direction != Self::neighbor_direction(part, facing) {
            return state;
        }

        if neighbor_state.get_block() == self.block && neighbor_state.get_value(BED_PART) != part {
            return state.set_value(OCCUPIED, neighbor_state.get_value(OCCUPIED));
        }

        vanilla_blocks::AIR.default_state()
    }

    fn set_placed_by(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _source: &PlacementSource<'_>,
    ) {
        let facing = state.get_value(FACING);
        let head_pos = facing.relative(pos);
        let head_state = state.set_value(BED_PART, BedPart::Head);

        world.set_block(head_pos, head_state, UpdateFlags::UPDATE_ALL);
    }

    fn use_without_item(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hit_result: &BlockHitResult,
        _inv: &mut InventoryAccess,
    ) -> InteractionResult {
        let Some((head_state, head_pos)) = self.head_state_and_pos(world, state, pos) else {
            return InteractionResult::Consume;
        };

        let bed_rule = &world.dimension_type.bed_rule;
        if bed_rule.destroy_on_use {
            if let Some(message) = bed_rule.error_message {
                player.send_overlay_message(&message());
            }
            self.destroy_on_use(head_state, world, head_pos);
            return InteractionResult::SuccessServer;
        }

        if head_state.get_value(OCCUPIED) {
            // Vanilla `BedBlock.kickVillagerOutOfBed`: any living entity asleep
            // on this bed is woken up and pushed off before the player is told
            // the bed is occupied.
            Self::kick_sleeping_entities_out(world, head_pos);
            player.send_overlay_message(
                &translations::BLOCK_MINECRAFT_BED_OCCUPIED.msg().component(),
            );
            return InteractionResult::SuccessServer;
        }

        if let Err(problem) =
            player.start_sleep_in_bed(head_pos, bed_rule, &vanilla_custom_stats::SLEEP_IN_BED)
            && let Some(message) = problem.message()
        {
            player.send_overlay_message(message);
        }

        InteractionResult::SuccessServer
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use steel_registry::blocks::properties::BedPart;
    use steel_registry::item_stack::ItemStack;
    use steel_registry::{REGISTRY, init_vanilla_registry, vanilla_blocks};
    use steel_utils::types::{GameType, InteractionHand};
    use steel_utils::{BlockPos, ChunkPos, Direction};

    use super::*;
    use crate::behavior::context::{BlockHitResult, PlacementOrientation, PlacementSource};
    use crate::behavior::init_behaviors;
    use crate::test_support::{
        TestLevel, TestPlayerBuilder, TestWorld, fresh_test_world, insert_ready_full_chunk,
    };

    fn bed_states(facing: Direction) -> (BlockStateId, BlockStateId) {
        let foot = vanilla_blocks::RED_BED
            .default_state()
            .set_value(BED_PART, BedPart::Foot)
            .set_value(FACING, facing)
            .set_value(OCCUPIED, false);
        let head = foot.set_value(BED_PART, BedPart::Head);
        (foot, head)
    }

    fn bed_world(name: &str, facing: Direction) -> (TestWorld, BlockPos) {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world(name);
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let foot_pos = BlockPos::new(4, 64, 4);
        let head_pos = foot_pos.relative(facing);
        let (foot, head) = bed_states(facing);
        // Place both halves without neighbour updates: vanilla never lets one
        // half exist alone, so the fixture must not trip its own removal logic.
        assert!(world.set_block(head_pos, head, UpdateFlags::UPDATE_NONE));
        assert!(world.set_block(foot_pos, foot, UpdateFlags::UPDATE_NONE));
        assert_eq!(
            world.get_block_state(head_pos).get_value(BED_PART),
            BedPart::Head
        );
        assert_eq!(
            world.get_block_state(foot_pos).get_value(BED_PART),
            BedPart::Foot
        );
        (fixture, foot_pos)
    }

    /// Player placement context looking horizontally, so the bed's `FACING`
    /// comes from the yaw rather than from the clicked face.
    fn bed_place_context<'a>(
        world: &'a Arc<World>,
        stack: &'a mut ItemStack,
        foot_pos: BlockPos,
    ) -> BlockPlaceContext<'a> {
        let source = PlacementSource::direct(
            None,
            InteractionHand::MainHand,
            stack,
            PlacementOrientation::Player {
                rotation: 0.0,
                pitch: 0.0,
            },
            false,
        );
        let hit = BlockHitResult {
            location: DVec3::new(4.5, 64.0, 4.5),
            direction: Direction::Up,
            block_pos: foot_pos,
            miss: false,
            inside: false,
            world_border_hit: false,
        };
        BlockPlaceContext::new(world, source, &hit)
    }

    /// Vanilla `BedBlock.getStateForPlacement`: the head position must be
    /// replaceable, otherwise the bed is not placed at all.
    #[test]
    fn placement_requires_a_replaceable_head_position() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("bed_placement_head");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let behavior = BedBlock::new(&vanilla_blocks::RED_BED);
        let foot_pos = BlockPos::new(4, 64, 4);
        let head_pos = foot_pos.relative(Direction::South);
        assert!(world.set_block(
            head_pos,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_ALL
        ));

        let mut stack = ItemStack::new(REGISTRY.items.by_block(&vanilla_blocks::RED_BED));
        {
            let context = bed_place_context(world, &mut stack, foot_pos);
            assert!(
                behavior.get_state_for_placement(&context).is_none(),
                "stone head must block bed placement"
            );
        }

        assert!(world.set_block(
            head_pos,
            vanilla_blocks::AIR.default_state(),
            UpdateFlags::UPDATE_ALL
        ));
        let context = bed_place_context(world, &mut stack, foot_pos);
        let placed = behavior
            .get_state_for_placement(&context)
            .expect("an empty head position must allow placement");
        assert_eq!(placed.get_value(FACING), Direction::South);
        assert_eq!(placed.get_value(BED_PART), BedPart::Foot);
    }

    /// The head is resolved from either half, which is what keeps sleeping,
    /// occupancy and destruction pointing at one block.
    #[test]
    fn head_state_and_pos_resolves_both_halves() {
        let (fixture, foot_pos) = bed_world("bed_head_lookup", Direction::South);
        let world = &fixture.world;
        let behavior = BedBlock::new(&vanilla_blocks::RED_BED);
        let head_pos = foot_pos.relative(Direction::South);

        let from_foot = behavior
            .head_state_and_pos(world, world.get_block_state(foot_pos), foot_pos)
            .expect("foot must resolve its head");
        assert_eq!(from_foot.1, head_pos);
        assert_eq!(from_foot.0.get_value(BED_PART), BedPart::Head);

        let from_head = behavior
            .head_state_and_pos(world, world.get_block_state(head_pos), head_pos)
            .expect("head must resolve itself");
        assert_eq!(from_head.1, head_pos);
    }

    /// Vanilla `BedBlock.updateShape`: removing either half removes the other,
    /// so a bed never survives as a single orphan half.
    #[test]
    fn breaking_one_half_removes_the_other() {
        let (fixture, foot_pos) = bed_world("bed_break_pair", Direction::East);
        let world = &fixture.world;
        let behavior = BedBlock::new(&vanilla_blocks::RED_BED);
        let head_pos = foot_pos.relative(Direction::East);

        let foot_state = world.get_block_state(foot_pos);
        assert_eq!(foot_state.get_value(BED_PART), BedPart::Foot);

        let survivors = behavior.update_shape(
            foot_state,
            world,
            foot_pos,
            Direction::East,
            head_pos,
            vanilla_blocks::AIR.default_state(),
        );
        assert_eq!(
            survivors.get_block(),
            &vanilla_blocks::AIR,
            "a foot whose head is gone must turn into air"
        );

        // The intact pair keeps itself alive: a matching head next to the foot
        // makes `updateShape` return the foot state unchanged (only `OCCUPIED`
        // is copied over, as vanilla does).
        let head_state = world.get_block_state(head_pos).set_value(OCCUPIED, true);
        let kept = behavior.update_shape(
            foot_state,
            world,
            foot_pos,
            Direction::East,
            head_pos,
            head_state,
        );
        assert_eq!(kept.get_block(), foot_state.get_block());
        assert!(kept.get_value(OCCUPIED));
    }

    /// Beds are not pathfindable, and they report themselves as beds so sleep
    /// goals can find them.
    #[test]
    fn beds_are_not_pathfindable_and_report_the_bed_flag() {
        init_vanilla_registry();
        let behavior = BedBlock::new(&vanilla_blocks::RED_BED);
        let state = vanilla_blocks::RED_BED.default_state();
        assert!(!behavior.is_pathfindable(state, PathComputationType::Land));
        assert!(behavior.is_bed());
    }

    /// Vanilla `BedBlock.getSleepHeight` is the shape's top, which is 9/16 for
    /// every vanilla bed.
    #[test]
    fn sleep_height_is_the_bed_surface() {
        init_vanilla_registry();
        let behavior = BedBlock::new(&vanilla_blocks::RED_BED);
        let state = vanilla_blocks::RED_BED.default_state();
        let level = TestLevel::default();
        let height = behavior
            .get_sleep_height(state, &level, BlockPos::ZERO)
            .expect("a bed has a sleep height");
        let shape_top = state.get_static_outline_shape().max(Axis::Y);
        assert!(height > 0.0, "sleep height was {height}");
        assert!(
            (height - shape_top).abs() < 1e-9,
            "sleep height {height} != {shape_top}"
        );
    }

    /// Vanilla `BedBlock.playerWillDestroy`: a creative player breaking the foot
    /// takes the head with it without dropping it.
    #[test]
    fn creative_foot_break_removes_the_head_without_drops() {
        let (fixture, foot_pos) = bed_world("bed_creative_break", Direction::North);
        let world = &fixture.world;
        let behavior = BedBlock::new(&vanilla_blocks::RED_BED);
        let head_pos = foot_pos.relative(Direction::North);

        let player = TestPlayerBuilder::new(Arc::clone(world), "BedBreaker", 4).build();
        assert!(player.set_game_mode(GameType::Creative));

        let result = behavior.player_will_destroy(
            world.get_block_state(foot_pos),
            world,
            foot_pos,
            player.as_ref(),
        );
        assert_eq!(result.get_value(BED_PART), BedPart::Foot);
        assert_eq!(
            world.get_block_state(head_pos).get_block(),
            &vanilla_blocks::AIR,
            "the head must be cleared for a creative foot break"
        );
    }

    /// A survival player gets the vanilla no-op: the head is left for the
    /// normal break path so both halves drop.
    #[test]
    fn survival_foot_break_leaves_the_head_alone() {
        let (fixture, foot_pos) = bed_world("bed_survival_break", Direction::North);
        let world = &fixture.world;
        let behavior = BedBlock::new(&vanilla_blocks::RED_BED);
        let head_pos = foot_pos.relative(Direction::North);

        let player = TestPlayerBuilder::new(Arc::clone(world), "Survivor", 5).build();
        assert_eq!(player.game_mode(), GameType::Survival);

        behavior.player_will_destroy(
            world.get_block_state(foot_pos),
            world,
            foot_pos,
            player.as_ref(),
        );
        assert_ne!(
            world.get_block_state(head_pos).get_block(),
            &vanilla_blocks::AIR,
            "a survival break must not delete the head"
        );
    }
}
