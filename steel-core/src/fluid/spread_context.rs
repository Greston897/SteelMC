//! Spread calculation context for fluid flow optimization.
//!
//! Based on vanilla's FlowingFluid.SpreadContext, this provides local caching
//! of block states and hole checks during fluid spread calculations.
//!
//! This avoids repeatedly querying the world for the same positions during
//! the recursive slope-finding algorithm.

use std::sync::Arc;

use rustc_hash::FxHashMap;
use steel_registry::blocks::properties::Direction;
use steel_registry::fluid::FluidRef;
use steel_utils::BlockPos;
use steel_utils::BlockStateId;

use crate::chunk::gameplay_chunk_lookup_cache::LocalFullChunkHolderCache;
use crate::fluid::collision::can_pass_through_wall;
use crate::fluid::conversion::is_hole_with_flowing;
use crate::world::World;

const SPREAD_GRID_RADIUS: i32 = 5;
const SPREAD_GRID_SIDE: usize = (SPREAD_GRID_RADIUS as usize) * 2 + 1;
const SPREAD_GRID_LEN: usize = SPREAD_GRID_SIDE * SPREAD_GRID_SIDE;
const HOLE_UNCACHED: u8 = 0;
const HOLE_FALSE: u8 = 1;
const HOLE_TRUE: u8 = 2;
const HORIZONTAL_DIRECTIONS: usize = 4;
const WALL_UNCACHED: u8 = 0;
const WALL_FALSE: u8 = 1;
const WALL_TRUE: u8 = 2;

/// Context for fluid spread calculations with local caching.
///
/// This is created fresh for each `get_spread()` call and caches:
/// - `BlockState` lookups by relative position
/// - Hole check results by relative position
///
/// Vanilla slope finding stays within `slope_find_distance <= 4` of the origin, so an inline
/// `11x11` stack grid handles every normal lookup with zero heap allocations and no hashing.
pub(super) struct SpreadContext<'a> {
    /// Inline cache for block states within `[-5..=5]` on X and Z.
    state_grid: [Option<BlockStateId>; SPREAD_GRID_LEN],
    /// Inline cache for hole results within `[-5..=5]` on X and Z.
    hole_grid: [u8; SPREAD_GRID_LEN],
    /// Cached horizontal wall checks indexed by source position and direction.
    wall_grid: [u8; SPREAD_GRID_LEN * HORIZONTAL_DIRECTIONS],
    /// Overflow fallback caches if a custom fluid exceeds radius 5.
    state_overflow: Option<FxHashMap<i16, BlockStateId>>,
    hole_overflow: Option<FxHashMap<i16, bool>>,
    /// Local Full-chunk holder cache shared across reads in this spread calculation.
    chunk_cache: LocalFullChunkHolderCache,
    /// Reference to world for cache misses.
    world: &'a Arc<World>,
    /// The block from which spreading originates — used to compute relative cache keys.
    origin: BlockPos,
    /// The fluid being spread.
    fluid_id: FluidRef,
    /// Pre-resolved flowing variant of `fluid_id` (avoids repeated registry key lookups).
    flowing_fluid: FluidRef,
}

impl<'a> SpreadContext<'a> {
    /// Creates a new `SpreadContext` anchored at `origin`.
    ///
    /// `origin` must be the block that triggered the spread (the block passed to
    /// `get_spread()`), matching vanilla's `new FlowingFluid.SpreadContext(level, blockPos)`.
    #[must_use]
    pub(super) const fn new(
        world: &'a Arc<World>,
        origin: BlockPos,
        fluid_id: FluidRef,
        flowing_fluid: FluidRef,
    ) -> Self {
        Self {
            state_grid: [None; SPREAD_GRID_LEN],
            hole_grid: [HOLE_UNCACHED; SPREAD_GRID_LEN],
            wall_grid: [WALL_UNCACHED; SPREAD_GRID_LEN * HORIZONTAL_DIRECTIONS],
            state_overflow: None,
            hole_overflow: None,
            chunk_cache: LocalFullChunkHolderCache::new(),
            world,
            origin,
            fluid_id,
            flowing_fluid,
        }
    }

    /// Returns the fluid being spread.
    #[must_use]
    pub(super) const fn fluid_id(&self) -> FluidRef {
        self.fluid_id
    }

    /// Returns the pre-resolved flowing variant of the fluid being spread.
    #[must_use]
    pub(super) const fn flowing_fluid(&self) -> FluidRef {
        self.flowing_fluid
    }

    /// Reads a block state at a different Y level than `origin`, reusing the local chunk cache.
    #[must_use]
    pub(super) fn get_block_state_vertical(&mut self, pos: BlockPos) -> BlockStateId {
        self.world
            .get_block_state_with_local_holder_cache(pos, &mut self.chunk_cache)
    }

    const fn grid_index(&self, pos: BlockPos) -> Option<usize> {
        let dx = pos.0.x - self.origin.0.x;
        let dz = pos.0.z - self.origin.0.z;
        if dx.unsigned_abs() <= SPREAD_GRID_RADIUS as u32
            && dz.unsigned_abs() <= SPREAD_GRID_RADIUS as u32
        {
            let col = (dx + SPREAD_GRID_RADIUS) as usize;
            let row = (dz + SPREAD_GRID_RADIUS) as usize;
            Some(col * SPREAD_GRID_SIDE + row)
        } else {
            None
        }
    }

    /// Checks and caches repeated horizontal collision-shape tests within this spread calculation.
    #[must_use]
    pub fn can_pass_through_wall(
        &mut self,
        from: BlockPos,
        from_state: BlockStateId,
        to: BlockPos,
        to_state: BlockStateId,
        direction: Direction,
    ) -> bool {
        let direction_index = match direction {
            Direction::North => 0,
            Direction::South => 1,
            Direction::East => 2,
            Direction::West => 3,
            Direction::Up | Direction::Down => {
                return can_pass_through_wall(
                    self.world,
                    from,
                    from_state,
                    to,
                    to_state,
                    direction,
                );
            }
        };
        let Some(from_index) = self.grid_index(from) else {
            return can_pass_through_wall(
                self.world,
                from,
                from_state,
                to,
                to_state,
                direction,
            );
        };
        let cache_index = from_index * HORIZONTAL_DIRECTIONS + direction_index;
        match self.wall_grid[cache_index] {
            WALL_FALSE => return false,
            WALL_TRUE => return true,
            WALL_UNCACHED => {}
            _ => unreachable!("invalid wall cache state"),
        }

        let can_pass = can_pass_through_wall(
            self.world,
            from,
            from_state,
            to,
            to_state,
            direction,
        );
        self.wall_grid[cache_index] = if can_pass { WALL_TRUE } else { WALL_FALSE };
        can_pass
    }

    /// Encodes a world position into a short cache key relative to the spread origin.
    fn encode_key(&self, pos: BlockPos) -> i16 {
        let dx = (pos.0.x - self.origin.0.x) as i8;
        let dz = (pos.0.z - self.origin.0.z) as i8;
        ((i16::from(dx) + 128) << 8) | (i16::from(dz) + 128)
    }

    /// Gets the cached block state at the given position, querying the world if not cached.
    #[must_use]
    pub fn get_block_state(&mut self, pos: BlockPos) -> BlockStateId {
        if let Some(idx) = self.grid_index(pos) {
            if let Some(state) = self.state_grid[idx] {
                return state;
            }
            let state = self
                .world
                .get_block_state_with_local_holder_cache(pos, &mut self.chunk_cache);
            self.state_grid[idx] = Some(state);
            return state;
        }

        let key = self.encode_key(pos);
        let overflow = self.state_overflow.get_or_insert_with(FxHashMap::default);
        if let Some(&state) = overflow.get(&key) {
            return state;
        }
        let state = self
            .world
            .get_block_state_with_local_holder_cache(pos, &mut self.chunk_cache);
        overflow.insert(key, state);
        state
    }

    /// Seeds a state already read by the outer spread calculation.
    pub fn cache_block_state(&mut self, pos: BlockPos, state: BlockStateId) {
        if let Some(idx) = self.grid_index(pos) {
            self.state_grid[idx] = Some(state);
            return;
        }
        let key = self.encode_key(pos);
        self.state_overflow
            .get_or_insert_with(FxHashMap::default)
            .insert(key, state);
    }

    /// Checks if the position is a hole (can fluid flow down into it?), with caching.
    #[must_use]
    pub fn is_hole(&mut self, pos: BlockPos) -> bool {
        if let Some(idx) = self.grid_index(pos) {
            let cached = self.hole_grid[idx];
            if cached != HOLE_UNCACHED {
                return cached == HOLE_TRUE;
            }
            let state = self.get_block_state(pos);
            let below = pos.below();
            let below_state = self
                .world
                .get_block_state_with_local_holder_cache(below, &mut self.chunk_cache);
            let result = is_hole_with_flowing(
                self.world,
                pos,
                state,
                below,
                below_state,
                self.fluid_id,
                self.flowing_fluid,
            );
            self.hole_grid[idx] = if result { HOLE_TRUE } else { HOLE_FALSE };
            return result;
        }

        let key = self.encode_key(pos);
        if let Some(overflow) = self.hole_overflow.as_ref()
            && let Some(&cached) = overflow.get(&key)
        {
            return cached;
        }

        let state = self.get_block_state(pos);
        let below = pos.below();
        let below_state = self
            .world
            .get_block_state_with_local_holder_cache(below, &mut self.chunk_cache);
        let result = is_hole_with_flowing(
            self.world,
            pos,
            state,
            below,
            below_state,
            self.fluid_id,
            self.flowing_fluid,
        );
        self.hole_overflow
            .get_or_insert_with(FxHashMap::default)
            .insert(key, result);
        result
    }

    /// Returns a reference to the world.
    #[must_use]
    pub(super) const fn world(&self) -> &'a Arc<World> {
        self.world
    }
}
