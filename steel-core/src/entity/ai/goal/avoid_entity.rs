use steel_registry::entity_type::EntityTypeRef;
use steel_utils::BlockPos;

use super::random_pos::default_random_pos_away;
use super::selector::{Goal, GoalControls};
use crate::entity::ai::path::Path;
use crate::entity::ai::targeting::TargetingConditions;
use crate::entity::entity_selector;
use crate::entity::mob_tick_profiler::{MobTickPhase, phase_span};
use crate::entity::{LivingEntity, PathfinderMob, SharedEntity};
use crate::world::World;

pub struct AvoidEntityGoal {
    to_avoid: Option<SharedEntity>,
    path: Option<Path>,
    max_dist: f32,
    walk_speed_modifier: f64,
    sprint_speed_modifier: f64,
    avoid_entity_targeting: TargetingConditions,
    type_filter: Option<fn(EntityTypeRef) -> bool>,
}

impl AvoidEntityGoal {
    /// Horizontal half-width to query for avoid candidates.
    ///
    /// Starts from `max_dist` and only shrinks when both the mob and a possible
    /// target agree they cannot react beyond that distance. A published reach of
    /// `0.0` means "no goal makes a claim", which keeps the original box.
    fn shared_candidate_reach(mob: &dyn PathfinderMob, max_dist: f64) -> f64 {
        let mob_reach = mob.mob_base().goal_start_reach();
        if mob_reach <= 0.0 {
            return max_dist;
        }
        mob_reach.clamp(f64::from(0.0), max_dist)
    }

    #[must_use]
    pub(crate) fn new(max_dist: f32, walk_speed_modifier: f64, sprint_speed_modifier: f64) -> Self {
        Self::with_selector(
            max_dist,
            walk_speed_modifier,
            sprint_speed_modifier,
            |target, _| entity_selector::no_creative_or_spectator(target.as_entity_event_source()),
        )
    }

    #[must_use]
    pub(crate) fn with_selector(
        max_dist: f32,
        walk_speed_modifier: f64,
        sprint_speed_modifier: f64,
        selector: impl Fn(&dyn LivingEntity, &World) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            to_avoid: None,
            path: None,
            max_dist,
            walk_speed_modifier,
            sprint_speed_modifier,
            type_filter: None,
            avoid_entity_targeting: TargetingConditions::for_combat()
                .range(f64::from(max_dist))
                .selector(selector),
        }
    }
    /// Reject unrelated entity types before evaluating targeting conditions.
    /// The filter must depend only on the immutable entity type.
    #[must_use]
    pub(crate) fn with_type_filter(
        max_dist: f32,
        walk_speed_modifier: f64,
        sprint_speed_modifier: f64,
        type_filter: fn(EntityTypeRef) -> bool,
    ) -> Self {
        let mut goal = Self::with_selector(
            max_dist,
            walk_speed_modifier,
            sprint_speed_modifier,
            |_, _| true,
        );
        goal.type_filter = Some(type_filter);
        goal
    }
}

impl Goal for AvoidEntityGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::MOVE
    }

    /// Runs a nearby-entity query plus targeting tests on every call, so this is the
    /// goal the recheck interval exists for.
    fn samples_can_use(&self) -> bool {
        true
    }

    /// `can_use` only looks at entities inside `bounding_box.inflate(max_dist, 3, max_dist)`,
    /// so nothing farther than `max_dist` horizontally can start this goal.
    fn start_reach(&self) -> Option<f64> {
        Some(f64::from(self.max_dist))
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        let Some(world) = mob.level() else {
            return false;
        };

        // The goals of the two entities involved publish how far they can react.
        // When that is smaller than our own `max_dist`, shrink the query by the
        // difference: an entity outside both reaches cannot start this goal for us
        // *or* start anything for itself, so it is not a candidate. This only ever
        // removes candidates that `TargetingConditions::test` would reject anyway,
        // and only when both reaches are known and smaller than the box.
        let max_dist = f64::from(self.max_dist);
        let reach_xz = Self::shared_candidate_reach(mob, max_dist);
        let search_box =
            mob.bounding_box()
                .inflate_xyz(reach_xz, 3.0, reach_xz);
        let to_avoid = {
            let _span = phase_span(MobTickPhase::AiAvoidSearch);
            world.nearest_entity_in_aabb_matching_type(
                &search_box,
                mob.position(),
                self.type_filter,
                |entity| {
                    entity.as_living_entity().is_some_and(|living| {
                        self.avoid_entity_targeting
                            .test(world.as_ref(), Some(mob), living)
                    })
                },
            )
        };
        let Some(to_avoid) = to_avoid else {
            return false;
        };

        let position = {
            let _span = phase_span(MobTickPhase::AiAvoidRandomPosition);
            default_random_pos_away(mob, 16, 7, to_avoid.position())
        };
        let Some(position) = position else {
            return false;
        };
        if to_avoid.position().distance_squared(position)
            < to_avoid.position().distance_squared(mob.position())
        {
            return false;
        }

        let path = {
            let _span = phase_span(MobTickPhase::AiAvoidPath);
            mob.create_path_to(BlockPos::containing(position.x, position.y, position.z), 0)
        };
        if path.is_none() {
            return false;
        }

        self.to_avoid = Some(to_avoid);
        self.path = path;
        true
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        !mob.mob_base().navigation().lock().is_done()
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        mob.move_to_path(self.path.take(), self.walk_speed_modifier);
    }

    fn stop(&mut self, _mob: &dyn PathfinderMob) {
        self.to_avoid = None;
        self.path = None;
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        let Some(to_avoid) = &self.to_avoid else {
            return;
        };

        let speed_modifier = if mob.position().distance_squared(to_avoid.position()) < 49.0 {
            self.sprint_speed_modifier
        } else {
            self.walk_speed_modifier
        };
        mob.mob_base()
            .navigation()
            .lock()
            .set_speed_modifier(speed_modifier);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Weak};

    use glam::DVec3;
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::*;
    use crate::entity::{Mob, entities::PigEntity};

    #[test]
    fn avoid_entity_goal_uses_move_control() {
        let goal = AvoidEntityGoal::new(8.0, 1.0, 1.2);

        assert_eq!(goal.controls(), GoalControls::MOVE);
    }

    #[test]
    fn avoid_entity_default_selector_allows_non_player_living_entities() {
        init_vanilla_registry();
        let pig = PigEntity::new(&vanilla_entities::PIG, 1, DVec3::ZERO, Weak::new());

        assert!(entity_selector::no_creative_or_spectator(&pig));
    }

    #[test]
    fn type_filter_preserves_zombie_class_membership() {
        init_vanilla_registry();
        let goal = AvoidEntityGoal::with_type_filter(8.0, 0.6, 0.6, |kind| kind.is_zombie);
        let filter = goal.type_filter.expect("type filter must be installed");
        assert!(filter(&vanilla_entities::ZOMBIE));
        assert!(filter(&vanilla_entities::HUSK));
        assert!(!filter(&vanilla_entities::VILLAGER));
    }

    #[test]
    fn avoid_entity_goal_requires_world() {
        init_vanilla_registry();
        let mut goal = AvoidEntityGoal::new(8.0, 1.0, 1.2);
        let mob = PigEntity::new(&vanilla_entities::PIG, 1, DVec3::ZERO, Weak::new());

        assert!(!goal.can_use(&mob));
    }

    #[test]
    fn avoid_entity_goal_sprints_when_close_to_avoided_entity() {
        init_vanilla_registry();
        let mut goal = AvoidEntityGoal::new(8.0, 1.0, 1.2);
        let mob = Arc::new(PigEntity::new(
            &vanilla_entities::PIG,
            1,
            DVec3::ZERO,
            Weak::new(),
        ));
        let mob_entity: SharedEntity = Arc::<PigEntity>::clone(&mob);
        goal.to_avoid = Some(Arc::new(PigEntity::new(
            &vanilla_entities::PIG,
            2,
            DVec3::new(2.0, 0.0, 0.0),
            Weak::new(),
        )));

        goal.tick(mob.as_ref(), &mob_entity);

        assert_eq!(
            mob.mob_base()
                .navigation()
                .lock()
                .speed_modifier()
                .to_bits(),
            1.2_f64.to_bits()
        );
    }

    #[test]
    fn avoid_entity_goal_walks_when_far_from_avoided_entity() {
        init_vanilla_registry();
        let mut goal = AvoidEntityGoal::new(8.0, 1.0, 1.2);
        let mob = Arc::new(PigEntity::new(
            &vanilla_entities::PIG,
            1,
            DVec3::ZERO,
            Weak::new(),
        ));
        let mob_entity: SharedEntity = Arc::<PigEntity>::clone(&mob);
        goal.to_avoid = Some(Arc::new(PigEntity::new(
            &vanilla_entities::PIG,
            2,
            DVec3::new(8.0, 0.0, 0.0),
            Weak::new(),
        )));

        goal.tick(mob.as_ref(), &mob_entity);

        assert_eq!(
            mob.mob_base()
                .navigation()
                .lock()
                .speed_modifier()
                .to_bits(),
            1.0_f64.to_bits()
        );
    }
}
