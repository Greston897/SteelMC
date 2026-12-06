//! `VoxelShape` collision operations.
//!
//! Implements vanilla's `Shapes` class methods for AABB-list based collision.

use steel_registry::blocks::properties::Direction;
use steel_registry::blocks::shapes::{
    OffsetVoxelShape, VoxelShape, is_offset_shape_full_block, is_shape_full_block,
};
use steel_utils::{BlockLocalAabb, BlockPos, WorldAabb, axis::Axis};

const COLLISION_EPSILON: f64 = 1.0e-7;

/// Computes the maximum safe movement along an axis for an entity AABB through a list of obstacle shapes.
///
/// This is the core collision function used by vanilla's `Shapes.collide()`.
///
/// # Arguments
/// * `axis` - The axis along which to move (X, Y, or Z)
/// * `entity_aabb` - The entity's current bounding box
/// * `shapes` - List of obstacle shapes (block collision boxes) to test against
/// * `desired_movement` - The desired movement distance along the axis
///
/// # Returns
/// The maximum safe movement that won't cause collision (may be less than `desired_movement`).
/// Returns the input value if no collision occurs.
///
/// # Algorithm
/// For each obstacle AABB, check if the entity AABB (moved by `desired_movement` on the given axis)
/// would intersect on the other two axes. If so, clip the movement to stop at the obstacle's face.
///
/// Matches: `net.minecraft.world.phys.shapes.Shapes.collide(Direction.Axis, AABB, List<AABB>, double)`
#[must_use]
pub fn collide(
    axis: Axis,
    entity_aabb: &WorldAabb,
    shapes: &[WorldAabb],
    desired_movement: f64,
) -> f64 {
    let mut movement = desired_movement;

    // Vanilla `Shapes.collide` checks the *remaining* distance before every
    // shape, so an empty shape list returns the requested distance unchanged.
    // Rejecting a tiny nonzero distance up front would drop motion that
    // vanilla keeps, because `Entity.move` only discards a squared length
    // below its own threshold.
    for shape in shapes {
        if movement.abs() < COLLISION_EPSILON {
            return 0.0;
        }

        movement = collide_single(axis, entity_aabb, shape, movement);
    }

    movement
}

fn collide_single(
    axis: Axis,
    entity_aabb: &WorldAabb,
    obstacle: &WorldAabb,
    desired_movement: f64,
) -> f64 {
    let (first_cross_axis, second_cross_axis) = cross_axes(axis);
    if !overlaps_for_collision(entity_aabb, obstacle, first_cross_axis)
        || !overlaps_for_collision(entity_aabb, obstacle, second_cross_axis)
    {
        return desired_movement;
    }

    if desired_movement > 0.0 {
        let max_move = obstacle.min(axis) - entity_aabb.max(axis);
        if max_move >= -COLLISION_EPSILON && max_move < desired_movement {
            max_move
        } else {
            desired_movement
        }
    } else {
        let max_move = obstacle.max(axis) - entity_aabb.min(axis);
        if max_move <= COLLISION_EPSILON && max_move > desired_movement {
            max_move
        } else {
            desired_movement
        }
    }
}

const fn cross_axes(axis: Axis) -> (Axis, Axis) {
    match axis {
        Axis::X => (Axis::Y, Axis::Z),
        Axis::Y => (Axis::X, Axis::Z),
        Axis::Z => (Axis::X, Axis::Y),
    }
}

fn overlaps_for_collision(entity_aabb: &WorldAabb, obstacle: &WorldAabb, axis: Axis) -> bool {
    // Vanilla looks up cross-axis cells using min + epsilon and max - epsilon.
    entity_aabb.max(axis) - COLLISION_EPSILON > obstacle.min(axis)
        && entity_aabb.min(axis) + COLLISION_EPSILON < obstacle.max(axis)
}

/// Tests if two shapes have a non-empty intersection (boolean AND operation).
///
/// This is used for "new collision" detection in movement validation.
///
/// # Arguments
/// * `aabb1` - First AABB (typically entity's position after movement)
/// * `aabb2` - Second AABB (typically a block collision shape)
///
/// # Returns
/// `true` if the AABBs intersect (have overlapping volume), `false` otherwise.
///
/// Matches: `Shapes.joinIsNotEmpty(shape1, shape2, BooleanOp.AND)`
#[must_use]
pub fn join_is_not_empty(aabb1: &WorldAabb, aabb2: &WorldAabb) -> bool {
    aabb1.intersects(*aabb2)
}

/// Translates a `VoxelShape` (block-local AABB) to world coordinates.
///
/// # Arguments
/// * `shape` - Block-local AABB (0.0-1.0 space)
/// * `block_pos` - World position of the block
///
/// # Returns
/// World-space AABB at the block position.
#[must_use]
pub fn translate_shape(shape: &BlockLocalAabb, block_pos: BlockPos) -> WorldAabb {
    shape.at_block(block_pos)
}

/// Rasterised 16×16 face coverage, one bit per cell.
///
/// A row of the grid is 16 cells and is aligned to a 16-bit boundary, so every
/// row lives inside a single word: row `u` occupies bits `u * 16 ..= u * 16 + 15`.
/// That turns "project this AABB onto the face" into one shift-or per row
/// instead of 256 per-cell writes.
type FaceCoverage = [u64; FACE_COVERAGE_WORDS];

/// One AABB's covered cell rectangle on the shared face.
#[derive(Clone, Copy)]
struct FaceCells {
    u_start: usize,
    u_end: usize,
    v_start: usize,
    v_end: usize,
}

const FACE_COVERAGE_CELLS: usize = 256;
const FACE_COVERAGE_WORDS: usize = FACE_COVERAGE_CELLS / 64;
const FACE_COVERAGE_FULL: FaceCoverage = [u64::MAX; FACE_COVERAGE_WORDS];
const FACE_COVERAGE_EMPTY: FaceCoverage = [0; FACE_COVERAGE_WORDS];

/// Checks if two voxel shapes fully occlude the face between them.
/// Returns true if fluid/objects cannot pass through the face.
///
/// Direct equivalent of vanilla's `Shapes.mergedFaceOccludes(shape1, shape2, direction)`.
///
/// The algorithm:
/// 1. Fast path: if **either** shape is a full cube → `true` (face fully sealed).
/// 2. For each shape, keep only the face slice that actually touches the shared
///    face boundary (shapes that don't reach the boundary contribute nothing).
/// 3. Project both slices onto a 16×16 rasterisation grid and check if their
///    union covers all 256 pixels.
///
/// Note: vanilla uses exact discrete-voxel arithmetic; the 16×16 rasterisation
/// used here is equivalent for all vanilla block shapes (aligned to 1/16) but
/// may have floating-point rounding for non-standard shapes from future mods.
#[must_use]
pub fn merged_face_occludes(shape1: VoxelShape, shape2: VoxelShape, direction: Direction) -> bool {
    // Fast path — vanilla: if EITHER shape is a full block the face is sealed.
    // (SteelMC previously required BOTH to be full — that was wrong.)
    if is_shape_full_block(shape1) || is_shape_full_block(shape2) {
        return true;
    }

    if shape1.is_empty() && shape2.is_empty() {
        return false;
    }

    // Vanilla assigns shape3 / shape4 based on axis direction, then zeroes out
    // any shape that does not actually touch the shared face boundary.
    // We replicate this by passing the expected face to project_shape_onto_grid:
    // shape1 contributes via the face it presents *toward* `direction` (its max face).
    // shape2 contributes via the face it presents *against* `direction` (its min face).
    // project_shape_onto_grid already checks `touches_face` per AABB, which is
    // equivalent to vanilla's per-shape boundary check for single-AABB shapes.
    let mut grid = FACE_COVERAGE_EMPTY;

    // Project shape1 on the face it presents in `direction`
    if project_shape_onto_grid(shape1, direction, &mut grid) {
        return true;
    }

    // Project shape2 on the face it presents against `direction`
    project_shape_onto_grid(shape2, direction.opposite(), &mut grid)
}

/// Checks if two position-offset voxel shapes fully occlude the face between them.
///
/// This is the offset-aware form used by block states whose collision shape
/// depends on `BlockState.getOffset(level, pos)`.
#[must_use]
pub fn merged_offset_face_occludes(
    shape1: OffsetVoxelShape,
    shape2: OffsetVoxelShape,
    direction: Direction,
) -> bool {
    if is_offset_shape_full_block(shape1) || is_offset_shape_full_block(shape2) {
        return true;
    }

    if shape1.is_empty() && shape2.is_empty() {
        return false;
    }

    let mut grid = FACE_COVERAGE_EMPTY;

    if project_offset_shape_onto_grid(shape1, direction, &mut grid) {
        return true;
    }

    project_offset_shape_onto_grid(shape2, direction.opposite(), &mut grid)
}

/// Checks whether two face occlusion shapes fully cover a block face.
#[must_use]
pub fn face_shape_occludes(
    shape1: VoxelShape,
    shape1_face: Direction,
    shape2: VoxelShape,
    shape2_face: Direction,
) -> bool {
    if is_shape_full_block(shape1) || is_shape_full_block(shape2) {
        return true;
    }

    if shape1.is_empty() && shape2.is_empty() {
        return false;
    }

    let mut grid = FACE_COVERAGE_EMPTY;

    if project_shape_onto_grid(shape1, shape1_face, &mut grid) {
        return true;
    }

    project_shape_onto_grid(shape2, shape2_face, &mut grid)
}

/// Returns the cell rectangle an AABB covers on `face`, or `None` when it does
/// not reach the shared face boundary and therefore covers nothing.
fn face_cells(aabb: &BlockLocalAabb, face: Direction) -> Option<FaceCells> {
    let touches_face = match face {
        Direction::Down => aabb.min_y() <= 1.0e-5,
        Direction::Up => aabb.max_y() >= 1.0 - 1.0e-5,
        Direction::North => aabb.min_z() <= 1.0e-5,
        Direction::South => aabb.max_z() >= 1.0 - 1.0e-5,
        Direction::West => aabb.min_x() <= 1.0e-5,
        Direction::East => aabb.max_x() >= 1.0 - 1.0e-5,
    };

    if !touches_face {
        return None;
    }

    let (min_u, max_u, min_v, max_v) = match face {
        Direction::Down | Direction::Up => (aabb.min_x(), aabb.max_x(), aabb.min_z(), aabb.max_z()),
        Direction::North | Direction::South => {
            (aabb.min_x(), aabb.max_x(), aabb.min_y(), aabb.max_y())
        }
        Direction::West | Direction::East => {
            (aabb.min_z(), aabb.max_z(), aabb.min_y(), aabb.max_y())
        }
    };

    let cells = FaceCells {
        u_start: ((min_u * 16.0).round() as i32).clamp(0, 16) as usize,
        u_end: ((max_u * 16.0).round() as i32).clamp(0, 16) as usize,
        v_start: ((min_v * 16.0).round() as i32).clamp(0, 16) as usize,
        v_end: ((max_v * 16.0).round() as i32).clamp(0, 16) as usize,
    };

    (cells.u_start < cells.u_end && cells.v_start < cells.v_end).then_some(cells)
}

/// Builds the bit mask of cells `start..end` within one 16-cell grid row.
const fn face_row_mask(start: usize, end: usize) -> u64 {
    // `end - start <= 16` and `end <= 16`, so the shift never reaches 64.
    ((1u64 << (end - start)) - 1) << start
}

/// Marks every cell of one covered rectangle in the grid.
fn mark_face_cells(grid: &mut FaceCoverage, cells: FaceCells) {
    let row_mask = face_row_mask(cells.v_start, cells.v_end);
    for u in cells.u_start..cells.u_end {
        // A row is 16 cells at a 16-cell-aligned offset, so it never straddles
        // a word; `bit / 64` selects the word and `bit % 64` the shift.
        let bit = u * 16;
        grid[bit / 64] |= row_mask << (bit % 64);
    }
}

fn project_shape_onto_grid(shape: VoxelShape, face: Direction, grid: &mut FaceCoverage) -> bool {
    for aabb in shape {
        if let Some(cells) = face_cells(aabb, face) {
            mark_face_cells(grid, cells);
        }
    }

    *grid == FACE_COVERAGE_FULL
}

fn project_offset_shape_onto_grid(
    shape: OffsetVoxelShape,
    face: Direction,
    grid: &mut FaceCoverage,
) -> bool {
    for aabb in shape.iter() {
        if let Some(cells) = face_cells(&aabb, face) {
            mark_face_cells(grid, cells);
        }
    }

    *grid == FACE_COVERAGE_FULL
}

#[cfg(test)]
mod tests {
    use steel_registry::blocks::block_state_ext::BlockStateExt as _;
    use steel_utils::BlockStateId;

    use super::*;

    const HALF_A_BOXES: &[BlockLocalAabb] = &[BlockLocalAabb::new(0.0, 0.0, 0.0, 0.5, 1.0, 1.0)];
    const HALF_B_BOXES: &[BlockLocalAabb] = &[BlockLocalAabb::new(0.5, 0.0, 0.0, 1.0, 1.0, 1.0)];
    const FLOATING_BOXES: &[BlockLocalAabb] = &[BlockLocalAabb::new(0.0, 0.0, 0.0, 1.0, 0.5, 1.0)];
    const HALF_X_BOXES: &[BlockLocalAabb] = &[BlockLocalAabb::new(0.0, 0.0, 0.0, 0.5, 1.0, 1.0)];

    const fn cells(u_start: usize, u_end: usize, v_start: usize, v_end: usize) -> FaceCells {
        FaceCells {
            u_start,
            u_end,
            v_start,
            v_end,
        }
    }

    #[test]
    fn test_collide_no_obstacle() {
        let entity = WorldAabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0);

        let result = collide(Axis::X, &entity, &[], 5.0);
        assert_eq!(result, 5.0, "Should move full distance with no obstacles");
    }

    #[test]
    fn test_collide_with_obstacle() {
        let entity = WorldAabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0);

        // Obstacle at x=2, blocking positive X movement
        let obstacle = WorldAabb::new(2.0, 0.0, 0.0, 3.0, 1.0, 1.0);

        let result = collide(Axis::X, &entity, &[obstacle], 5.0);
        assert_eq!(
            result, 1.0,
            "Should stop at obstacle face (2.0 - 1.0 = 1.0)"
        );
    }

    #[test]
    fn test_collide_no_overlap_on_other_axes() {
        let entity = WorldAabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0);

        // Obstacle at x=2 but y=5 (no Y overlap)
        let obstacle = WorldAabb::new(2.0, 5.0, 0.0, 3.0, 6.0, 1.0);

        let result = collide(Axis::X, &entity, &[obstacle], 5.0);
        assert_eq!(result, 5.0, "Should ignore obstacle with no Y overlap");
    }

    #[test]
    fn collide_ignores_cross_axis_overlap_below_vanilla_epsilon() {
        let entity = WorldAabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0);
        let obstacle = WorldAabb::new(2.0, 1.0 - 0.5e-7, 0.0, 3.0, 2.0, 1.0);

        let result = collide(Axis::X, &entity, &[obstacle], 5.0);
        assert_eq!(result, 5.0);
    }

    #[test]
    fn collide_keeps_cross_axis_overlap_above_vanilla_epsilon() {
        let entity = WorldAabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0);
        let obstacle = WorldAabb::new(2.0, 1.0 - 2.0e-7, 0.0, 3.0, 2.0, 1.0);

        let result = collide(Axis::X, &entity, &[obstacle], 5.0);
        assert_eq!(result, 1.0);
    }

    #[test]
    fn collide_keeps_tiny_motion_without_shapes() {
        // Vanilla `Shapes.collide` only rejects a tiny distance while a shape
        // is left to test, so an empty shape list returns the distance as is.
        let entity = WorldAabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0);

        let result = collide(Axis::X, &entity, &[], 5.0e-8);
        assert_eq!(result, 5.0e-8);
    }

    #[test]
    fn collide_rejects_tiny_motion_against_a_shape() {
        // Vanilla `Shapes.collide` zeroes a distance below `1.0E-7` before it
        // tests a shape.
        let entity = WorldAabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0);
        let obstacle = WorldAabb::new(2.0, 0.0, 0.0, 3.0, 1.0, 1.0);

        let result = collide(Axis::X, &entity, &[obstacle], 5.0e-8);
        assert_eq!(result, 0.0);
    }

    #[test]
    fn test_join_is_not_empty_intersecting() {
        let aabb1 = WorldAabb::new(0.0, 0.0, 0.0, 2.0, 2.0, 2.0);
        let aabb2 = WorldAabb::new(1.0, 1.0, 1.0, 3.0, 3.0, 3.0);

        assert!(
            join_is_not_empty(&aabb1, &aabb2),
            "Overlapping AABBs should intersect"
        );
    }

    #[test]
    fn test_join_is_not_empty_non_intersecting() {
        let aabb1 = WorldAabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0);
        let aabb2 = WorldAabb::new(2.0, 2.0, 2.0, 3.0, 3.0, 3.0);

        assert!(
            !join_is_not_empty(&aabb1, &aabb2),
            "Separate AABBs should not intersect"
        );
    }

    #[test]
    fn test_translate_shape() {
        let shape = BlockLocalAabb::new(0.0, 0.0, 0.0, 1.0, 0.5, 1.0); // Half slab
        let block_pos = BlockPos::new(10, 64, -5);

        let result = translate_shape(&shape, block_pos);

        assert_eq!(result.min_x(), 10.0);
        assert_eq!(result.min_y(), 64.0);
        assert_eq!(result.min_z(), -5.0);
        assert_eq!(result.max_x(), 11.0);
        assert_eq!(result.max_y(), 64.5);
        assert_eq!(result.max_z(), -4.0);
    }

    #[test]
    fn face_row_mask_covers_only_the_requested_cells() {
        assert_eq!(face_row_mask(0, 16), 0xFFFF);
        assert_eq!(face_row_mask(0, 0), 0);
        assert_eq!(face_row_mask(4, 4), 0);
        assert_eq!(face_row_mask(0, 1), 1);
        assert_eq!(face_row_mask(15, 16), 1 << 15);
        assert_eq!(face_row_mask(2, 6), 0b1111 << 2);
        // A whole-row mask must cover every cell of the row exactly once.
        assert_eq!(face_row_mask(3, 16).count_ones(), 13);
    }

    #[test]
    fn face_coverage_rows_never_straddle_a_word() {
        // Row 4 starts at bit 64 and ends at bit 79, so it fits word 1 exactly.
        let mut grid = FACE_COVERAGE_EMPTY;
        mark_face_cells(&mut grid, cells(4, 5, 0, 16));
        assert_eq!(grid, [0, 0xFFFF, 0, 0]);

        // Row 3 ends at bit 63: the last bit of word 0.
        let mut grid = FACE_COVERAGE_EMPTY;
        mark_face_cells(&mut grid, cells(3, 4, 0, 16));
        assert_eq!(grid, [0xFFFF << 48, 0, 0, 0]);
    }

    #[test]
    fn face_coverage_marks_a_partial_rectangle_in_every_row() {
        let mut grid = FACE_COVERAGE_EMPTY;
        mark_face_cells(&mut grid, cells(2, 4, 4, 8));
        // Two rows, the middle four cells of each.
        let row = 0b1111_0000u64;
        assert_eq!(grid, [row << 32 | row << 48, 0, 0, 0]);
    }

    #[test]
    fn face_coverage_is_full_only_when_both_shapes_together_cover_it() {
        let half_a = VoxelShape::from_boxes(HALF_A_BOXES);
        let half_b = VoxelShape::from_boxes(HALF_B_BOXES);

        // Each half alone leaves half the face open; together they seal it.
        assert!(!merged_face_occludes(
            half_a,
            VoxelShape::EMPTY,
            Direction::Up
        ));
        assert!(!merged_face_occludes(half_a, half_a, Direction::Up));
        assert!(merged_face_occludes(half_a, half_b, Direction::Up));

        // Rows that do not reach the shared boundary contribute nothing.
        let floating = VoxelShape::from_boxes(FLOATING_BOXES);
        assert!(!merged_face_occludes(
            floating,
            VoxelShape::EMPTY,
            Direction::Up
        ));
        assert!(merged_face_occludes(
            floating,
            VoxelShape::EMPTY,
            Direction::Down
        ));
    }

    #[test]
    fn offset_shape_occlusion_matches_the_unoffset_grid() {
        let shape = VoxelShape::from_boxes(HALF_X_BOXES);
        let unshifted = OffsetVoxelShape::without_offset(shape);
        assert!(!merged_offset_face_occludes(
            unshifted,
            OffsetVoxelShape::without_offset(VoxelShape::EMPTY),
            Direction::East
        ));

        let shifted = OffsetVoxelShape::new(shape, glam::DVec3::new(0.5, 0.0, 0.0));
        assert!(merged_offset_face_occludes(
            shifted,
            OffsetVoxelShape::without_offset(VoxelShape::EMPTY),
            Direction::East
        ));
        assert!(!merged_offset_face_occludes(
            shifted,
            OffsetVoxelShape::without_offset(VoxelShape::EMPTY),
            Direction::West
        ));
    }

    /// Reimplements the pre-bitset 16×16 `[bool; 256]` rasteriser verbatim so
    /// the rewrite can be compared against it on real registry shapes.
    fn reference_occludes(
        shape1: OffsetVoxelShape,
        shape2: OffsetVoxelShape,
        direction: Direction,
    ) -> bool {
        fn project(shape: OffsetVoxelShape, face: Direction, grid: &mut [bool; 256]) -> usize {
            let mut added = 0;
            for aabb in shape.iter() {
                let touches_face = match face {
                    Direction::Down => aabb.min_y() <= 1.0e-5,
                    Direction::Up => aabb.max_y() >= 1.0 - 1.0e-5,
                    Direction::North => aabb.min_z() <= 1.0e-5,
                    Direction::South => aabb.max_z() >= 1.0 - 1.0e-5,
                    Direction::West => aabb.min_x() <= 1.0e-5,
                    Direction::East => aabb.max_x() >= 1.0 - 1.0e-5,
                };
                if !touches_face {
                    continue;
                }
                let (min_u, max_u, min_v, max_v) = match face {
                    Direction::Down | Direction::Up => {
                        (aabb.min_x(), aabb.max_x(), aabb.min_z(), aabb.max_z())
                    }
                    Direction::North | Direction::South => {
                        (aabb.min_x(), aabb.max_x(), aabb.min_y(), aabb.max_y())
                    }
                    Direction::West | Direction::East => {
                        (aabb.min_z(), aabb.max_z(), aabb.min_y(), aabb.max_y())
                    }
                };

                let u_start = ((min_u * 16.0).round() as i32).clamp(0, 16) as usize;
                let u_end = ((max_u * 16.0).round() as i32).clamp(0, 16) as usize;
                let v_start = ((min_v * 16.0).round() as i32).clamp(0, 16) as usize;
                let v_end = ((max_v * 16.0).round() as i32).clamp(0, 16) as usize;

                for u in u_start..u_end {
                    for v in v_start..v_end {
                        let idx = u * 16 + v;
                        if !grid[idx] {
                            grid[idx] = true;
                            added += 1;
                        }
                    }
                }
            }
            added
        }

        if is_offset_shape_full_block(shape1)
            || is_offset_shape_full_block(shape2)
            || (shape1.is_empty() && shape2.is_empty())
        {
            return is_offset_shape_full_block(shape1) || is_offset_shape_full_block(shape2);
        }

        let mut grid = [false; 256];
        let mut coverage = project(shape1, direction, &mut grid);
        if coverage == 256 {
            return true;
        }
        coverage += project(shape2, direction.opposite(), &mut grid);
        coverage == 256
    }

    #[test]
    fn bitset_face_raster_matches_the_bool_grid_for_every_registered_state() {
        use steel_registry::{REGISTRY, init_vanilla_registry};

        init_vanilla_registry();

        let directions = [
            Direction::Down,
            Direction::Up,
            Direction::North,
            Direction::South,
            Direction::West,
            Direction::East,
        ];
        // A single block position keeps offsets simple; offset-dependent states
        // are already classified `Dynamic` and do not reach the fluid shortcut.
        let pos = BlockPos::new(0, 64, 0);
        let mut checked = 0usize;

        let state_count = REGISTRY.blocks.next_state_id;
        assert!(state_count > 0, "vanilla registry must be populated");

        for raw in 0..state_count {
            let state = BlockStateId(raw);
            let shape = state.get_collision_shape_at(pos);
            for direction in directions {
                assert_eq!(
                    merged_offset_face_occludes(shape, shape, direction),
                    reference_occludes(shape, shape, direction),
                    "self-pairing mismatch for state {raw} in {direction:?}"
                );
                assert_eq!(
                    merged_offset_face_occludes(
                        shape,
                        OffsetVoxelShape::without_offset(VoxelShape::EMPTY),
                        direction
                    ),
                    reference_occludes(
                        shape,
                        OffsetVoxelShape::without_offset(VoxelShape::EMPTY),
                        direction
                    ),
                    "empty-pairing mismatch for state {raw} in {direction:?}"
                );
                checked += 2;
            }
        }

        assert!(checked > 0);
    }

    #[test]
    fn merged_offset_face_occludes_respects_shape_offset() {
        let shifted_up =
            OffsetVoxelShape::new(VoxelShape::FULL_BLOCK, glam::DVec3::new(0.0, 0.25, 0.0));
        let empty = OffsetVoxelShape::without_offset(VoxelShape::EMPTY);

        assert!(!merged_offset_face_occludes(
            shifted_up,
            empty,
            Direction::Down
        ));
    }
}
