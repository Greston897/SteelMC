use glam::DVec3;
use steel_utils::types::InteractionHand;

use super::selector::{Goal, GoalControls};
use crate::entity::ai::path::Path;
use crate::entity::entity_selector;
use crate::entity::{LivingEntity, PathfinderMob, SharedEntity};

const ATTACK_INTERVAL_TICKS: i32 = 20;
const COOLDOWN_BETWEEN_CAN_USE_CHECKS: i64 = 20;
const PATH_RECALC_BASE_TICKS: i32 = 4;
const PATH_RECALC_RANDOM_TICKS: i32 = 7;
const PATH_RECALC_LONG_DISTANCE_SQR: f64 = 1024.0;
const PATH_RECALC_MEDIUM_DISTANCE_SQR: f64 = 256.0;
const PATH_RECALC_LONG_DISTANCE_PENALTY: i32 = 10;
const PATH_RECALC_MEDIUM_DISTANCE_PENALTY: i32 = 5;
const PATH_RECALC_FAILED_MOVE_PENALTY: i32 = 15;
const PATHED_TARGET_RECALC_DISTANCE_SQR: f64 = 1.0;
const RANDOM_PATH_RECALC_CHANCE: f32 = 0.05;

pub(crate) struct MeleeAttackGoal {
    speed_modifier: f64,
    following_target_even_if_not_seen: bool,
    path: Option<Path>,
    pathed_target: DVec3,
    ticks_until_next_path_recalculation: i32,
    ticks_until_next_attack: i32,
    last_can_use_check: i64,
    /// Stable 0..`COOLDOWN_BETWEEN_CAN_USE_CHECKS` phase for this mob.
    ///
    /// The cooldown used to start at the same value for every mob, so an entire
    /// pack became eligible for an A* search on the same tick and the searches
    /// landed in one tick instead of spreading over the cooldown window. The phase
    /// is derived from the mob UUID, so it is fixed for a mob's lifetime and does
    /// not depend on tick order.
    can_use_phase: i64,
}

impl MeleeAttackGoal {
    /// Deterministic per-mob offset inside the can-use cooldown window.
    fn phase_for(mob: &dyn PathfinderMob) -> i64 {
        let bits = mob.uuid().as_u128();
        let lo = bits as u64;
        let hi = (bits >> 64) as u64;
        let mixed = lo.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ hi.rotate_left(17);
        (mixed >> 33) as i64 % COOLDOWN_BETWEEN_CAN_USE_CHECKS
    }

    #[must_use]
    pub(crate) const fn new(speed_modifier: f64, following_target_even_if_not_seen: bool) -> Self {
        Self {
            speed_modifier,
            following_target_even_if_not_seen,
            path: None,
            pathed_target: DVec3::ZERO,
            ticks_until_next_path_recalculation: 0,
            ticks_until_next_attack: 0,
            last_can_use_check: 0,
            can_use_phase: -1,
        }
    }

    fn check_and_perform_attack(
        &mut self,
        mob: &dyn PathfinderMob,
        entity: &SharedEntity,
        target: &SharedEntity,
    ) {
        let Some(target_living) = target.as_living_entity() else {
            return;
        };
        if !self.can_perform_attack(mob, target_living) {
            return;
        }

        self.reset_attack_cooldown();
        mob.swing_for_attack(InteractionHand::MainHand);
        if let Some(world) = mob.level() {
            let _ = mob.do_hurt_target(entity, &world, target);
        }
    }

    const fn reset_attack_cooldown(&mut self) {
        self.ticks_until_next_attack = Self::attack_interval();
    }

    const fn is_time_to_attack(&self) -> bool {
        self.ticks_until_next_attack <= 0
    }

    fn can_perform_attack(&self, mob: &dyn PathfinderMob, target: &dyn LivingEntity) -> bool {
        self.is_time_to_attack()
            && mob.is_within_melee_attack_range(target)
            && mob.has_line_of_sight_cached(target)
    }

    pub(crate) const fn get_ticks_until_next_attack(&self) -> i32 {
        self.ticks_until_next_attack
    }

    const fn attack_interval() -> i32 {
        // Vanilla `MeleeAttackGoal.attackInterval` is `Goal.adjustedTickDelay(20)`.
        // The goal ticks every tick (`requiresUpdateEveryTick`), so
        // `adjustedTickDelay` is the identity and the cooldown stays 20 ticks;
        // halving it made every mob attack twice as fast as vanilla.
        ATTACK_INTERVAL_TICKS
    }

    fn has_no_pathed_target(&self) -> bool {
        self.pathed_target.x == 0.0 && self.pathed_target.y == 0.0 && self.pathed_target.z == 0.0
    }

    fn should_recalculate_path(&mut self, mob: &dyn PathfinderMob, target: &SharedEntity) -> bool {
        let Some(target_living) = target.as_living_entity() else {
            return false;
        };
        if !self.following_target_even_if_not_seen && !mob.has_line_of_sight_cached(target_living) {
            return false;
        }
        if self.ticks_until_next_path_recalculation > 0 {
            return false;
        }
        if self.has_no_pathed_target() {
            return true;
        }
        if target.position().distance_squared(self.pathed_target)
            >= PATHED_TARGET_RECALC_DISTANCE_SQR
        {
            return true;
        }

        rand::random::<f32>() < RANDOM_PATH_RECALC_CHANCE
    }

    fn recalculate_path(&mut self, mob: &dyn PathfinderMob, target: &SharedEntity) {
        self.pathed_target = target.position();
        let random_delay = rand::random_range(0..PATH_RECALC_RANDOM_TICKS);
        self.ticks_until_next_path_recalculation = PATH_RECALC_BASE_TICKS + random_delay;

        let target_distance_sqr = mob.position().distance_squared(target.position());
        if target_distance_sqr > PATH_RECALC_LONG_DISTANCE_SQR {
            self.ticks_until_next_path_recalculation += PATH_RECALC_LONG_DISTANCE_PENALTY;
        } else if target_distance_sqr > PATH_RECALC_MEDIUM_DISTANCE_SQR {
            self.ticks_until_next_path_recalculation += PATH_RECALC_MEDIUM_DISTANCE_PENALTY;
        }

        if !mob.move_to_pos(target.position(), self.speed_modifier) {
            self.ticks_until_next_path_recalculation += PATH_RECALC_FAILED_MOVE_PENALTY;
        }

        // Vanilla: `this.ticksUntilNextPathRecalculation =
        // this.adjustedTickDelay(this.ticksUntilNextPathRecalculation)` — the
        // goal ticks every tick, so `adjustedTickDelay` keeps the delay as is.
    }
}

impl Goal for MeleeAttackGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::MOVE | GoalControls::LOOK
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        let Some(world) = mob.level() else {
            return false;
        };
        let game_time = world.game_time();
        if self.can_use_phase < 0 {
            self.can_use_phase = Self::phase_for(mob);
            self.last_can_use_check =
                game_time - COOLDOWN_BETWEEN_CAN_USE_CHECKS + self.can_use_phase;
        }
        if game_time - self.last_can_use_check < COOLDOWN_BETWEEN_CAN_USE_CHECKS {
            return false;
        }

        self.last_can_use_check = game_time;
        let Some(target) = mob.target() else {
            return false;
        };
        let Some(target_living) = target.as_living_entity() else {
            return false;
        };
        if !LivingEntity::is_alive(target_living) {
            return false;
        }

        // Being inside attack range needs no path at all, and that check is a
        // bounding-box comparison. Ask it first so the common "target is right
        // next to me" case never pays for an A* run.
        if mob.is_within_melee_attack_range(target_living) {
            self.path = None;
            return true;
        }

        // Keep the path: `start` adopts it instead of stopping navigation. The
        // goal used to drop it here and report success purely on "a path exists",
        // which threw away a full A* run and left the mob standing still for a
        // tick after the selector had already decided to start the goal.
        self.path = mob.create_path_to(target.block_position(), 0);
        self.path.is_some()
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        let Some(target) = mob.target() else {
            return false;
        };
        if !target.is_alive() {
            return false;
        }
        if !self.following_target_even_if_not_seen {
            return !mob.mob_base().navigation().lock().is_done();
        }
        if !mob.is_within_home_pos(target.block_position()) {
            return false;
        }

        entity_selector::no_creative_or_spectator(target.as_ref())
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        if let Some(path) = self.path.take() {
            mob.move_to_path(Some(path), self.speed_modifier);
        } else {
            mob.mob_base().navigation().lock().stop();
        }
        mob.set_aggressive(true);
        self.ticks_until_next_path_recalculation = 0;
        self.ticks_until_next_attack = 0;
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        if mob
            .target()
            .as_ref()
            .is_some_and(|target| !entity_selector::no_creative_or_spectator(target.as_ref()))
        {
            mob.set_target(None);
        }

        mob.set_aggressive(false);
        mob.mob_base().navigation().lock().stop();
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, entity: &SharedEntity) {
        let Some(target) = mob.target() else {
            return;
        };

        let target_position = target.position();
        mob.mob_base().controls().lock().look_control.set_look_at(
            DVec3::new(target_position.x, target.get_eye_y(), target_position.z),
            30.0,
            30.0,
        );

        self.ticks_until_next_path_recalculation =
            (self.ticks_until_next_path_recalculation - 1).max(0);
        if self.should_recalculate_path(mob, &target) {
            self.recalculate_path(mob, &target);
        }

        self.ticks_until_next_attack = (self.ticks_until_next_attack - 1).max(0);
        self.check_and_perform_attack(mob, entity, &target);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Weak};

    use glam::DVec3;
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::*;
    use crate::entity::ai::goal::selector::Goal;
    use crate::entity::{Mob, entities::PigEntity};

    fn pig(id: i32, position: DVec3) -> PigEntity {
        PigEntity::new(&vanilla_entities::PIG, id, position, Weak::new())
    }

    fn shared_pig(id: i32, position: DVec3) -> SharedEntity {
        Arc::new(pig(id, position))
    }

    #[test]
    fn melee_attack_goal_uses_move_and_look_controls() {
        let goal = MeleeAttackGoal::new(1.0, true);

        assert_eq!(goal.controls(), GoalControls::MOVE | GoalControls::LOOK);
        assert!(goal.requires_update_every_tick());
    }

    #[test]
    fn melee_cooldown_stays_the_vanilla_twenty_ticks() {
        // Vanilla `MeleeAttackGoal` ticks every tick, so `Goal.adjustedTickDelay`
        // is the identity and the cooldown is exactly 20 ticks; halving it made
        // every mob attack twice as fast as vanilla.
        assert_eq!(MeleeAttackGoal::attack_interval(), 20);
        let mut goal = MeleeAttackGoal::new(1.0, true);
        goal.reset_attack_cooldown();
        assert_eq!(goal.get_ticks_until_next_attack(), 20);
    }

    #[test]
    fn melee_attack_goal_requires_world_to_start() {
        init_vanilla_registry();
        let mut goal = MeleeAttackGoal::new(1.0, true);
        let mob = pig(1, DVec3::ZERO);
        let target = shared_pig(2, DVec3::new(1.0, 0.0, 0.0));
        assert!(mob.set_target(Some(&target)));

        assert!(!goal.can_use(&mob));
    }

    #[test]
    fn melee_attack_goal_start_without_path_still_sets_aggressive() {
        init_vanilla_registry();
        let mut goal = MeleeAttackGoal::new(1.0, true);
        let mob = pig(1, DVec3::ZERO);

        goal.start(&mob);

        assert!(mob.is_aggressive());
        assert!(mob.mob_base().navigation().lock().is_done());
        assert_eq!(goal.ticks_until_next_path_recalculation, 0);
        assert_eq!(goal.get_ticks_until_next_attack(), 0);
    }

    #[test]
    fn melee_attack_goal_stop_clears_aggression_and_navigation() {
        init_vanilla_registry();
        let mut goal = MeleeAttackGoal::new(1.0, true);
        let mob = pig(1, DVec3::ZERO);
        mob.set_aggressive(true);
        mob.mob_base()
            .navigation()
            .lock()
            .set_direct_target(DVec3::new(4.0, 0.0, 0.0), 1.0);

        goal.stop(&mob);

        assert!(!mob.is_aggressive());
        assert!(mob.mob_base().navigation().lock().is_done());
    }

    #[test]
    fn melee_attack_goal_without_unseen_following_requires_active_navigation() {
        init_vanilla_registry();
        let mut goal = MeleeAttackGoal::new(1.0, false);
        let mob = pig(1, DVec3::ZERO);
        let target = shared_pig(2, DVec3::new(4.0, 0.0, 0.0));
        assert!(mob.set_target(Some(&target)));

        assert!(!goal.can_continue_to_use(&mob));

        mob.mob_base()
            .navigation()
            .lock()
            .set_direct_target(DVec3::new(4.0, 0.0, 0.0), 1.0);

        assert!(goal.can_continue_to_use(&mob));
    }

    #[test]
    fn melee_attack_goal_tick_recalculates_path_with_failed_move_penalty() {
        init_vanilla_registry();
        let mut goal = MeleeAttackGoal::new(1.0, true);
        let mob = Arc::new(pig(1, DVec3::ZERO));
        let mob_entity: SharedEntity = Arc::<PigEntity>::clone(&mob);
        let target = shared_pig(2, DVec3::new(4.0, 0.0, 0.0));
        assert!(mob.set_target(Some(&target)));

        goal.tick(mob.as_ref(), &mob_entity);

        assert_eq!(goal.pathed_target, target.position());
        assert!(goal.ticks_until_next_path_recalculation > 0);
        assert!(mob.mob_base().navigation().lock().is_done());
    }
}
