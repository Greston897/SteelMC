//! Vanilla `RangedBowAttackGoal`.
//!
//! The goal keeps the shooter at range and fires a charged bow shot: while the
//! target is visible the mob holds the bow drawn for 20 ticks
//! (`BowItem.getPowerForTime` reaches full power), releases through
//! [`PathfinderMob::perform_ranged_attack`], then waits out the difficulty
//! attack interval — `getAttackInterval` (40 ticks) on easy/normal and
//! `getHardAttackInterval` (20 ticks) on hard — before drawing again. Shots
//! therefore land every 60 ticks on normal and 40 on hard, matching vanilla
//! `AbstractSkeleton` cadence.

use glam::DVec3;

use super::selector::{Goal, GoalControls};
use crate::entity::{LivingEntity, PathfinderMob, SharedEntity};
use crate::inventory::equipment::EquipmentSlot;
use steel_registry::vanilla_items;
use steel_utils::types::{Difficulty, InteractionHand};

const LOOK_YAW_SPEED: f32 = 30.0;
const LOOK_PITCH_SPEED: f32 = 30.0;
/// Vanilla `Mob.getUseDuration` upper bound used while drawing a bow.
const BOW_USE_DURATION: i32 = 72_000;
/// Vanilla `RangedBowAttackGoal`: the bow charges for 20 ticks before release.
const BOW_CHARGE_TICKS: i32 = 20;
/// Vanilla `RangedBowAttackGoal`: give up aiming after 60 ticks without sight.
const GIVE_UP_WITHOUT_SIGHT_TICKS: i32 = -60;
/// Vanilla `RangedBowAttackGoal` see-time requirement to stand and shoot.
const STAND_STILL_SEE_TIME: i32 = 20;
/// Vanilla `RangedBowAttackGoal` strafe direction reroll chance.
const STRAFE_REROLL_CHANCE: f32 = 0.3;
/// Vanilla `RangedBowAttackGoal` strafe speed along the target line.
const STRAFE_FORWARD: f32 = 0.5;
/// Vanilla `RangedBowAttackGoal` strafe speed sideways.
const STRAFE_RIGHT: f32 = 0.5;

/// Vanilla `RangedBowAttackGoal`.
pub(crate) struct BowAttackGoal {
    speed_modifier: f64,
    normal_attack_interval: i32,
    hard_attack_interval: i32,
    attack_radius_sqr: f64,
    attack_time: i32,
    see_time: i32,
    strafing_clockwise: bool,
    strafing_backwards: bool,
    strafing_time: i32,
}

impl BowAttackGoal {
    /// Vanilla `new RangedBowAttackGoal(mob, speedModifier, attackIntervalMin,
    /// attackRadius)`: `attack_interval` is the post-shot cooldown on easy and
    /// normal difficulty (`AbstractSkeleton.getAttackInterval`).
    #[must_use]
    pub(crate) fn new(speed_modifier: f64, attack_interval: i32, attack_radius: f32) -> Self {
        Self {
            speed_modifier,
            normal_attack_interval: attack_interval,
            hard_attack_interval: attack_interval / 2,
            attack_radius_sqr: f64::from(attack_radius) * f64::from(attack_radius),
            attack_time: -1,
            see_time: 0,
            strafing_clockwise: false,
            strafing_backwards: false,
            strafing_time: -1,
        }
    }

    /// Vanilla `AbstractSkeleton` varies the hard-difficulty cooldown per
    /// variant (skeleton 20, bogged 50).
    #[must_use]
    pub(crate) fn with_hard_attack_interval(mut self, hard_attack_interval: i32) -> Self {
        self.hard_attack_interval = hard_attack_interval;
        self
    }

    /// Vanilla `BowItem.getPowerForTime`: `f = pull / 20`, then the
    /// `(f² + 2f) / 3` draw curve capped at full power.
    #[must_use]
    pub(crate) fn bow_power(pull_ticks: i32) -> f32 {
        let f = pull_ticks as f32 / BOW_CHARGE_TICKS as f32;
        ((f * f + f * 2.0) / 3.0).min(1.0)
    }

    /// Returns the hand holding the bow, vanilla
    /// `ProjectileUtil.getWeaponHoldingHand(mob, Items.BOW)`.
    fn bow_hand(mob: &dyn PathfinderMob) -> Option<InteractionHand> {
        let equipment = mob.living_base().equipment().lock();
        if equipment
            .get_ref(EquipmentSlot::MainHand)
            .is(&vanilla_items::BOW)
        {
            return Some(InteractionHand::MainHand);
        }
        if equipment
            .get_ref(EquipmentSlot::OffHand)
            .is(&vanilla_items::BOW)
        {
            return Some(InteractionHand::OffHand);
        }
        None
    }

    /// Vanilla `Mob.startUsingItem` for the drawn bow plus the synced
    /// use-item flags clients render the bow-draw pose from.
    fn start_drawing(mob: &dyn PathfinderMob, hand: InteractionHand) {
        let item = {
            let equipment = mob.living_base().equipment().lock();
            let slot = if hand == InteractionHand::OffHand {
                EquipmentSlot::OffHand
            } else {
                EquipmentSlot::MainHand
            };
            equipment.get_ref(slot).clone()
        };
        if mob
            .living_base()
            .start_using_item(hand, &item, BOW_USE_DURATION)
            && let Some(synced) = mob.living_synced_data()
        {
            synced.set_using_item_state(true, hand == InteractionHand::OffHand);
        }
    }

    /// Vanilla `Mob.stopUsingItem` plus the synced use-item flags.
    fn stop_drawing(mob: &dyn PathfinderMob) {
        mob.living_base().stop_using_item();
        if let Some(synced) = mob.living_synced_data() {
            synced.set_using_item_state(false, false);
        }
    }

    /// Elapsed draw ticks of the active bow use.
    fn pull_ticks(mob: &dyn PathfinderMob) -> i32 {
        let Some(use_state) = mob.living_base().active_item_use() else {
            return 0;
        };
        use_state.duration() - use_state.remaining_ticks()
    }

    /// The post-shot cooldown for the current difficulty: vanilla
    /// `AbstractSkeleton.reassessWeaponGoal` picks `getHardAttackInterval` on
    /// hard and `getAttackInterval` otherwise.
    fn next_attack_cooldown(&self, entity: &SharedEntity) -> i32 {
        let hard = entity
            .level()
            .is_some_and(|world| world.difficulty() == Difficulty::Hard);
        if hard {
            self.hard_attack_interval
        } else {
            self.normal_attack_interval
        }
    }
}

impl Goal for BowAttackGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::MOVE | GoalControls::LOOK
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        mob.target().is_some_and(|target| target.is_alive()) && Self::bow_hand(mob).is_some()
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        let navigation_done = mob.mob_base().navigation().lock().is_done();
        (mob.target().is_some_and(|target| target.is_alive()) || !navigation_done)
            && Self::bow_hand(mob).is_some()
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        mob.set_aggressive(true);
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        mob.set_aggressive(false);
        self.see_time = 0;
        self.attack_time = -1;
        Self::stop_drawing(mob);
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, entity: &SharedEntity) {
        let Some(target) = mob.target() else {
            return;
        };
        let target_position = target.position();
        let distance_sqr = mob.distance_to_sqr(target_position);
        let can_see = mob.has_line_of_sight_cached(target.as_ref());

        if can_see != (self.see_time > 0) {
            self.see_time = 0;
        }
        self.see_time += if can_see { 1 } else { -1 };

        if distance_sqr > self.attack_radius_sqr || self.see_time < STAND_STILL_SEE_TIME {
            mob.move_to_pos(target_position, self.speed_modifier);
            self.strafing_time = -1;
        } else {
            mob.mob_base().navigation().lock().stop();
            self.strafing_time += 1;
        }

        if self.strafing_time >= STAND_STILL_SEE_TIME {
            if rand::random::<f32>() < STRAFE_REROLL_CHANCE {
                self.strafing_clockwise = !self.strafing_clockwise;
            }
            if rand::random::<f32>() < STRAFE_REROLL_CHANCE {
                self.strafing_backwards = !self.strafing_backwards;
            }
            self.strafing_time = 0;
        }
        if self.strafing_time > -1 {
            if distance_sqr > self.attack_radius_sqr * 0.75 {
                self.strafing_backwards = false;
            } else if distance_sqr < self.attack_radius_sqr * 0.25 {
                self.strafing_backwards = true;
            }
            let forward = if self.strafing_backwards {
                -STRAFE_FORWARD
            } else {
                STRAFE_FORWARD
            };
            let right = if self.strafing_clockwise {
                STRAFE_RIGHT
            } else {
                -STRAFE_RIGHT
            };
            mob.mob_base()
                .controls()
                .lock()
                .move_control
                .strafe(forward, right);
        }

        mob.mob_base().controls().lock().look_control.set_look_at(
            DVec3::new(target_position.x, target.get_eye_y(), target_position.z),
            LOOK_YAW_SPEED,
            LOOK_PITCH_SPEED,
        );

        if mob.living_base().is_using_item() {
            if !can_see && self.see_time < GIVE_UP_WITHOUT_SIGHT_TICKS {
                Self::stop_drawing(mob);
            } else if can_see {
                let pull_ticks = Self::pull_ticks(mob);
                if pull_ticks >= BOW_CHARGE_TICKS {
                    Self::stop_drawing(mob);
                    let power = Self::bow_power(pull_ticks);
                    mob.perform_ranged_attack(entity, &target, power);
                    self.attack_time = self.next_attack_cooldown(entity);
                }
            }
        } else {
            self.attack_time -= 1;
            if self.attack_time <= 0
                && self.see_time >= GIVE_UP_WITHOUT_SIGHT_TICKS
                && let Some(hand) = Self::bow_hand(mob)
            {
                Self::start_drawing(mob, hand);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BOW_CHARGE_TICKS, BowAttackGoal};
    use crate::entity::ai::goal::selector::{Goal, GoalControl};

    #[test]
    fn bow_attack_goal_uses_move_and_look_controls() {
        let goal = BowAttackGoal::new(1.0, 40, 15.0);
        let controls = goal.controls();
        assert!(controls.contains(GoalControl::Move), "drives navigation");
        assert!(controls.contains(GoalControl::Look), "tracks the target");
        assert!(!controls.contains(GoalControl::Jump));
        assert!(goal.requires_update_every_tick());
    }

    #[test]
    fn bow_power_follows_the_vanilla_draw_curve() {
        // The 20-tick draw reaches exactly full power.
        assert!((BowAttackGoal::bow_power(BOW_CHARGE_TICKS) - 1.0).abs() < f32::EPSILON);
        // The curve caps above a full draw.
        assert!((BowAttackGoal::bow_power(40) - 1.0).abs() < f32::EPSILON);
        // A half draw is the vanilla `(0.25 + 1) / 3` fraction.
        assert!((BowAttackGoal::bow_power(10) - 0.416_666_66).abs() < 1e-5);
    }

    #[test]
    fn hard_difficulty_halves_the_post_shot_cooldown() {
        let goal = BowAttackGoal::new(1.0, 40, 15.0);
        assert_eq!(goal.normal_attack_interval, 40);
        assert_eq!(
            goal.hard_attack_interval, 20,
            "vanilla getHardAttackInterval"
        );

        let bogged_style = BowAttackGoal::new(1.0, 70, 12.0).with_hard_attack_interval(50);
        assert_eq!(bogged_style.normal_attack_interval, 70);
        assert_eq!(bogged_style.hard_attack_interval, 50);
    }
}
