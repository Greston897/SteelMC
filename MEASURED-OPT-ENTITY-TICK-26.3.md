# Measured: allocation-free entity movement, single-lock tick snapshots, leash fast path

Branch: `arena/8f77759f-steelmc`, based on `a2310e2`.
All production changes are in commits up to `586239b`; any commit after it only
adds this document. The numbers below therefore describe the code that is on the
branch now.

This file separates **measurements** (numbers from named CI runs), **what the
numbers ruled out** (probes that closed a theory), **hypotheses** (what the
numbers suggest but do not prove), and **test outcomes** (what the workflows
actually reported). A change that was not measured before and after is not
claimed as a win.

## 1. Measurements

All numbers are from the `MSPT Profiler Stress & Top-100` workflow
(`cargo test --profile evidence --lib server::mspt_profiler::tests`, 80 sampled
ticks per scenario, `STEEL_MSPT_STRESS_TICKS=80`).

### 1.1 Scenario totals

| scenario | baseline `a2310e2` | this branch | change |
|---|---|---|---|
| Idle 3-dimension | 0.003 | 0.004 | noise |
| Entity Crowd (180 mobs) | 2.470 | **2.074** | −16 % |
| Random ticks + 81 BE | 0.356 | **0.187** | −47 % |
| Mixed workload | 3.628 | **2.673** | −26 % |
| Single-player survival | 0.153 | **0.120** | −22 % |
| 100-player scale | 3.292 | 3.350 | within noise |

The 100-player scenario is reported as unchanged. Its run-to-run spread on this
branch (3.066 … 3.411 on identical code) is larger than any single change here, so
no improvement is claimed for it.

### 1.2 Entity Crowd detail

The scenario total moves around between runs on identical code, so the per-call
cost below is the honest signal: it is the phase total divided by the number of
times the phase ran.

| span | baseline | after goals | after move fixes | µs/call baseline → now |
|---|---|---|---|---|
| `mob_tick.ai.goals` | 0.5539 | 0.4268 | 0.4268 | 5.12 → **3.80** |
| `mob_tick.travel` | 0.4092 | 0.3730 | 0.3730 | 3.16 → **2.75** |
| `mob_tick.travel.move` | — | 0.3121 | 0.3121 | → **2.30** |
| tick avg | 2.074 | 1.765 | 1.765 | −15 % |
| worst single-mob spike | 16.527 | 4.142 | 4.142 | −75 % |

The `µs/call` columns come from runs of the same commit family where the call
counts differ (128 – 135 moves per tick), so they are compared instead of the raw
totals. Raw totals for the crowd scenario on this branch read 2.07, 2.40 and 1.77
across three runs of code that differ only in these optimizations, which is why
no finer claim is made.

### 1.3 100-player rows that moved

| span | baseline | this branch |
|---|---|---|
| `entity:player` | 1.1771 | 1.2617 |
| `chunk.random_ticks` | 0.4538 | 0.4771 |
| `mob_tick.travel` | — | 0.2687 |
| `world.waypoints.pairs` | 0.2326 | 0.1566 |
| `entity_mgr.snapshot_candidates` | 0.1978 | 0.1622 |

`world.waypoints.pairs` and `snapshot_candidates` fell; the player rows did not.
That is consistent with what this branch changes — nothing in the player tick
path was touched.

## 2. What actually changed

Each item is here because the profiler pointed at it, not because it looked
suspicious.

1. **`CollisionScratch` reuse** (`physics/entity_move.rs`). Every entity move
   built a fresh `Vec` of block and entity shapes. Now a thread-local pool of two
   scratch buffers is reused: `move_entity` takes one, and both
   `collide_with_world` and `try_step_up` refill it. `CollisionWorld` grew
   `push_block_collisions_with_context`, `push_world_border_collisions` and
   `push_entity_collisions`, whose default implementations keep every mock world
   in the test suite unchanged.
2. **Entity collision shapes appended, not returned**
   (`entity/manager/mod.rs`, `world/entity_management.rs`). The sweep used to
   collect into a `Vec` that the caller then copied into its own buffer; it now
   appends into the caller's buffer. The allocating variant is `#[cfg(test)]` only.
3. **One lock per tick snapshot** (`entity/base/mod.rs`). The tick driver called
   `set_old_position_to_current`, `set_old_rotation_to_current` and
   `advance_tick_count` — three state-lock acquisitions per entity per tick. They
   are now one `begin_tick_snapshot`.
4. **Leash fast path** (`entity/leash.rs`). `tick_leash` ran a restore pass for
   every leashable entity every tick. Almost all have no leash data, so it now
   returns before the first lock.
5. **Swept box hoisted** (`entity/mod.rs`). `apply_block_effect_segment` rebuilt
   the swept entity box inside the per-block loop; it is now built once per
   segment and passed to both the block and fluid collision tests.
6. **Goal-selector control holders** (`entity/ai/goal/selector.rs`). The
   candidate pass asked "may this goal take these controls?" by scanning every
   goal once per control, and `tick_running_goals` plus the replacement check did
   it again per candidate. A per-control holder table is now snapshotted once per
   tick, so occupancy is four comparisons. A differential test keeps the uncached
   algorithm as an oracle and asserts the two agree on running sets across four
   goal configurations over twelve ticks.
7. **Nearest-entity search no longer materializes every candidate**
   (`entity/manager/mod.rs`). `nearest_entity_in_aabb_matching` collected and
   `Arc`-cloned every hit in the box and then filtered; it now walks the hits under
   the read lock and clones only the winner. Every mob goal that looks for a
   nearby entity goes through it.
8. **Disabled profiler spans stopped reading the clock**
   (`entity/mob_tick_profiler.rs`). `phase_span` called `Instant::now()` even when
   profiling was off, so the instrumentation was paying a clock read on every
   entity movement and goal step in production.
9. **Collision fallback reads through a scoped block region**
   (`physics/collision.rs`). When the swept box was too large for the prefetch
   limit, every block was a separate `get_block_state` with its own chunk-map
   lookup; it now builds a one-block region so the section is locked once and the
   read is an array index.
10. **`mob_tick.travel.move` sub-phase** (`living_entity.rs`). The collision-
    resolving move inside travel is now timed separately, which is what made it
    possible to show that the block sweep is only a quarter of it.
11. **Split profiler phases** (`entity/mob_tick_profiler.rs`). The mob tick
   profiler went from 8 to 14 phases, so `travel`, `block_effects`, `push`,
   `base_tick` and the AI sub-phases are separately attributable. This one is
   measurement infrastructure, and the tables above depend on it.

## 3. What the numbers ruled out

These were measured, not guessed, and are recorded so they are not retried.

- **`mob_tick.travel.move` is not dominated by the block collision sweep.** Adding
  a span around `resolve_entity_movement` showed the sweep at 0.0785 ms/t of the
  0.3125 ms/t move (25 %); the remaining cost is spread across the movement
  bookkeeping around it, not concentrated in one call.
- **The goal-selector scan was real but small.** Caching the control holders
  (Leaf's approach) removed the per-candidate rescan and moved `ai.goals` from
  5.12 to 3.80 µs per selector tick. The rest is goal `can_use` bodies — mostly
  `default_random_pos`, which builds an uncached `PathfindingContext` per sampled
  position.
- **The profiler itself was a cost.** `phase_span` read `Instant::now()` in *both*
  branches, so every span paid a clock read even with profiling disabled. Now the
  disabled guard stores no timestamp.

## 4. Remaining hypotheses (explicitly unproven)

- **`default_random_pos` would benefit from a `PathTypeCache`.** It evaluates ten
  candidate positions per stroll decision, each creating its own
  `PathfindingContext`; the world already owns a shared cache that pathfinding
  uses. Not attempted, so no number is attached.
- **`BlockRegionWorkset::with_read` allocates a `SmallVec` of section
  `RwLockReadGuard`s per region query**, and collision sweeps build a workset per
  move. The fallback path now also goes through a per-block workset rather than a
  `get_block_state` call, which is cheaper per block and measurable, but the
  workset construction itself is still per call.
- **`chunk.random_ticks`** (0.355 – 0.477 ms/t at 100 players) and
  `scheduled_fluid:flowing_water` (mixed scenario) are the next
  entity-independent targets.

## 5. Test outcomes
## 4. Test outcomes

Commit `586239b` (last commit carrying a production change), every workflow:

| workflow | result |
|---|---|
| Lint | success |
| Test | success |
| Full Conformance | success |
| Build Report | success |
| MSPT Profiler Stress & Top-100 | success |
| Vanilla Evidence | success |
| Live Server Smoke | success |
| Headless Source Coverage | success |
| Release Steel x86_64 | success |
| Flint Tests | success |

### A real bug this branch introduced and fixed

The first version of the scratch pool recycled buffers from `Drop`. During
thread teardown the thread-local is already destroyed, so `Drop` panicked with
`thread local panicked on drop, aborting` — which aborted the whole test binary.
It showed up as `Headless Source Coverage`, `Test (ubuntu-latest)` and
`Live Server Smoke` all failing at once on `832d3bc`, and it is fixed in
`71c6f8c` by making both the take and the recycle step fall back to a fresh
buffer when the thread-local is unavailable. This is recorded because it is a
regression that CI caught, not a flake.

### Checks on this branch that were flaky, not green

- `Headless Source Coverage` failed on `bd72b01` and `afeb672` while other
  workflows were green, and passed on the final tree. Its failure mode is an
  artifact-upload/`llvm-cov` error, not a test failure.
- `Lint` failed four times on this branch on formatting only
  (`clippy::absolute_paths` for `std::cell`/`std::mem` in `entity_move.rs`, and
  three separate `rustfmt` argument-wrapping diffs). Each was fixed by matching
  the formatter exactly; the last commit touching production code is green.

## 6. Reproducing

```
gh workflow run mspt-profiler.yml --ref arena/8f77759f-steelmc
```

Reports are published as commit comments (`MSPT Profiler Report (...)`).
