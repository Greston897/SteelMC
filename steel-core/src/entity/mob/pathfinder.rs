use std::sync::Arc;

use glam::DVec3;
use steel_math::fast_floor;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::{vanilla_attributes, vanilla_blocks};
use steel_utils::{BlockPos, ChunkPos};

use super::{Mob, TARGET_REACH_DISTANCE_SQR};
use crate::chunk::gameplay_chunk_lookup_cache::LocalFullChunkHolderCache;
use crate::entity::ai::goal::{Goal, GoalControl};
use crate::entity::ai::navigation::{
    AsyncJobIntent, AsyncPathApplication, NavigationPathRequest, NavigationRecomputeRequest,
    NavigationTickContext,
};
use crate::entity::ai::path::Path;
use crate::entity::ai::path_jobs::{PathSearchInputs, submit_path_job};
use crate::entity::ai::walk::{MobPathSettings, WalkNodeEvaluator};
use crate::entity::{Entity, LivingEntity, SharedEntity};
use crate::physics::{WorldCollisionProvider, entity_context_facts};
use crate::world::{LevelReader, World};

pub(super) const LEASH_CLOSE_RANGE_WANTED_DISTANCE: f64 = 2.0;

pub(super) fn tick_path_navigation_target<M: Mob + ?Sized>(
    mob: &M,
    world: &Arc<World>,
    game_time: i64,
    can_update_path: bool,
) {
    let (target, speed_modifier) = {
        let mut navigation = mob.mob_base().navigation().lock();
        if navigation.is_done() {
            return;
        }
        let ground_mob_position =
            ground_navigation_temp_mob_pos(mob, world.as_ref(), navigation.can_float());
        let context = NavigationTickContext {
            ground_mob_position,
            mob_position: mob.position(),
            mob_bounding_box_width: mob.bounding_box().width(),
            mob_speed: mob.get_speed(),
            game_time,
        };
        let next_target = if can_update_path {
            navigation.next_move_target(context)
        } else {
            navigation.next_move_target_without_path_update(context, mob.on_ground())
        };
        let Some(target) = next_target else {
            return;
        };
        target
    };

    let target_pos = BlockPos::containing(target.x, target.y, target.z);
    let ground_y = if world.get_block_state(target_pos.below()).is_air() {
        target.y
    } else {
        WalkNodeEvaluator::floor_level(world.as_ref(), target_pos)
    };
    mob.set_wanted_position(DVec3::new(target.x, ground_y, target.z), speed_modifier);
}

fn ground_navigation_temp_mob_pos<M: Mob + ?Sized>(
    mob: &M,
    world: &World,
    can_float: bool,
) -> DVec3 {
    let position = mob.position();
    DVec3::new(
        position.x,
        f64::from(ground_navigation_surface_y(mob, world, can_float)),
        position.z,
    )
}

fn ground_navigation_surface_y<M: Mob + ?Sized>(mob: &M, world: &World, can_float: bool) -> i32 {
    if !mob.is_in_water() || !can_float {
        return fast_floor(mob.position().y + 0.5);
    }

    let position = mob.position();
    let block_y = mob.block_position().y();
    let mut surface = block_y;
    let mut chunk_cache = LocalFullChunkHolderCache::new();
    let mut state = world.get_block_state_with_local_holder_cache(
        BlockPos::containing(position.x, f64::from(surface), position.z),
        &mut chunk_cache,
    );
    let mut steps = 0;
    while state.get_block() == &vanilla_blocks::WATER {
        surface += 1;
        state = world.get_block_state_with_local_holder_cache(
            BlockPos::containing(position.x, f64::from(surface), position.z),
            &mut chunk_cache,
        );
        steps += 1;
        if steps > 16 {
            return block_y;
        }
    }

    surface
}

pub trait PathfinderMob: Mob {
    /// Vanilla `RangedAttackMob.performRangedAttack`.
    ///
    /// Ranged mobs override this; melee-only mobs keep the no-op default so
    /// [`crate::entity::ai::goal::RangedAttackGoal`] stays usable everywhere.
    fn perform_ranged_attack(
        &self,
        _self_entity: &SharedEntity,
        _target: &SharedEntity,
        _power: f32,
    ) {
    }

    fn controlled_pathfinder_vehicle(&self) -> Option<SharedEntity> {
        let vehicle = self.controlled_mob_vehicle()?;
        vehicle.as_pathfinder_mob()?;
        Some(vehicle)
    }

    /// Scores pathfinding positions: animals favor light, monsters darkness.
    fn get_walk_target_value(&self, pos: BlockPos) -> f32 {
        if let Some(monster) = self.as_monster() {
            monster.get_walk_target_value_monster(pos)
        } else if let Some(animal) = self.as_animal() {
            animal.animal_walk_target_value(pos)
        } else {
            0.0
        }
    }

    fn can_update_path(&self) -> bool {
        self.on_ground() || self.is_in_water() || self.is_in_lava() || self.is_passenger()
    }

    fn can_path_to_targets_below_surface(&self) -> bool {
        if let Some(vehicle) = self.controlled_pathfinder_vehicle()
            && let Some(pathfinder) = vehicle.as_pathfinder_mob()
        {
            return pathfinder.can_path_to_targets_below_surface();
        }

        self.mob_base()
            .navigation()
            .lock()
            .can_path_to_targets_below_surface()
    }

    fn can_reach_living_target(&self, target: &dyn LivingEntity) -> bool {
        let target_pos = target.block_position();
        self.create_path_to(target_pos, 0)
            .is_some_and(|path| path_end_node_can_reach_target(&path, target_pos))
    }

    fn tick_pathfinder_path_navigation(&self) {
        let Some(world) = self.level() else {
            return;
        };
        let game_time = world.game_time();
        let (recompute_request, async_completed) = {
            let mut navigation = self.mob_base().navigation().lock();
            navigation.tick();
            // Order matters: while a job is still marked in flight the delayed
            // recompute demand is folded into `has_delayed_recomputation`, so
            // a follow-up search is throttled against the landed path instead
            // of firing a redundant search in the same tick.
            let recompute_request =
                navigation.take_delayed_recompute_request(game_time, self.can_update_path());
            let completed = navigation.take_async_completion(game_time);
            (recompute_request, completed)
        };
        if let Some(completed) = async_completed {
            match completed {
                AsyncPathApplication::Recompute { request, path } => {
                    self.mob_base()
                        .navigation()
                        .lock()
                        .complete_async_recompute(path, request);
                }
                AsyncPathApplication::MoveTo {
                    speed_modifier,
                    path,
                } => {
                    self.move_to_path(path, speed_modifier);
                }
            }
        }
        if let Some(request) = recompute_request {
            self.recompute_path(request);
        }

        tick_path_navigation_target(self, &world, game_time, self.can_update_path());
    }

    fn tick_pathfinder_goal_selectors(&self, entity: &SharedEntity)
    where
        Self: Sized,
    {
        let id_based_tick_count = self.tick_count().wrapping_add(self.id());
        let mut target_selector = self.mob_base().target_selector().lock();
        let mut goal_selector = self.mob_base().goal_selector().lock();
        if id_based_tick_count % 2 != 0 && self.tick_count() > 1 {
            target_selector.tick_running_goals(self, entity, false);
            goal_selector.tick_running_goals(self, entity, false);
        } else {
            target_selector.tick(self, entity);
            goal_selector.tick(self, entity);
        }
    }

    fn is_stable_destination(&self, pos: BlockPos) -> bool {
        self.level()
            .is_some_and(|world| world.get_block_state(pos.below()).is_solid_render())
    }

    fn create_path_to(&self, target: BlockPos, reach_range: i32) -> Option<Path> {
        if let Some(vehicle) = self.controlled_pathfinder_vehicle()
            && let Some(pathfinder) = vehicle.as_pathfinder_mob()
        {
            return pathfinder.create_path_to(target, reach_range);
        }

        let world = self.level()?;
        if !world.has_full_chunk(ChunkPos::from_block_pos(target)) {
            return None;
        }

        let target = path_target_for_mob(self, world.as_ref(), target);
        let targets = [target];
        self.create_path_to_targets(&world, &targets, reach_range)
    }

    fn recompute_path(&self, request: NavigationRecomputeRequest) {
        if let Some(vehicle) = self.controlled_pathfinder_vehicle()
            && let Some(pathfinder) = vehicle.as_pathfinder_mob()
        {
            pathfinder.recompute_path(request);
            return;
        }

        // Async pathfinding (Petal/Leaf `0092`): compute the search on the
        // pathfinding pool and land it on a later tick. The synchronous body
        // below stays the fallback for every case the job cannot cover.
        if try_submit_async_recompute(self, request) {
            return;
        }

        let path = self.create_path_to(request.target_pos, request.reach_range);
        self.mob_base()
            .navigation()
            .lock()
            .complete_recompute_path(path, request.game_time);
    }

    fn move_to_pos(&self, target: DVec3, speed_modifier: f64) -> bool {
        self.move_to_pos_with_reach(target, 1, speed_modifier)
    }

    fn move_to_pos_with_reach(&self, target: DVec3, reach_range: i32, speed_modifier: f64) -> bool {
        if let Some(vehicle) = self.controlled_pathfinder_vehicle()
            && let Some(pathfinder) = vehicle.as_pathfinder_mob()
        {
            return pathfinder.move_to_pos_with_reach(target, reach_range, speed_modifier);
        }

        let target_pos = BlockPos::containing(target.x, target.y, target.z);
        let Some(world) = self.level() else {
            self.mob_base().navigation().lock().stop();
            return false;
        };
        if !world.has_full_chunk(ChunkPos::from_block_pos(target_pos)) {
            self.mob_base().navigation().lock().stop();
            return false;
        }

        let target_pos = path_target_for_mob(self, world.as_ref(), target_pos);
        let targets = [target_pos];
        if self
            .mob_base()
            .navigation()
            .lock()
            .reuse_current_path_to_targets(
                world.as_ref(),
                &targets,
                speed_modifier,
                self.position(),
            )
        {
            return true;
        }

        // Async pathfinding (Petal/Leaf `0092`): goals stay alive across the
        // gap because `PathNavigation::is_done` reports the in-flight job, and
        // the landed path starts walking one to two ticks later.
        if try_submit_async_move_to(self, &world, &targets, reach_range, speed_modifier) {
            return true;
        }

        let path = self.create_path_to_targets(&world, &targets, reach_range);
        self.move_to_path(path, speed_modifier)
    }

    fn move_to_path(&self, path: Option<Path>, speed_modifier: f64) -> bool {
        if let Some(vehicle) = self.controlled_pathfinder_vehicle()
            && let Some(pathfinder) = vehicle.as_pathfinder_mob()
        {
            return pathfinder.move_to_path(path, speed_modifier);
        }

        let Some(world) = self.level() else {
            self.mob_base().navigation().lock().stop();
            return false;
        };
        let mut navigation = self.mob_base().navigation().lock();
        let Some(path) = path else {
            navigation.stop();
            return false;
        };

        navigation.move_to(world.as_ref(), path, speed_modifier, self.position())
    }

    fn is_path_finding(&self) -> bool {
        if let Some(vehicle) = self.controlled_pathfinder_vehicle()
            && let Some(pathfinder) = vehicle.as_pathfinder_mob()
        {
            return pathfinder.is_path_finding();
        }

        !self.mob_base().navigation().lock().is_done()
    }

    fn is_panicking(&self) -> bool {
        self.mob_base()
            .goal_selector()
            .lock()
            .has_running_panic_goal()
    }

    fn should_stay_close_to_leash_holder(&self) -> bool {
        true
    }

    fn follow_leash_speed(&self) -> f64 {
        1.0
    }

    fn when_leashed_to_pathfinder(&self, holder: &dyn Entity) {
        let radius = self.leash_elastic_distance() as i32 - 1;
        self.set_home_to(holder.block_position(), radius);
        holder.notify_leash_holder(self.as_entity_event_source());
    }

    /// Re-enables MOVE and follows a nearby holder unless panicking.
    ///
    /// Brain-based panic detection awaits Brain support; Steel uses vanilla's
    /// running-`PanicGoal` fallback.
    fn close_range_leash_behaviour_pathfinder(&self, holder: &dyn Entity) {
        if !self.should_stay_close_to_leash_holder() || self.is_panicking() {
            return;
        }

        self.mob_base()
            .goal_selector()
            .lock()
            .enable_control(GoalControl::Move);
        let distance_to = (holder.position() - self.position()).length();
        let delta = (holder.position() - self.position()).normalize_or_zero()
            * (distance_to - LEASH_CLOSE_RANGE_WANTED_DISTANCE).max(0.0);
        self.move_to_pos(self.position() + delta, self.follow_leash_speed());
    }

    /// Stops and removes matching goals. Lives on `PathfinderMob` rather than
    /// vanilla's `Mob` because Steel's goal hooks require pathfinding mobs.
    fn remove_all_goals(&self, predicate: impl FnMut(&dyn Goal) -> bool)
    where
        Self: Sized,
    {
        self.mob_base()
            .goal_selector()
            .lock()
            .remove_all_goals(self, predicate);
    }

    fn remove_free_will(&self)
    where
        Self: Sized,
    {
        self.remove_all_goals(|_| true);
        // Vanilla also removes all brain behaviors; Steel has no brain system.
    }

    fn create_path_to_targets(
        &self,
        world: &Arc<World>,
        targets: &[BlockPos],
        reach_range: i32,
    ) -> Option<Path> {
        if let Some(vehicle) = self.controlled_pathfinder_vehicle()
            && let Some(pathfinder) = vehicle.as_pathfinder_mob()
        {
            return pathfinder.create_path_to_targets(world, targets, reach_range);
        }

        if targets.is_empty()
            || self.position().y < f64::from(world.min_y())
            || !self.can_update_path()
        {
            return None;
        }

        let follow_range = self
            .attributes()
            .lock()
            .required_value(vanilla_attributes::FOLLOW_RANGE);
        let max_path_length = {
            let mut navigation = self.mob_base().navigation().lock();
            if let Some(reused) = navigation.reusable_current_path_clone(targets) {
                return Some(reused);
            }
            navigation.update_pathfinder_max_visited_nodes(follow_range);
            navigation.max_path_length(follow_range)
        };

        let mob_position = self.block_position();
        let settings = MobPathSettings::from_mob(self);
        let collision_world =
            WorldCollisionProvider::for_path_navigation(world, self.as_entity_event_source());
        let mut collision = |aabb| {
            collision_world.has_entity_context_collision(
                aabb,
                self.position().y,
                self.is_descending(),
            )
        };

        world.with_pathfinding_scratch(settings, |path_type_cache, evaluator| {
            self.mob_base().navigation().lock().create_path_with_cache(
                evaluator,
                world.as_ref(),
                path_type_cache,
                &mut collision,
                NavigationPathRequest {
                    mob_position,
                    targets,
                    max_path_length,
                    reach_range,
                },
            )
        })
    }
}

pub(super) fn path_end_node_can_reach_target(path: &Path, target: BlockPos) -> bool {
    let Some(end_node) = path.end_node() else {
        return false;
    };
    let dx = end_node.x - target.x();
    let dz = end_node.z - target.z();
    f64::from(dx * dx + dz * dz) <= TARGET_REACH_DISTANCE_SQR
}

/// Builds the owned inputs one off-thread A* run needs.
///
/// Mirrors the synchronous `create_path_to_targets` prologue exactly (same
/// early-outs, follow-range read, and navigation search limits) so async and
/// sync runs make the same decisions up to the search itself.
fn build_path_search_inputs<M: PathfinderMob + ?Sized>(
    mob: &M,
    world: &Arc<World>,
    targets: &[BlockPos],
    reach_range: i32,
) -> Option<PathSearchInputs> {
    if targets.is_empty() || mob.position().y < f64::from(world.min_y()) || !mob.can_update_path() {
        return None;
    }

    let follow_range = mob
        .attributes()
        .lock()
        .required_value(vanilla_attributes::FOLLOW_RANGE);
    let params = {
        let mut navigation = mob.mob_base().navigation().lock();
        navigation.async_search_params(follow_range)
    };

    Some(PathSearchInputs {
        world: Arc::clone(world),
        facts: entity_context_facts(mob.as_entity_event_source()),
        settings: MobPathSettings::from_mob(mob),
        targets: targets.into(),
        reach_range,
        params,
        search_origin: mob.block_position(),
        collision_y: mob.position().y,
        descending: mob.is_descending(),
    })
}

/// Squared-distance floor for handing a search to the pathfinding pool.
///
/// The submit pipeline (settings capture, job allocation, pool spawn) and the
/// delayed drain together cost more than a short vanilla A* run, so nearby
/// goals keep the synchronous inline search — identical to vanilla — and only
/// searches long enough to move the MSPT tail run off-thread.
const ASYNC_PATHFINDING_MIN_DISTANCE_SQR: f64 = 144.0;

/// Whether any target is far enough from `origin` for off-thread A* to pay for
/// its submit pipeline.
fn async_offload_worthwhile(origin: DVec3, targets: &[BlockPos]) -> bool {
    targets.iter().any(|target| {
        let dx = f64::from(target.x()) + 0.5 - origin.x;
        let dy = f64::from(target.y()) + 0.5 - origin.y;
        let dz = f64::from(target.z()) + 0.5 - origin.z;
        dx * dx + dy * dy + dz * dz >= ASYNC_PATHFINDING_MIN_DISTANCE_SQR
    })
}

/// Submits a delayed-recompute search to the pathfinding pool.
///
/// Returns `false` when async pathfinding is off, the search is below the
/// offload distance, or the job cannot be built; the caller then runs the
/// vanilla synchronous search.
fn try_submit_async_recompute<M: PathfinderMob + ?Sized>(
    mob: &M,
    request: NavigationRecomputeRequest,
) -> bool {
    let Some(world) = mob.level() else {
        return false;
    };
    // One settings read gates the whole attempt: the switch and, through it,
    // the configured worker count for the pool submission below.
    let performance = world.performance_config();
    if !performance.async_pathfinding {
        return false;
    }
    if !world.has_full_chunk(ChunkPos::from_block_pos(request.target_pos)) {
        return false;
    }
    if !async_offload_worthwhile(mob.position(), &[request.target_pos]) {
        return false;
    }

    let target = path_target_for_mob(mob, world.as_ref(), request.target_pos);
    let Some(inputs) = build_path_search_inputs(mob, &world, &[target], request.reach_range) else {
        return false;
    };
    let (seq, slot) = mob
        .mob_base()
        .navigation()
        .lock()
        .begin_async_job(AsyncJobIntent::Recompute(request), request.game_time);
    submit_path_job(performance.async_pathfinding_threads, seq, inputs, slot);
    true
}

/// Submits a goal `move_to` search to the pathfinding pool.
///
/// Returns `false` when async pathfinding is off, the search is below the
/// offload distance, or the job cannot be built; the caller then runs the
/// vanilla synchronous search.
fn try_submit_async_move_to<M: PathfinderMob + ?Sized>(
    mob: &M,
    world: &Arc<World>,
    targets: &[BlockPos],
    reach_range: i32,
    speed_modifier: f64,
) -> bool {
    // One settings read gates the whole attempt: the switch and, through it,
    // the configured worker count for the pool submission below.
    let performance = world.performance_config();
    if !performance.async_pathfinding {
        return false;
    }
    if !async_offload_worthwhile(mob.position(), targets) {
        return false;
    }

    let Some(inputs) = build_path_search_inputs(mob, world, targets, reach_range) else {
        return false;
    };
    let (seq, slot) = mob
        .mob_base()
        .navigation()
        .lock()
        .begin_async_job(AsyncJobIntent::MoveTo { speed_modifier }, world.game_time());
    submit_path_job(performance.async_pathfinding_threads, seq, inputs, slot);
    true
}

fn path_target_for_mob<M: PathfinderMob + ?Sized, L: LevelReader>(
    mob: &M,
    level: &L,
    target: BlockPos,
) -> BlockPos {
    if mob.can_path_to_targets_below_surface() {
        target
    } else {
        find_ground_path_target_surface(level, target)
    }
}

pub(super) fn find_ground_path_target_surface(
    level: &impl LevelReader,
    mut pos: BlockPos,
) -> BlockPos {
    if level.get_block_state(pos).is_air() {
        let mut column_pos = pos.below();
        while column_pos.y() >= level.min_y() && level.get_block_state(column_pos).is_air() {
            column_pos = column_pos.below();
        }
        if column_pos.y() >= level.min_y() {
            return column_pos.above();
        }

        column_pos = pos.at_y(pos.y() + 1);
        while column_pos.y() < level.max_y_exclusive() && level.get_block_state(column_pos).is_air()
        {
            column_pos = column_pos.above();
        }
        pos = column_pos;
    }

    if !level.get_block_state(pos).is_solid() {
        return pos;
    }

    let mut column_pos = pos.above();
    while column_pos.y() < level.max_y_exclusive() && level.get_block_state(column_pos).is_solid() {
        column_pos = column_pos.above();
    }
    column_pos
}
