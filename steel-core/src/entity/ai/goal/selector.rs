use std::any::type_name;
use std::fmt;
use std::iter;
use std::ops::BitOr;
use std::time::Instant;

use crate::entity::mob_tick_profiler::{
    MobTickPhase, mob_tick_phases_enabled, phase_span, record_goal_start,
};
use crate::entity::{PathfinderMob, SharedEntity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalControl {
    Move,
    Look,
    Jump,
    Target,
}

impl GoalControl {
    const ALL: [Self; 4] = [Self::Move, Self::Look, Self::Jump, Self::Target];

    /// Position of this control in [`Self::ALL`], used to index per-control caches.
    const fn index(self) -> usize {
        match self {
            Self::Move => 0,
            Self::Look => 1,
            Self::Jump => 2,
            Self::Target => 3,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct GoalControls(u8);

impl GoalControls {
    pub const EMPTY: Self = Self(0);
    pub const MOVE: Self = Self(1 << 0);
    pub const LOOK: Self = Self(1 << 1);
    pub const JUMP: Self = Self(1 << 2);
    pub const TARGET: Self = Self(1 << 3);

    #[must_use]
    pub const fn from_control(control: GoalControl) -> Self {
        match control {
            GoalControl::Move => Self::MOVE,
            GoalControl::Look => Self::LOOK,
            GoalControl::Jump => Self::JUMP,
            GoalControl::Target => Self::TARGET,
        }
    }

    #[must_use]
    pub const fn contains(self, control: GoalControl) -> bool {
        self.0 & Self::from_control(control).0 != 0
    }

    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub const fn insert(&mut self, control: GoalControl) {
        self.0 |= Self::from_control(control).0;
    }

    pub const fn remove(&mut self, control: GoalControl) {
        self.0 &= !Self::from_control(control).0;
    }

    /// Builds a control set from raw flag bits; test-only conveniences.
    #[cfg(test)]
    const fn from_bits_for_test(bits: u8) -> Self {
        Self(bits)
    }

    pub fn iter(self) -> impl Iterator<Item = GoalControl> {
        // Visit only set flags, retaining the established MOVE/LOOK/JUMP/TARGET order.
        let mut remaining = self.0 & 0b1111;
        iter::from_fn(move || {
            if remaining == 0 {
                return None;
            }
            let index = remaining.trailing_zeros() as usize;
            remaining &= remaining - 1;
            Some(GoalControl::ALL[index])
        })
    }
}

impl fmt::Debug for GoalControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl BitOr for GoalControls {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

pub trait Goal: Send {
    /// Concrete goal type used only for opt-in profiler attribution.
    fn profiler_name(&self) -> &'static str {
        type_name::<Self>()
    }

    fn controls(&self) -> GoalControls;

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool;

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        self.can_use(mob)
    }

    fn is_interruptable(&self) -> bool {
        true
    }

    fn is_panic_goal(&self) -> bool {
        false
    }

    fn start(&mut self, _mob: &dyn PathfinderMob) {}

    fn stop(&mut self, _mob: &dyn PathfinderMob) {}

    fn requires_update_every_tick(&self) -> bool {
        false
    }

    /// Whether `can_use` may be sampled at
    /// [`PerformanceConfig::goal_recheck_interval_ticks`] instead of every tick.
    ///
    /// Only goals whose `can_use` runs an entity/targeting search should opt in.
    /// Goals that guard a state machine step (float, panic, look) must not, because
    /// skipping their check would change what the mob does rather than how quickly
    /// it notices something. The interval defaults to `1`, so enabling the setting
    /// is the only way this has any effect.
    fn samples_can_use(&self) -> bool {
        false
    }

    /// Distance beyond which this goal provably cannot start, in blocks.
    ///
    /// The selector exposes this so entity queries can drop candidates before any
    /// goal code runs. Returning `None` (the default) means the goal makes no such
    /// claim and the candidate is kept.
    fn start_reach(&self) -> Option<f64> {
        None
    }

    fn tick(&mut self, _mob: &dyn PathfinderMob, _entity: &SharedEntity) {}
}

struct WrappedGoal {
    priority: i32,
    goal: Box<dyn Goal>,
    running: bool,
    /// Ticks to skip between `can_use` checks; `1` means check every tick.
    ///
    /// Leaf exposes the same knob as `perf.entity-goal.start-tick-chance`. Only
    /// `can_use` is sampled: `can_continue_to_use` and `tick` still run every tick
    /// for a goal that is already running, so a mob never stops noticing something
    /// it is committed to.
    recheck_interval: u16,
    /// Counts down between checks; when it reaches zero `can_use` runs and it resets.
    recheck_countdown: u16,
}

impl WrappedGoal {
    fn new(priority: i32, goal: Box<dyn Goal>) -> Self {
        Self {
            priority,
            goal,
            running: false,
            recheck_interval: 1,
            recheck_countdown: 0,
        }
    }

    const fn is_running(&self) -> bool {
        self.running
    }

    fn goal(&self) -> &dyn Goal {
        self.goal.as_ref()
    }

    fn controls(&self) -> GoalControls {
        self.goal.controls()
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        if self.recheck_interval > 1 {
            if self.recheck_countdown > 0 {
                self.recheck_countdown -= 1;
                return false;
            }
            self.recheck_countdown = self.recheck_interval - 1;
        }
        self.goal.can_use(mob)
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        self.goal.can_continue_to_use(mob)
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        if self.running {
            return;
        }
        self.running = true;
        self.goal.start(mob);
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        if !self.running {
            return;
        }
        self.running = false;
        self.goal.stop(mob);
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, entity: &SharedEntity) {
        self.goal.tick(mob, entity);
    }

    fn requires_update_every_tick(&self) -> bool {
        self.goal.requires_update_every_tick()
    }

    fn start_reach(&self) -> Option<f64> {
        self.goal.start_reach()
    }

    fn is_panic_goal(&self) -> bool {
        self.goal.is_panic_goal()
    }
}

/// Rank of the goal currently holding one control, cached for the goal-selection pass.
///
/// Vanilla (and the previous implementation here) answered "may this candidate take
/// these controls?" by scanning every goal once per control. The crowd profile puts
/// that scan on the hot path: `mob_tick.ai.goals` is the single largest phase. The
/// selector now keeps the holder of each control together with the priority it
/// presents to candidates, so the check is four comparisons instead of a scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ControlHolder {
    /// Index into `available_goals` of the running goal holding this control.
    index: usize,
    /// Priority a candidate must beat to replace the holder; `None` when the holder
    /// is not interruptable, which no candidate can outrank.
    replaceable_at: Option<i32>,
}

impl ControlHolder {
    const fn holding(index: usize, priority: i32, interruptable: bool) -> Self {
        Self {
            index,
            replaceable_at: if interruptable { Some(priority) } else { None },
        }
    }

    const fn is_replaceable_by(self, candidate_priority: i32) -> bool {
        match self.replaceable_at {
            Some(priority) => candidate_priority < priority,
            None => false,
        }
    }
}

pub struct GoalSelector {
    available_goals: Vec<WrappedGoal>,
    disabled_controls: GoalControls,
    /// One entry per [`GoalControl`], in `GoalControl::ALL` order, filled during
    /// [`Self::tick`] and cleared at its end.
    control_holders: [Option<ControlHolder>; GoalControl::ALL.len()],
    /// Interval last applied from the world configuration, or `None` before the
    /// first tick resolved it. Goals are added by dozens of mob constructors that
    /// have no world at hand, so the interval is picked up once, on the first tick,
    /// and then only when the configured value changes.
    applied_recheck_interval: Option<u16>,
}

impl GoalSelector {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            available_goals: Vec::new(),
            disabled_controls: GoalControls::EMPTY,
            control_holders: [None; GoalControl::ALL.len()],
            applied_recheck_interval: None,
        }
    }

    /// Applies the world's goal recheck interval if it differs from the last applied
    /// value. Called from `tick`, so no mob constructor needs a world reference.
    fn sync_recheck_interval(&mut self, mob: &dyn PathfinderMob) {
        let Some(world) = mob.level() else {
            return;
        };
        let interval = world
            .performance_config()
            .goal_recheck_interval_ticks
            .max(1);
        if self.applied_recheck_interval == Some(interval) {
            return;
        }
        self.applied_recheck_interval = Some(interval);
        self.apply_recheck_interval(interval);
    }

    pub fn add_goal<G>(&mut self, priority: i32, goal: G)
    where
        G: Goal + 'static,
    {
        self.available_goals
            .push(WrappedGoal::new(priority, Box::new(goal)));
    }

    /// Largest `start_reach` claimed by any installed goal, or `0.0` when no goal
    /// makes a claim.
    ///
    /// Published to [`MobBase`] when goals are installed so spatial queries can
    /// reject distant candidates without taking the selector lock.
    ///
    /// [`MobBase`]: crate::entity::mob::MobBase
    #[must_use]
    pub fn max_start_reach(&self) -> f64 {
        self.available_goals
            .iter()
            .filter_map(WrappedGoal::start_reach)
            .fold(0.0_f64, f64::max)
    }

    /// Applies [`PerformanceConfig::goal_recheck_interval_ticks`] to the goals that
    /// opted into `samples_can_use`.
    ///
    /// Called when the selector is created with the server configuration available,
    /// so the per-goal countdowns stay independent and the selection order is
    /// unchanged.
    pub fn apply_recheck_interval(&mut self, interval: u16) {
        for wrapped in &mut self.available_goals {
            wrapped.recheck_interval = if wrapped.goal.samples_can_use() {
                interval.max(1)
            } else {
                1
            };
            wrapped.recheck_countdown = 0;
        }
    }

    /// Stops and removes matching goals. `mob` supplies the stop-hook context.
    pub fn remove_all_goals(
        &mut self,
        mob: &dyn PathfinderMob,
        mut predicate: impl FnMut(&dyn Goal) -> bool,
    ) {
        for wrapped in &mut self.available_goals {
            if predicate(wrapped.goal()) && wrapped.is_running() {
                wrapped.stop(mob);
            }
        }
        self.available_goals
            .retain(|wrapped| !predicate(wrapped.goal()));
    }

    pub fn tick(&mut self, mob: &dyn PathfinderMob, entity: &SharedEntity) {
        self.sync_recheck_interval(mob);
        // Stopping a goal and recording which control it holds are both driven by
        // that goal's own running state, so one pass answers both. Splitting them
        // meant the whole goal list was walked twice per tick with the same virtual
        // `controls()` call on each running goal.
        let cleanup_span = phase_span(MobTickPhase::AiGoalsCleanup);
        self.control_holders = [None; GoalControl::ALL.len()];
        for index in 0..self.available_goals.len() {
            let disabled_controls = self.disabled_controls;
            let goal = &mut self.available_goals[index];
            if !goal.is_running() {
                continue;
            }
            let controls = goal.controls();
            if controls.intersects(disabled_controls) || !goal.can_continue_to_use(mob) {
                goal.stop(mob);
                continue;
            }

            // Snapshot which running goal holds each control. The candidate pass below
            // used to rescan every goal once per control of every candidate; with the
            // holders cached the occupancy check is a few comparisons instead.
            let priority = goal.priority;
            let interruptable = goal.goal.is_interruptable();
            for control in controls.iter() {
                self.control_holders[control.index()] =
                    Some(ControlHolder::holding(index, priority, interruptable));
            }
        }

        drop(cleanup_span);
        let select_span = phase_span(MobTickPhase::AiGoalsSelect);
        let profile_can_use = mob_tick_phases_enabled();
        for index in 0..self.available_goals.len() {
            if !self.can_start_goal(index) {
                continue;
            }
            let can_use = if profile_can_use {
                let name = self.available_goals[index].goal.profiler_name();
                let _span = phase_span(MobTickPhase::AiGoalsCanUse);
                let start = Instant::now();
                let result = self.available_goals[index].can_use(mob);
                record_goal_start(name, start.elapsed());
                result
            } else {
                self.available_goals[index].can_use(mob)
            };
            if !can_use {
                continue;
            }

            let controls = self.available_goals[index].controls();
            let priority = self.available_goals[index].priority;
            let interruptable = self.available_goals[index].goal.is_interruptable();

            // Stop every goal this candidate displaces before starting it, matching the
            // per-control order the uncached implementation produced.
            for control in controls.iter() {
                let slot = control.index();
                if let Some(holder) = self.control_holders[slot]
                    && holder.index != index
                {
                    self.available_goals[holder.index].stop(mob);
                    self.control_holders[slot] = None;
                }
            }
            for control in controls.iter() {
                self.control_holders[control.index()] =
                    Some(ControlHolder::holding(index, priority, interruptable));
            }
            self.available_goals[index].start(mob);
        }

        drop(select_span);
        self.tick_running_goals(mob, entity, true);
    }

    pub fn tick_running_goals(
        &mut self,
        mob: &dyn PathfinderMob,
        entity: &SharedEntity,
        force_tick_all_running_goals: bool,
    ) {
        let _span = phase_span(MobTickPhase::AiGoalsRunning);
        for goal in &mut self.available_goals {
            if goal.is_running()
                && (force_tick_all_running_goals || goal.requires_update_every_tick())
            {
                goal.tick(mob, entity);
            }
        }
    }

    pub const fn disable_control(&mut self, control: GoalControl) {
        self.disabled_controls.insert(control);
    }

    pub const fn enable_control(&mut self, control: GoalControl) {
        self.disabled_controls.remove(control);
    }

    pub const fn set_control(&mut self, control: GoalControl, enabled: bool) {
        if enabled {
            self.enable_control(control);
        } else {
            self.disable_control(control);
        }
    }

    #[must_use]
    pub fn running_goal_count(&self) -> usize {
        self.available_goals
            .iter()
            .filter(|goal| goal.is_running())
            .count()
    }

    #[must_use]
    pub const fn available_goal_count(&self) -> usize {
        self.available_goals.len()
    }

    #[must_use]
    pub(crate) fn has_running_panic_goal(&self) -> bool {
        self.available_goals
            .iter()
            .any(|goal| goal.is_running() && goal.is_panic_goal())
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn available_goal_priorities(&self) -> Vec<i32> {
        self.available_goals
            .iter()
            .map(|goal| goal.priority)
            .collect()
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) const fn is_control_disabled(&self, control: GoalControl) -> bool {
        self.disabled_controls.contains(control)
    }

    fn can_start_goal(&self, index: usize) -> bool {
        let goal = &self.available_goals[index];
        !goal.is_running()
            && !goal.controls().intersects(self.disabled_controls)
            && self.goal_can_be_replaced_for_all_controls(index)
    }

    /// Answers vanilla's `goalCanBeReplacedForAllFlags` from the control holders
    /// snapshotted at the start of [`Self::tick`].
    fn goal_can_be_replaced_for_all_controls(&self, candidate_index: usize) -> bool {
        let candidate = &self.available_goals[candidate_index];
        candidate.controls().iter().all(|control| {
            self.control_holders[control.index()]
                .is_none_or(|holder| holder.is_replaceable_by(candidate.priority))
        })
    }

    #[cfg(test)]
    #[must_use]
    fn running_priorities(&self) -> Vec<i32> {
        self.available_goals
            .iter()
            .filter(|goal| goal.is_running())
            .map(|goal| goal.priority)
            .collect()
    }

    #[cfg(test)]
    fn is_priority_running(&self, priority: i32) -> bool {
        self.available_goals
            .iter()
            .any(|goal| goal.priority == priority && goal.is_running())
    }
}

impl Default for GoalSelector {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for GoalSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoalSelector")
            .field("available_goals", &self.available_goals.len())
            .field("running_goals", &self.running_goal_count())
            .field("disabled_controls", &self.disabled_controls)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use std::sync::Weak;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use glam::DVec3;
    use steel_registry::entity_type::EntityTypeRef;
    use steel_registry::{init_vanilla_registry, vanilla_entities};
    use steel_utils::locks::SyncMutex;

    use super::*;
    use crate::entity::{
        Entity, EntityBase, LivingEntity, LivingEntityBase, Mob, MobBase, PathfinderMob,
    };

    #[test]
    fn control_iterator_visits_known_flags_in_order_for_every_bit_pattern() {
        for bits in u8::MIN..=u8::MAX {
            let controls = GoalControls::from_bits_for_test(bits);
            let expected: Vec<_> = GoalControl::ALL
                .into_iter()
                .filter(|control| controls.contains(*control))
                .collect();
            assert_eq!(controls.iter().collect::<Vec<_>>(), expected);
        }
    }

    struct TestPathfinderMob {
        base: EntityBase,
        living_base: LivingEntityBase,
        mob_base: MobBase,
        mob_flags: SyncMutex<i8>,
        health: SyncMutex<f32>,
    }

    impl TestPathfinderMob {
        fn new() -> Self {
            init_vanilla_registry();
            Self {
                base: EntityBase::new(
                    1,
                    DVec3::ZERO,
                    vanilla_entities::PIG.dimensions,
                    Weak::new(),
                ),
                living_base: LivingEntityBase::new(&vanilla_entities::PIG),
                mob_base: MobBase::new(),
                mob_flags: SyncMutex::new(0),
                health: SyncMutex::new(10.0),
            }
        }
    }

    crate::entity::impl_test_downcast_type!(TestPathfinderMob);

    impl Entity for TestPathfinderMob {
        fn base(&self) -> &EntityBase {
            &self.base
        }

        fn entity_type(&self) -> EntityTypeRef {
            &vanilla_entities::PIG
        }
    }

    impl LivingEntity for TestPathfinderMob {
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

    impl Mob for TestPathfinderMob {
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

    impl PathfinderMob for TestPathfinderMob {}

    struct StaticGoal {
        controls: GoalControls,
        can_use: bool,
        can_continue: bool,
        interruptable: bool,
        requires_update_every_tick: bool,
        tick_count: Option<&'static AtomicUsize>,
        can_use_once: bool,
        panic_goal: bool,
        sample_can_use: bool,
    }

    impl StaticGoal {
        const fn new(controls: GoalControls) -> Self {
            Self {
                controls,
                can_use: true,
                can_continue: true,
                interruptable: true,
                requires_update_every_tick: false,
                tick_count: None,
                can_use_once: false,
                panic_goal: false,
                sample_can_use: false,
            }
        }

        const fn non_interruptable(mut self) -> Self {
            self.interruptable = false;
            self
        }

        const fn samples_can_use(mut self) -> Self {
            self.sample_can_use = true;
            self
        }

        const fn with_can_continue(mut self, can_continue: bool) -> Self {
            self.can_continue = can_continue;
            self
        }

        const fn with_can_use_once(mut self) -> Self {
            self.can_use_once = true;
            self
        }

        const fn with_update_every_tick(mut self) -> Self {
            self.requires_update_every_tick = true;
            self
        }

        const fn with_tick_counter(mut self, tick_count: &'static AtomicUsize) -> Self {
            self.tick_count = Some(tick_count);
            self
        }

        const fn with_panic_goal(mut self) -> Self {
            self.panic_goal = true;
            self
        }
    }

    impl Goal for StaticGoal {
        fn controls(&self) -> GoalControls {
            self.controls
        }

        fn can_use(&mut self, _mob: &dyn PathfinderMob) -> bool {
            if self.can_use_once {
                if !self.can_use {
                    return false;
                }
                self.can_use = false;
                return true;
            }
            self.can_use
        }

        fn can_continue_to_use(&mut self, _mob: &dyn PathfinderMob) -> bool {
            self.can_continue
        }

        fn is_interruptable(&self) -> bool {
            self.interruptable
        }

        fn is_panic_goal(&self) -> bool {
            self.panic_goal
        }

        fn requires_update_every_tick(&self) -> bool {
            self.requires_update_every_tick
        }

        fn samples_can_use(&self) -> bool {
            self.sample_can_use
        }

        fn tick(&mut self, _mob: &dyn PathfinderMob, _entity: &SharedEntity) {
            if let Some(tick_count) = self.tick_count {
                tick_count.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    #[test]
    fn recheck_interval_samples_only_the_expensive_check() {
        let mob = Arc::new(TestPathfinderMob::new());

        // interval 1 (the default) must call through every single tick.
        let mut every_tick = WrappedGoal::new(4, Box::new(StaticGoal::new(GoalControls::MOVE)));
        for _ in 0..5 {
            assert!(every_tick.can_use(mob.as_ref()));
        }

        // interval 3 must call through on the first tick and then every third tick.
        let mut sampled = WrappedGoal::new(
            4,
            Box::new(StaticGoal::new(GoalControls::MOVE).samples_can_use()),
        );
        sampled.recheck_interval = 3;
        let called: Vec<bool> = (0..7).map(|_| sampled.can_use(mob.as_ref())).collect();
        assert_eq!(
            called,
            vec![true, false, false, true, false, false, true],
            "one check per interval, starting immediately"
        );

        // A goal that does not opt in keeps its interval at 1 even when the
        // configured value is higher.
        let mut selector = GoalSelector::new();
        selector.add_goal(1, StaticGoal::new(GoalControls::MOVE));
        selector.apply_recheck_interval(4);
        assert_eq!(selector.available_goals[0].recheck_interval, 1);

        let mut opted_in = GoalSelector::new();
        opted_in.add_goal(1, StaticGoal::new(GoalControls::MOVE).samples_can_use());
        opted_in.apply_recheck_interval(4);
        assert_eq!(opted_in.available_goals[0].recheck_interval, 4);
        // A zero interval is treated as vanilla.
        opted_in.apply_recheck_interval(0);
        assert_eq!(opted_in.available_goals[0].recheck_interval, 1);
    }

    static RUNNING_TICK_COUNT: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn lower_priority_goal_replaces_running_goal_for_same_control() {
        let mob = Arc::new(TestPathfinderMob::new());
        let mob_entity: SharedEntity = Arc::<TestPathfinderMob>::clone(&mob);
        let mut selector = GoalSelector::new();
        selector.add_goal(5, StaticGoal::new(GoalControls::MOVE));
        selector.tick(mob.as_ref(), &mob_entity);

        selector.add_goal(3, StaticGoal::new(GoalControls::MOVE));
        selector.tick(mob.as_ref(), &mob_entity);

        assert_eq!(selector.running_goal_count(), 1);
        assert!(selector.is_priority_running(3));
    }

    #[test]
    fn non_interruptable_goal_blocks_replacement() {
        let mob = Arc::new(TestPathfinderMob::new());
        let mob_entity: SharedEntity = Arc::<TestPathfinderMob>::clone(&mob);
        let mut selector = GoalSelector::new();
        selector.add_goal(5, StaticGoal::new(GoalControls::MOVE).non_interruptable());
        selector.tick(mob.as_ref(), &mob_entity);

        selector.add_goal(3, StaticGoal::new(GoalControls::MOVE));
        selector.tick(mob.as_ref(), &mob_entity);

        assert_eq!(selector.running_goal_count(), 1);
        assert!(selector.is_priority_running(5));
    }

    #[test]
    fn disabled_control_stops_running_goal() {
        let mob = Arc::new(TestPathfinderMob::new());
        let mob_entity: SharedEntity = Arc::<TestPathfinderMob>::clone(&mob);
        let mut selector = GoalSelector::new();
        selector.add_goal(5, StaticGoal::new(GoalControls::MOVE));
        selector.tick(mob.as_ref(), &mob_entity);

        selector.disable_control(GoalControl::Move);
        selector.tick(mob.as_ref(), &mob_entity);

        assert_eq!(selector.running_goal_count(), 0);
    }

    #[test]
    fn tick_running_goals_respects_requires_update_every_tick() {
        RUNNING_TICK_COUNT.store(0, Ordering::Relaxed);
        let mob = Arc::new(TestPathfinderMob::new());
        let mob_entity: SharedEntity = Arc::<TestPathfinderMob>::clone(&mob);
        let mut selector = GoalSelector::new();
        selector.add_goal(
            5,
            StaticGoal::new(GoalControls::MOVE)
                .with_update_every_tick()
                .with_tick_counter(&RUNNING_TICK_COUNT),
        );
        selector.tick(mob.as_ref(), &mob_entity);

        selector.tick_running_goals(mob.as_ref(), &mob_entity, false);

        assert_eq!(RUNNING_TICK_COUNT.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn cleanup_stops_goal_that_can_no_longer_continue() {
        let mob = Arc::new(TestPathfinderMob::new());
        let mob_entity: SharedEntity = Arc::<TestPathfinderMob>::clone(&mob);
        let mut selector = GoalSelector::new();
        selector.add_goal(
            5,
            StaticGoal::new(GoalControls::MOVE)
                .with_can_continue(false)
                .with_can_use_once(),
        );

        selector.tick(mob.as_ref(), &mob_entity);
        selector.tick(mob.as_ref(), &mob_entity);

        assert_eq!(selector.running_goal_count(), 0);
    }

    #[test]
    fn running_panic_goal_is_visible_to_pathfinder_mob() {
        let mob = Arc::new(TestPathfinderMob::new());
        let mob_entity: SharedEntity = Arc::<TestPathfinderMob>::clone(&mob);
        mob.mob_base()
            .goal_selector()
            .lock()
            .add_goal(1, StaticGoal::new(GoalControls::MOVE).with_panic_goal());

        assert!(!mob.is_panicking());

        mob.mob_base()
            .goal_selector()
            .lock()
            .tick(mob.as_ref(), &mob_entity);

        assert!(
            mob.mob_base()
                .goal_selector()
                .lock()
                .has_running_panic_goal()
        );
        assert!(mob.is_panicking());
    }

    #[test]
    fn remove_all_goals_stops_matching_running_goals_and_keeps_others() {
        let mob = Arc::new(TestPathfinderMob::new());
        let mob_entity: SharedEntity = Arc::<TestPathfinderMob>::clone(&mob);
        let mut selector = GoalSelector::new();
        selector.add_goal(3, StaticGoal::new(GoalControls::MOVE));
        selector.add_goal(7, StaticGoal::new(GoalControls::LOOK));
        selector.tick(mob.as_ref(), &mob_entity);
        assert_eq!(selector.running_goal_count(), 2);

        selector.remove_all_goals(mob.as_ref(), |goal| goal.controls() == GoalControls::MOVE);

        assert_eq!(selector.available_goal_count(), 1);
        assert!(
            selector.is_priority_running(7),
            "the non-matching goal must keep running through removal"
        );
        assert!(
            !selector.is_priority_running(3),
            "the removed goal must be gone entirely"
        );

        selector.tick(mob.as_ref(), &mob_entity);
        assert_eq!(selector.running_goal_count(), 1);
        assert!(selector.is_priority_running(7));
    }

    /// The uncached selection algorithm, kept verbatim as an oracle.
    ///
    /// `GoalSelector::tick` replaced its per-control scan with cached control
    /// holders. This function reproduces the previous behavior so the two can be
    /// compared on the same goal configurations.
    fn tick_with_per_control_scan(
        selector: &mut GoalSelector,
        mob: &dyn PathfinderMob,
        entity: &SharedEntity,
    ) {
        for index in 0..selector.available_goals.len() {
            let should_stop = {
                let disabled_controls = selector.disabled_controls;
                let goal = &mut selector.available_goals[index];
                goal.is_running()
                    && (goal.controls().intersects(disabled_controls)
                        || !goal.can_continue_to_use(mob))
            };
            if should_stop {
                selector.available_goals[index].stop(mob);
            }
        }

        for index in 0..selector.available_goals.len() {
            let candidate = &selector.available_goals[index];
            let startable = !candidate.is_running()
                && !candidate.controls().intersects(selector.disabled_controls)
                && candidate.controls().iter().all(|control| {
                    let holder = selector
                        .available_goals
                        .iter()
                        .position(|goal| goal.is_running() && goal.controls().contains(control));
                    match holder {
                        Some(current) => {
                            let holder = &selector.available_goals[current];
                            holder.goal.is_interruptable() && candidate.priority < holder.priority
                        }
                        None => true,
                    }
                });
            if !startable {
                continue;
            }
            if !selector.available_goals[index].can_use(mob) {
                continue;
            }

            let controls = selector.available_goals[index].controls();
            let mut displaced = Vec::new();
            for control in controls.iter() {
                let current = selector
                    .available_goals
                    .iter()
                    .position(|goal| goal.is_running() && goal.controls().contains(control));
                if let Some(current_index) = current
                    && !displaced.contains(&current_index)
                {
                    displaced.push(current_index);
                }
            }
            for current_index in displaced {
                selector.available_goals[current_index].stop(mob);
            }
            selector.available_goals[index].start(mob);
        }

        selector.tick_running_goals(mob, entity, true);
    }

    /// Compares the cached selection pass against the per-control scan oracle.
    #[test]
    fn cached_control_holders_match_per_control_scan() {
        // (priority, controls, interruptable, can_use)
        let configurations: [[(i32, u8, bool, bool); 5]; 4] = [
            [
                (0, 0b0001, true, true),
                (2, 0b0011, true, true),
                (7, 0b0100, true, true),
                (7, 0b1000, false, true),
                (9, 0b0001, true, false),
            ],
            [
                (3, 0b0011, false, true),
                (4, 0b0010, true, true),
                (4, 0b0100, true, true),
                (5, 0b1111, true, true),
                (6, 0b0001, true, true),
            ],
            [
                (1, 0b1000, true, true),
                (1, 0b0001, true, true),
                (2, 0b0010, true, false),
                (2, 0b0010, true, true),
                (3, 0b0100, false, false),
            ],
            [
                (0, 0b1111, false, false),
                (1, 0b0110, true, true),
                (1, 0b1001, true, true),
                (8, 0b0001, false, true),
                (8, 0b1111, true, true),
            ],
        ];

        for configuration in configurations {
            let mob = Arc::new(TestPathfinderMob::new());
            let mob_entity: SharedEntity = Arc::<TestPathfinderMob>::clone(&mob);

            let build = || {
                let mut selector = GoalSelector::new();
                for (priority, controls, interruptable, can_use) in configuration {
                    let controls = GoalControls::from_bits_for_test(controls);
                    let mut goal = StaticGoal::new(controls);
                    goal.can_use = can_use;
                    goal.interruptable = interruptable;
                    selector.add_goal(priority, goal);
                }
                selector
            };

            let mut cached = build();
            let mut oracle = build();

            for _ in 0..12 {
                cached.tick(mob.as_ref(), &mob_entity);
                tick_with_per_control_scan(&mut oracle, mob.as_ref(), &mob_entity);

                let mut cached_running = cached.running_priorities();
                let mut oracle_running = oracle.running_priorities();
                cached_running.sort_unstable();
                oracle_running.sort_unstable();
                assert_eq!(
                    cached_running, oracle_running,
                    "running set diverged for configuration {configuration:?}"
                );
            }
        }
    }

    #[test]
    fn pathfinder_mob_remove_free_will_clears_all_goals() {
        let mob = Arc::new(TestPathfinderMob::new());
        let mob_entity: SharedEntity = Arc::<TestPathfinderMob>::clone(&mob);
        {
            let mut selector = mob.mob_base().goal_selector().lock();
            selector.add_goal(1, StaticGoal::new(GoalControls::MOVE));
            selector.add_goal(2, StaticGoal::new(GoalControls::LOOK));
            selector.tick(mob.as_ref(), &mob_entity);
            assert_eq!(selector.running_goal_count(), 2);
        }

        mob.remove_free_will();

        let selector = mob.mob_base().goal_selector().lock();
        assert_eq!(selector.available_goal_count(), 0);
        assert_eq!(selector.running_goal_count(), 0);
    }
}
