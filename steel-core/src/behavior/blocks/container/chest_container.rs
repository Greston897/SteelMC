//! Vanilla `ChestBlock` / `DoubleBlockCombiner` container composition.

use std::sync::Arc;

use smallvec::SmallVec;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::{BlockStateProperties, ChestType};
use steel_registry::vanilla_block_tags::BlockTag;
use steel_utils::{BlockPos, Downcast as _, WorldAabb};

use crate::block_entity::{BlockEntity as _, entities::ChestBlockEntity};
use crate::entity::entities::CatEntity;
use crate::inventory::lock::ContainerRef;
use crate::world::{SignalGetter as _, World};

/// Resolves a chest as one or two containers in Vanilla `CompoundContainer`
/// order: the `RIGHT` half supplies slots `0..27`, and the `LEFT` half supplies
/// slots `27..54`, regardless of which half was queried.
///
/// Like `DoubleBlockCombiner` neighbour combination, an incomplete or mismatched
/// pair falls back to the queried single chest. Automation passes
/// `ignoreBeingBlocked = true`; menus and comparators pass `false`, in which
/// case a blocked half makes the whole composed result unavailable.
#[must_use]
pub(crate) fn chest_containers_at(
    world: &World,
    pos: BlockPos,
    ignore_being_blocked: bool,
) -> Option<SmallVec<[ContainerRef; 2]>> {
    let block_entity = world.get_block_entity(pos)?;
    if block_entity.downcast_ref::<ChestBlockEntity>().is_none()
        || block_entity.container_ref().is_none()
    {
        return None;
    }
    if !ignore_being_blocked && is_chest_blocked_at(world, pos) {
        return None;
    }
    // Do not call `ContainerRef::from_block_entity` yet: it unpacks loot, and a
    // queried LEFT half must still unpack after RIGHT in a valid pair.
    let single = || -> Option<SmallVec<[ContainerRef; 2]>> {
        let mut containers = SmallVec::new();
        containers.push(ContainerRef::from_block_entity(Arc::clone(&block_entity))?);
        Some(containers)
    };
    let state = world.get_block_state(pos);
    let chest_type = state.try_get_value(&BlockStateProperties::CHEST_TYPE)?;
    if chest_type == ChestType::Single {
        return single();
    }

    let is_copper = state.get_block().has_tag(&BlockTag::COPPER_CHESTS);
    let facing = if is_copper {
        state.try_get_value(&BlockStateProperties::FACING)?
    } else {
        state.try_get_value(&BlockStateProperties::HORIZONTAL_FACING)?
    };
    let connected = if chest_type == ChestType::Left {
        facing.rotate_y_clockwise()
    } else {
        facing.rotate_y_counter_clockwise()
    };
    let expected_neighbor_type = match chest_type {
        ChestType::Left => ChestType::Right,
        ChestType::Right => ChestType::Left,
        ChestType::Single => unreachable!("single chest returned above"),
    };
    let neighbor_pos = connected.relative(pos);
    let neighbor_state = world.get_block_state(neighbor_pos);
    // `ChestBlock.combine` requires the exact same block even for the copper
    // family; copper placement/updateShape normalizes the paired variant first.
    let can_connect = neighbor_state.get_block() == state.get_block();
    let neighbor_facing = if is_copper {
        neighbor_state.try_get_value(&BlockStateProperties::FACING)
    } else {
        neighbor_state.try_get_value(&BlockStateProperties::HORIZONTAL_FACING)
    };
    if !can_connect
        || neighbor_state.try_get_value(&BlockStateProperties::CHEST_TYPE)
            != Some(expected_neighbor_type)
        || neighbor_facing != Some(facing)
    {
        return single();
    }
    if !ignore_being_blocked && is_chest_blocked_at(world, neighbor_pos) {
        return None;
    }
    let Some(neighbor_entity) = world.get_block_entity(neighbor_pos) else {
        return single();
    };
    if neighbor_entity.downcast_ref::<ChestBlockEntity>().is_none()
        || neighbor_entity.container_ref().is_none()
    {
        return single();
    }

    let (first, second) = if chest_type == ChestType::Right {
        (&block_entity, &neighbor_entity)
    } else {
        (&neighbor_entity, &block_entity)
    };
    let mut ordered = SmallVec::new();
    ordered.push(ContainerRef::from_block_entity(Arc::clone(first))?);
    ordered.push(ContainerRef::from_block_entity(Arc::clone(second))?);
    Some(ordered)
}

/// Vanilla `ChestBlock.isChestBlockedAt`: a full redstone-conducting block
/// above the chest or a sitting cat in the one-block box directly above it.
fn is_chest_blocked_at(world: &World, pos: BlockPos) -> bool {
    let above = pos.above();
    let above_state = world.get_block_state(above);
    if world.is_redstone_conductor(above_state, above) {
        return true;
    }
    let x = f64::from(pos.x());
    let y = f64::from(pos.y());
    let z = f64::from(pos.z());
    let bounds = WorldAabb::new(x, y + 1.0, z, x + 1.0, y + 2.0, z + 1.0);
    world.get_entities_in_aabb(&bounds).iter().any(|entity| {
        entity
            .downcast_ref::<CatEntity>()
            .is_some_and(CatEntity::is_sitting)
    })
}
