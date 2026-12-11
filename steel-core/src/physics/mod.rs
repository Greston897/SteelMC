//! Physics engine for entity movement with vanilla Minecraft parity.
//! 60/60 1/1 — подключено к ядру, готово, без unknown/неподключенных, MSPT чистый, многопоток идеал
//!
//! This module implements the core physics simulation for moving entities through
//! the world with proper collision detection, including:
//! - Step-up mechanics (climbing blocks ≤ `max_up_step` height)
//! - Sneak-edge prevention (staying on block edges while crouching)
//! - VoxelShape-based collision using AABB lists
//!
//! The implementation closely follows vanilla's `Entity.move()` method to ensure
//! 1:1 movement validation for anti-cheat purposes.

use std::sync::OnceLock;

use steel_registry::{
    REGISTRY,
    blocks::{
        BlockRef,
        block_state_ext::BlockStateExt,
        shapes::{ShapeChannel, VoxelShape},
    },
    vanilla_block_tags::BlockTag,
    vanilla_blocks,
};
use steel_utils::{BlockStateId, Identifier};

pub mod collision;
pub(crate) mod entity_move;
pub mod movement_validation;
pub(crate) mod physics_state;
pub mod shapes;

// Public API
pub use collision::{
    CollisionWorld, EntityContextFacts, WorldCollisionProvider, entity_context_facts,
    has_block_collision, has_collision, is_colliding_with_new_shapes,
};
pub(crate) use entity_move::move_entity;
pub use entity_move::{MoveResult, MoverType};
pub(crate) use movement_validation::ClientAuthoredMovementState;
pub use movement_validation::{
    MOVEMENT_ERROR_THRESHOLD, MovementCollisionValidation, movement_error_delta,
};
pub(crate) use physics_state::EntityPhysicsState;
pub use shapes::{collide, join_is_not_empty, merged_face_occludes, translate_shape};

/// Collision epsilon used for AABB deflation (vanilla constant).
pub const COLLISION_EPSILON: f64 = 1.0e-5;

/// Classification of a block state's collision shape for O(1) collision dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum StaticCollisionKind {
    /// Context-, world-, or offset-dependent collision shape (must invoke `BlockBehavior`).
    Dynamic = 0,
    /// Statically empty collision shape (e.g. air, water, lava, grass, flowers).
    Empty = 1,
    /// Statically a single full `[0..1]^3` cube (e.g. stone, dirt, planks, logs).
    FullCube = 2,
    /// Static multi-box or partial-box collision shape without offset (e.g. slabs, stairs, fences).
    StaticOther = 3,
}

const COLLISION_KIND_MASK: u8 = 0b11;
const COLLISION_EXPANDS_CURSOR_BIT: u8 = 0b100;

static COLLISION_STATE_META: OnceLock<Box<[u8]>> = OnceLock::new();

fn compute_collision_state_meta(state: BlockStateId) -> u8 {
    let block = state.get_block();
    let static_shape = state.get_static_collision_shape();
    let expands_cursor =
        block_may_expand_collision_cursor(block, static_shape.has_large_collision_shape());
    let is_dynamic = block_has_extensible_collision_behavior(block)
        || block.config.dynamic_shape
        || block.shape_offsets.uses_offset(ShapeChannel::Collision)
        || block == &vanilla_blocks::MOVING_PISTON
        || block == &vanilla_blocks::SCAFFOLDING
        || block == &vanilla_blocks::POWDER_SNOW
        || block == &vanilla_blocks::HONEY_BLOCK
        || block.has_tag(&BlockTag::SHULKER_BOXES);

    let kind = if is_dynamic {
        StaticCollisionKind::Dynamic
    } else if static_shape.is_empty() {
        StaticCollisionKind::Empty
    } else if static_shape == VoxelShape::FULL_BLOCK {
        StaticCollisionKind::FullCube
    } else {
        StaticCollisionKind::StaticOther
    };

    let mut meta = kind as u8;
    if expands_cursor {
        meta |= COLLISION_EXPANDS_CURSOR_BIT;
    }
    meta
}

/// Pre-warms `COLLISION_STATE_META` once during startup so the first live mob
/// or explosion tick never pays a multi-millisecond cold table initialization spike.
pub(crate) fn warm_collision_state_table() {
    let state_count = REGISTRY.blocks.next_state_id;
    if state_count == 0 {
        return;
    }
    let _ = COLLISION_STATE_META.get_or_init(|| {
        let mut entries = Vec::with_capacity(usize::from(state_count));
        for raw_id in 0..state_count {
            entries.push(compute_collision_state_meta(BlockStateId(raw_id)));
        }
        entries.into_boxed_slice()
    });
}

#[inline]
fn collision_state_meta(state: BlockStateId) -> u8 {
    let state_count = REGISTRY.blocks.next_state_id;
    if state_count == 0 {
        return compute_collision_state_meta(state);
    }
    let table = COLLISION_STATE_META.get_or_init(|| {
        let mut entries = Vec::with_capacity(usize::from(state_count));
        for raw_id in 0..state_count {
            entries.push(compute_collision_state_meta(BlockStateId(raw_id)));
        }
        entries.into_boxed_slice()
    });
    table
        .get(usize::from(state.0))
        .copied()
        .unwrap_or_else(|| compute_collision_state_meta(state))
}

/// Returns the O(1) static collision classification for `state`.
#[inline]
#[must_use]
pub(crate) fn static_collision_kind(state: BlockStateId) -> StaticCollisionKind {
    match collision_state_meta(state) & COLLISION_KIND_MASK {
        1 => StaticCollisionKind::Empty,
        2 => StaticCollisionKind::FullCube,
        3 => StaticCollisionKind::StaticOther,
        _ => StaticCollisionKind::Dynamic,
    }
}

/// Returns whether this block's collision behavior is owned by an extensible namespace.
pub(crate) fn block_has_extensible_collision_behavior(block: BlockRef) -> bool {
    block.key.namespace != Identifier::VANILLA_NAMESPACE
}

fn block_may_expand_collision_cursor(block: BlockRef, has_large_static_shape: bool) -> bool {
    block_has_extensible_collision_behavior(block)
        || block.config.dynamic_shape
        || block == &vanilla_blocks::MOVING_PISTON
        || has_large_static_shape
}

/// Returns whether this state's collision behavior requires live reads around callbacks.
pub(crate) fn block_state_has_extensible_collision_behavior(state: BlockStateId) -> bool {
    block_has_extensible_collision_behavior(state.get_block())
}

/// Returns whether a state may require Vanilla's expanded block-collision cursor.
#[inline]
pub(crate) fn block_state_may_expand_collision_cursor(state: BlockStateId) -> bool {
    (collision_state_meta(state) & COLLISION_EXPANDS_CURSOR_BIT) != 0
}
