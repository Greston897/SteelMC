//! Per-mob tick phase breakdown for the MSPT profiler.
//!
//! The per-type rows (`entity:creeper`) answer "which type is expensive" but not
//! "what inside one tick is expensive". The entity hot path is a long chain —
//! base tick, mob effects, equipment, goal selectors, navigation, travel,
//! block-contact effects, freezing, entity pushing — and guessing which link to
//! attack is how optimization work stalls.
//!
//! While the profiler is enabled, [`MobTickPhases::enable`] flips a thread-local
//! flag for the duration of one entity tick; the phase guards deep inside
//! `default_ai_step` then time themselves into a thread-local batch. Entity ticks
//! run on a pool, so a worker records into its own batch and [`take_phases`] hands
//! that batch back with the rest of the candidate's result. The manager then folds
//! every batch in on the tick thread, which keeps the workers lock-free. With
//! profiling off every guard is a cheap no-op.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustc_hash::{FxBuildHasher, FxHashMap};

use crate::server::mspt_profiler::{BatchAccum, MsptCategory, MsptProfiler};

/// A timed phase of one living-entity tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MobTickPhase {
    /// `Entity` base tick: portal handling, fluid scan, swimming, fire, synced data.
    BaseTick,
    /// Mob effects and equipment-change detection.
    EffectsEquipment,
    /// Goal selectors, navigation, per-type `server_ai_step`, control ticks.
    Ai,
    /// `Sensing::tick` inside `Mob::mob_server_ai_step`.
    AiSensing,
    /// Goal and target selector ticking.
    AiGoals,
    /// Stop obsolete goals and rebuild control holders.
    AiGoalsCleanup,
    /// Select and start eligible goals.
    AiGoalsSelect,
    /// Evaluate the start predicate of an eligible goal.
    AiGoalsCanUse,
    /// Find nearby targets for avoidance.
    AiAvoidSearch,
    /// Sample positions away from a target.
    AiAvoidRandomPosition,
    /// Build an avoidance path.
    AiAvoidPath,
    /// Tick currently running goals.
    AiGoalsRunning,
    /// Path navigation tick plus `custom_server_ai_step`.
    AiNavigation,
    /// Move/look/jump controllers and the rest of `Mob::mob_server_ai_step`.
    AiControls,
    /// `travel`: collision, physics, movement.
    Travel,
    /// The collision-resolving move inside `travel`.
    TravelMove,
    /// Entity broad-phase collision gathering in movement physics.
    MoveEntityCollisions,
    /// World-border and block collision gathering in movement physics.
    MoveWorldCollisions,
    /// Axis collision resolution in movement physics.
    MoveResolve,
    /// Step-up search in movement physics.
    MoveStepUp,
    /// Commit the resolved position to the entity and spatial index.
    MovePosition,
    /// Refresh the supporting block after moving.
    MoveSupport,
    /// Apply fall damage and refresh fluid contact after moving.
    MoveFall,
    /// Apply movement-related callbacks and game events.
    MoveEffects,
    /// Movement-snapshot bookkeeping before the block sweep.
    TravelSnapshot,
    /// `step_on` block behavior for the block below the entity.
    TravelStepOn,
    /// Block-contact effects for this tick's movement segments.
    BlockEffects,
    /// Block-effect movement segment traversal including callbacks.
    BlockEffectsSweep,
    /// Block state reads during inside-block traversal.
    BlockEffectsStateRead,
    /// Apply collected effects and finish fire/freezing bookkeeping.
    BlockEffectsFinish,
    /// Powder-snow freezing bookkeeping.
    Freezing,
    /// Entity pushing and cramming.
    Push,
    /// Remaining living-entity bookkeeping (combat status, attributes, rotations).
    Bookkeeping,
}

impl MobTickPhase {
    const ALL: [Self; 33] = [
        Self::BaseTick,
        Self::EffectsEquipment,
        Self::Ai,
        Self::AiSensing,
        Self::AiGoals,
        Self::AiNavigation,
        Self::AiControls,
        Self::Travel,
        Self::TravelMove,
        Self::TravelSnapshot,
        Self::TravelStepOn,
        Self::BlockEffects,
        Self::Freezing,
        Self::Push,
        Self::Bookkeeping,
        Self::AiGoalsCleanup,
        Self::AiGoalsSelect,
        Self::AiGoalsRunning,
        Self::AiGoalsCanUse,
        Self::AiAvoidSearch,
        Self::AiAvoidRandomPosition,
        Self::AiAvoidPath,
        Self::MoveEntityCollisions,
        Self::MoveWorldCollisions,
        Self::MoveResolve,
        Self::MoveStepUp,
        Self::MovePosition,
        Self::MoveSupport,
        Self::MoveFall,
        Self::MoveEffects,
        Self::BlockEffectsSweep,
        Self::BlockEffectsStateRead,
        Self::BlockEffectsFinish,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::BaseTick => "mob_tick.base_tick",
            Self::EffectsEquipment => "mob_tick.effects_equipment",
            Self::Ai => "mob_tick.ai",
            Self::AiSensing => "mob_tick.ai.sensing",
            Self::AiGoals => "mob_tick.ai.goals",
            Self::AiGoalsCleanup => "mob_tick.ai.goals.cleanup",
            Self::AiGoalsSelect => "mob_tick.ai.goals.select",
            Self::AiGoalsCanUse => "mob_tick.ai.goals.can_use",
            Self::AiGoalsRunning => "mob_tick.ai.goals.running",
            Self::AiAvoidSearch => "mob_tick.ai.goals.avoid.search",
            Self::AiAvoidRandomPosition => "mob_tick.ai.goals.avoid.random_position",
            Self::AiAvoidPath => "mob_tick.ai.goals.avoid.path",
            Self::AiNavigation => "mob_tick.ai.navigation",
            Self::AiControls => "mob_tick.ai.controls",
            Self::Travel => "mob_tick.travel",
            Self::TravelMove => "mob_tick.travel.move",
            Self::MoveEntityCollisions => "entity_move.entity_collisions",
            Self::MoveWorldCollisions => "entity_move.world_collisions",
            Self::MoveResolve => "entity_move.resolve",
            Self::MoveStepUp => "entity_move.step_up",
            Self::MovePosition => "entity_move.position",
            Self::MoveSupport => "entity_move.support",
            Self::MoveFall => "entity_move.fall",
            Self::MoveEffects => "entity_move.effects",

            Self::TravelSnapshot => "mob_tick.travel.snapshot",
            Self::TravelStepOn => "mob_tick.travel.step_on",
            Self::BlockEffects => "mob_tick.block_effects",
            Self::BlockEffectsSweep => "mob_tick.block_effects.sweep",
            Self::BlockEffectsStateRead => "mob_tick.block_effects.state_read",
            Self::BlockEffectsFinish => "mob_tick.block_effects.finish",
            Self::Freezing => "mob_tick.freezing",
            Self::Push => "mob_tick.push",
            Self::Bookkeeping => "mob_tick.bookkeeping",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::BaseTick => 0,
            Self::EffectsEquipment => 1,
            Self::Ai => 2,
            Self::AiSensing => 3,
            Self::AiGoals => 4,
            Self::AiNavigation => 5,
            Self::AiControls => 6,
            Self::Travel => 7,
            Self::TravelMove => 8,
            Self::TravelSnapshot => 9,
            Self::TravelStepOn => 10,
            Self::BlockEffects => 11,
            Self::Freezing => 12,
            Self::Push => 13,
            Self::Bookkeeping => 14,
            Self::AiGoalsCleanup => 15,
            Self::AiGoalsSelect => 16,
            Self::AiGoalsRunning => 17,
            Self::AiGoalsCanUse => 18,
            Self::AiAvoidSearch => 19,
            Self::AiAvoidRandomPosition => 20,
            Self::AiAvoidPath => 21,
            Self::MoveEntityCollisions => 22,
            Self::MoveWorldCollisions => 23,
            Self::MoveResolve => 24,
            Self::MoveStepUp => 25,
            Self::MovePosition => 26,
            Self::MoveSupport => 27,
            Self::MoveFall => 28,
            Self::MoveEffects => 29,
            Self::BlockEffectsSweep => 30,
            Self::BlockEffectsStateRead => 31,
            Self::BlockEffectsFinish => 32,
        }
    }
}

const PHASE_COUNT: usize = MobTickPhase::ALL.len();

thread_local! {
    static PHASE_BATCH: RefCell<[BatchAccum; PHASE_COUNT]> =
        const { RefCell::new([BatchAccum::ZERO; PHASE_COUNT]) };
    static PHASES_ENABLED: Cell<bool> = const { Cell::new(false) };
    static GOAL_START_BATCH: RefCell<FxHashMap<&'static str, BatchAccum>> =
        RefCell::new(FxHashMap::default());
}

/// Scope guard that turns phase timing on for one entity-tick loop.
pub(crate) struct MobTickPhases {
    previous: bool,
}

impl MobTickPhases {
    /// Enables phase timing until the returned guard is dropped.
    #[must_use]
    pub(crate) fn enable(enabled: bool) -> Self {
        let previous = PHASES_ENABLED.with(|flag| flag.replace(enabled));
        Self { previous }
    }
}

impl Drop for MobTickPhases {
    fn drop(&mut self) {
        PHASES_ENABLED.with(|flag| flag.set(self.previous));
    }
}

/// Returns whether nested mob-tick phases are currently being recorded.
#[inline]
pub(crate) fn mob_tick_phases_enabled() -> bool {
    PHASES_ENABLED.with(Cell::get)
}

/// Starts timing `phase`, or returns an inert guard when phase timing is off.
///
/// The disabled path must stay free of `Instant::now()`: these guards sit inside the
/// entity movement and goal loops, which run hundreds of times per tick, and a
/// clock read on every one of them was itself a measurable cost. `Instant` cannot be
/// const-constructed, so the inert guard stores no start time at all.
#[inline]
pub(crate) fn phase_span(phase: MobTickPhase) -> MobTickSpan {
    if PHASES_ENABLED.with(Cell::get) {
        MobTickSpan::running(phase)
    } else {
        MobTickSpan {
            phase: None,
            start: None,
        }
    }
}

/// Records one goal start predicate in a per-thread profiling batch.
pub(crate) fn record_goal_start(name: &'static str, elapsed: Duration) {
    GOAL_START_BATCH.with_borrow_mut(|batch| {
        batch.entry(name).or_insert(BatchAccum::ZERO).add(elapsed);
    });
}

/// Guard that records one phase duration on drop.
pub(crate) struct MobTickSpan {
    phase: Option<MobTickPhase>,
    /// Start timestamp, present only while this guard is actually timing.
    start: Option<Instant>,
}

impl MobTickSpan {
    #[inline]
    fn running(phase: MobTickPhase) -> Self {
        Self {
            phase: Some(phase),
            start: Some(Instant::now()),
        }
    }
}

impl Drop for MobTickSpan {
    fn drop(&mut self) {
        let (Some(phase), Some(start)) = (self.phase, self.start) else {
            return;
        };
        let index = phase.index();
        let elapsed = start.elapsed();
        PHASE_BATCH.with_borrow_mut(|batch| batch[index].add(elapsed));
    }
}

/// Snapshot of the phases and goal predicates recorded on this thread.
///
/// Taken on the thread that ticked the entities, so a pool worker never has to
/// share a batch or take the profiler lock.
#[derive(Default)]
pub(crate) struct MobTickPhaseSample {
    phases: Vec<(&'static str, BatchAccum)>,
    goal_starts: Vec<(&'static str, BatchAccum)>,
}

impl MobTickPhaseSample {
    pub(crate) const fn is_empty(&self) -> bool {
        self.phases.is_empty() && self.goal_starts.is_empty()
    }
}

/// Moves this thread's recorded phases and goal predicates into a sample.
pub(crate) fn take_phases() -> MobTickPhaseSample {
    let mut sample = MobTickPhaseSample::default();
    PHASE_BATCH.with_borrow_mut(|batch| {
        for phase in MobTickPhase::ALL {
            let accum = &mut batch[phase.index()];
            if accum.calls == 0 {
                continue;
            }
            sample.phases.push((phase.name(), *accum));
            *accum = BatchAccum::ZERO;
        }
    });
    GOAL_START_BATCH.with_borrow_mut(|batch| {
        if batch.is_empty() {
            return;
        }
        sample.goal_starts.extend(batch.drain());
    });
    sample
}

/// Drains the thread-local phase batch into the profiler under one lock.
pub(crate) fn flush_mob_tick_phases(profiler: &MsptProfiler, scope: &Arc<str>) {
    let sample = take_phases();
    flush_sample(profiler, scope, &sample);
}

/// Records a sample collected by [`take_phases`].
pub(crate) fn flush_sample(
    profiler: &MsptProfiler,
    scope: &Arc<str>,
    sample: &MobTickPhaseSample,
) {
    let mut map: FxHashMap<&'static str, BatchAccum> =
        FxHashMap::with_capacity_and_hasher(PHASE_COUNT, FxBuildHasher);
    for (name, accum) in &sample.phases {
        map.insert(name, *accum);
    }
    if !map.is_empty() {
        profiler.record_batch(
            MsptCategory::Entity,
            scope,
            "",
            "steel-core/src/entity/mob_tick_profiler.rs (MobTickSpan)",
            "Optimize the phase with the largest share of mob tick time.",
            &map,
        );
    }
    if sample.goal_starts.is_empty() {
        return;
    }
    let goal_starts: FxHashMap<&'static str, BatchAccum> =
        sample.goal_starts.iter().copied().collect();
    profiler.record_batch(
        MsptCategory::Entity,
        scope,
        "goal.can_use:",
        "steel-core/src/entity/ai/goal/selector.rs (Goal::can_use)",
        "Compare goal predicates before optimizing or changing their intervals.",
        &goal_starts,
    );
}
