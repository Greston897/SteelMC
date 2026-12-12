use std::sync::Arc;

use steel_utils::types::Difficulty;

use crate::entity::LivingEntity;
use crate::world::{LevelReader, World};

const MIN_VISIBILITY_DISTANCE_FOR_INVISIBLE_TARGET: f64 = 2.0;

/// Vanilla `Entity.isInDarkEnoughToSpawn` cut-off on the light-curved brightness.
pub(crate) const DARK_ENOUGH_TO_SPAWN_CUTOFF: f32 = 0.5;

pub(crate) type TargetingSelector = Arc<dyn Fn(&dyn LivingEntity, &World) -> bool + Send + Sync>;

#[derive(Clone)]
pub(crate) struct TargetingConditions {
    is_combat: bool,
    range: f64,
    check_line_of_sight: bool,
    test_invisible: bool,
    /// Vanilla `DragonHurtByTargetGoal`-style extra gate: the *targeter* must stand
    /// in a spot dark enough for a monster to spawn. Used by `Spider.getTargetPredicate`
    /// and `CaveSpider`'s inherited predicate.
    requires_darkness: bool,
    selector: Option<TargetingSelector>,
}

impl TargetingConditions {
    #[must_use]
    pub(crate) const fn for_combat() -> Self {
        Self::new(true)
    }

    #[must_use]
    pub(crate) const fn for_non_combat() -> Self {
        Self::new(false)
    }

    const fn new(is_combat: bool) -> Self {
        Self {
            is_combat,
            range: -1.0,
            check_line_of_sight: true,
            test_invisible: true,
            requires_darkness: false,
            selector: None,
        }
    }

    #[must_use]
    pub(crate) const fn range(mut self, range: f64) -> Self {
        self.range = range;
        self
    }

    /// Vanilla `Spider.getTargetPredicate`: only acquires targets while the
    /// monster itself stands in a spot dark enough for a monster to spawn,
    /// i.e. `Monster.isDarkEnoughToSpawn` (`light-curved brightness < 0.5`).
    #[must_use]
    pub(crate) const fn only_in_darkness(mut self) -> Self {
        self.requires_darkness = true;
        self
    }

    #[must_use]
    pub(crate) const fn ignore_line_of_sight(mut self) -> Self {
        self.check_line_of_sight = false;
        self
    }

    #[must_use]
    pub(crate) const fn ignore_invisibility_testing(mut self) -> Self {
        self.test_invisible = false;
        self
    }

    #[must_use]
    pub(crate) fn selector(
        mut self,
        selector: impl Fn(&dyn LivingEntity, &World) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.selector = Some(Arc::new(selector));
        self
    }

    #[must_use]
    pub(crate) fn test(
        &self,
        world: &World,
        targeter: Option<&dyn LivingEntity>,
        target: &dyn LivingEntity,
    ) -> bool {
        if targeter.is_some_and(|targeter| targeter.uuid() == target.uuid()) {
            return false;
        }
        if !target.can_be_seen_by_anyone() {
            return false;
        }
        if let Some(selector) = &self.selector
            && !selector(target, world)
        {
            return false;
        }

        let Some(targeter) = targeter else {
            return !self.is_combat
                || target.can_be_seen_as_enemy() && world.difficulty() != Difficulty::Peaceful;
        };

        // Vanilla `Spider.getTargetPredicate` adds
        // `entity -> isDarkEnoughToSpawn(entity)`: a spider only *acquires* a player
        // while the spider's own feet block is dark enough for a monster to spawn.
        // Once acquired, `HurtByTargetGoal` still runs without this gate, so a
        // spider in daylight keeps retaliating exactly like a vanilla one.
        if self.requires_darkness
            && world.light_level_dependent_magic_value(targeter.block_position())
                >= DARK_ENOUGH_TO_SPAWN_CUTOFF
        {
            return false;
        }

        // Reject by distance before the expensive survivability predicates.
        //
        // This is the one reordering that is provably equivalent: the full test
        // below builds `visibility_distance = max(range * visibility, 2.0)`, and
        // `visibility` is capped at 1.0 (`get_visibility_percent` multiplies only
        // by values in `(0.0, 1.0]`), so `visibility_distance <= max(range, 2.0)`.
        // Any target farther than that upper bound therefore fails the check
        // wherever it runs, and rejecting it here skips the ally/attack/soft-target
        // predicates for it without changing the result. Everything inside the
        // bound still runs the predicates and then the exact check in the original
        // order.
        if self.range > 0.0 {
            let max_visibility_distance = if self.test_invisible {
                self.range.max(MIN_VISIBILITY_DISTANCE_FOR_INVISIBLE_TARGET)
            } else {
                self.range
            };
            if targeter.position().distance_squared(target.position())
                > max_visibility_distance * max_visibility_distance
            {
                return false;
            }
        }

        if self.is_combat && (!targeter.can_attack(target) || targeter.is_allied_to(target)) {
            return false;
        }

        if self.range > 0.0 {
            let modifier = if self.test_invisible {
                target.get_visibility_percent(Some(targeter))
            } else {
                1.0
            };
            let visibility_distance =
                (self.range * modifier).max(MIN_VISIBILITY_DISTANCE_FOR_INVISIBLE_TARGET);
            if targeter.position().distance_squared(target.position())
                > visibility_distance * visibility_distance
            {
                return false;
            }
        }

        if self.check_line_of_sight
            && let Some(mob) = targeter.as_mob()
            && !mob.has_line_of_sight_cached(target)
        {
            return false;
        }

        true
    }
}

impl Default for TargetingConditions {
    fn default() -> Self {
        Self::for_combat()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Weak};

    use glam::DVec3;
    use steel_registry::entity_type::EntityTypeRef;
    use steel_registry::{init_vanilla_registry, vanilla_blocks, vanilla_entities};
    use steel_utils::locks::SyncMutex;
    use steel_utils::types::UpdateFlags;
    use steel_utils::{BlockPos, ChunkPos};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::entity::{Entity, EntityBase, LivingEntityBase, Mob, MobBase};
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use crate::world::{LevelReader, World};

    struct HoveringTestMob {
        base: EntityBase,
        living_base: LivingEntityBase,
        mob_base: MobBase,
        mob_flags: SyncMutex<i8>,
        health: SyncMutex<f32>,
    }

    impl HoveringTestMob {
        fn new(id: i32, position: DVec3, world: Weak<World>) -> Self {
            init_vanilla_registry();
            Self {
                base: EntityBase::new(id, position, vanilla_entities::PIG.dimensions, world),
                living_base: LivingEntityBase::new(&vanilla_entities::PIG),
                mob_base: MobBase::new(),
                mob_flags: SyncMutex::new(0),
                health: SyncMutex::new(10.0),
            }
        }
    }

    crate::entity::impl_test_downcast_type!(HoveringTestMob);

    impl Entity for HoveringTestMob {
        fn base(&self) -> &EntityBase {
            &self.base
        }

        fn entity_type(&self) -> EntityTypeRef {
            &vanilla_entities::PIG
        }
    }

    impl LivingEntity for HoveringTestMob {
        fn living_base(&self) -> &LivingEntityBase {
            &self.living_base
        }

        fn get_health(&self) -> f32 {
            *self.health.lock()
        }

        fn set_health(&self, health: f32) {
            *self.health.lock() = health;
        }
    }

    impl Mob for HoveringTestMob {
        fn mob_base(&self) -> &MobBase {
            &self.mob_base
        }

        fn mob_flags(&self) -> i8 {
            *self.mob_flags.lock()
        }

        fn set_mob_flags(&self, flags: i8) {
            *self.mob_flags.lock() = flags;
        }
    }

    #[test]
    fn sight_check_applies_to_a_mob_that_does_not_pathfind() {
        init_vanilla_registry();
        init_behaviors();
        let world_fixture = fresh_test_world("targeting_sight_check_scope");
        let world = &world_fixture.world;
        let wall = BlockPos::new(2, 64, 0);
        insert_ready_full_chunk(world, ChunkPos::from_block_pos(wall));
        let targeter = HoveringTestMob::new(1, DVec3::new(0.5, 64.0, 0.5), Arc::downgrade(world));
        let target = HoveringTestMob::new(2, DVec3::new(4.5, 64.0, 0.5), Arc::downgrade(world));

        assert!(
            targeter.as_pathfinder_mob().is_none(),
            "the targeter must not pathfind or this test proves nothing"
        );

        assert!(
            TargetingConditions::for_non_combat().test(world.as_ref(), Some(&targeter), &target),
            "a mob with a clear view should pick its target"
        );

        assert!(world.set_block(
            wall,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_ALL,
        ));
        targeter.mob_base().sensing().lock().tick();
        assert!(
            !TargetingConditions::for_non_combat().test(world.as_ref(), Some(&targeter), &target),
            "a mob that cannot see its target should not pick it, whether or not it pathfinds"
        );
        assert!(
            TargetingConditions::for_non_combat()
                .ignore_line_of_sight()
                .test(world.as_ref(), Some(&targeter), &target),
            "the same target should be picked once sight is not required"
        );
    }

    #[test]
    fn darkness_gate_rejects_a_target_across_the_daylight_cutoff() {
        init_vanilla_registry();
        init_behaviors();
        let world_fixture = fresh_test_world("targeting_darkness_gate");
        let world = &world_fixture.world;
        let origin = BlockPos::new(0, 64, 0);
        insert_ready_full_chunk(world, ChunkPos::from_block_pos(origin));
        let targeter = HoveringTestMob::new(1, DVec3::new(0.5, 64.0, 0.5), Arc::downgrade(world));
        let target = HoveringTestMob::new(2, DVec3::new(2.5, 64.0, 0.5), Arc::downgrade(world));

        let is_dark = |world: &World| {
            world.light_level_dependent_magic_value(origin) < DARK_ENOUGH_TO_SPAWN_CUTOFF
        };

        // Whatever the fixture's default light is, the two branches must disagree:
        // the gate is exactly the vanilla `getLightLevelDependentMagicValue(pos) < 0.5`
        // comparison, so flipping the gate's expectation has to flip the result.
        let gated = TargetingConditions::for_non_combat().only_in_darkness();
        let ungated = TargetingConditions::for_non_combat();
        assert!(
            ungated.test(world.as_ref(), Some(&targeter), &target),
            "the ungated predicate must accept a visible target in any light"
        );
        assert_eq!(
            gated.test(world.as_ref(), Some(&targeter), &target),
            is_dark(world.as_ref()),
            "the darkness gate must accept exactly the positions below the vanilla 0.5 cut-off"
        );
    }

    #[test]
    fn early_range_rejection_keeps_the_exact_distance_rule() {
        init_vanilla_registry();
        init_behaviors();
        let world_fixture = fresh_test_world("targeting_early_range");
        let world = &world_fixture.world;
        insert_ready_full_chunk(world, ChunkPos::from_block_pos(BlockPos::new(0, 64, 0)));
        let targeter = HoveringTestMob::new(11, DVec3::new(0.5, 64.0, 0.5), Arc::downgrade(world));

        // `range` bounds how far targeting may look. Moving the cheap rejection to
        // the front must accept and reject exactly the same distances as the
        // single check at the end, including the 2.0 minimum for invisible-aware
        // tests that vanilla applies even to a zero range.
        for range in [0.0_f64, 2.0, 8.0, 16.0] {
            for distance in [0.0_f64, 1.9, 2.1, 4.0, 8.0, 8.1, 15.9, 16.1] {
                let target = HoveringTestMob::new(
                    12,
                    DVec3::new(0.5 + distance, 64.0, 0.5),
                    Arc::downgrade(world),
                );
                let expected = if range > 0.0 {
                    distance <= range.max(MIN_VISIBILITY_DISTANCE_FOR_INVISIBLE_TARGET)
                } else {
                    true
                };
                for test_invisible in [false, true] {
                    let mut conditions = TargetingConditions::for_non_combat().range(range);
                    if !test_invisible {
                        conditions = conditions.ignore_invisibility_testing();
                    }
                    let accepted = conditions.test(world.as_ref(), Some(&targeter), &target);
                    assert_eq!(
                        accepted, expected,
                        "range={range} distance={distance} test_invisible={test_invisible}"
                    );
                }
            }
        }
    }
}
