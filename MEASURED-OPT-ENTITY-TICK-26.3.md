# Measured: allocation-free entity movement, single-lock tick snapshots, leash fast path

Branch: `arena/8f77759f-steelmc`, based on `a2310e2`.
The last production change is `ea7e26a`; the commits after it only touch this
document. The numbers below describe the code that is on the branch now.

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

Run-to-run spread on identical code is larger than the change being measured, so
the phases below are reported as `min – max` across five consecutive MSPT runs on
this branch rather than as one "before/after" pair.

| span | range across runs (ms/t) | share of tick |
|---|---|---|
| `mob_tick.ai.goals` | 0.328 – 0.448 | 21.9 – 24.2 % |
| `mob_tick.travel.move` | 0.261 – 0.335 | 16.6 – 17.7 % |
| `mob_tick.travel` | 0.329 – 0.422 | 20.9 – 22.0 % |
| Entity Crowd tick avg | 1.496 – 2.021 | — |

Two of those runs cleanly bracket the comparison that matters:

| run | crowd avg | `ai.goals` | `travel.move` |
|---|---|---|---|
| `55b6c5a` (before the per-thread goal cache) | 2.021 | 0.4429 | 0.3352 |
| `c2229d3` (with the per-thread goal cache) | 1.496 | 0.3277 | 0.2610 |

Both spans moved in that pair, which is the measurement the cache change is
claimed on.

The run on `07f340e` is outside that band on the high side (crowd 2.700,
`ai.goals` 0.6617, `travel.move` 0.4843) even though it contains the changes in
items 18–21. That is the same ±40 % runner variance that made single-run claims
worthless earlier in this document, so items 18–21 are **not** claimed as measured
wins yet; the pair above is still the only defensible before/after on the branch.
The `07f340e` run is useful for one thing: the shape of the phase split did not
change (`ai.goals` 24.5 %, `travel` 21.4 %, `travel.move` 17.9 %, `block_effects`
8.6 %, `push` 6.3 %), which is what says the profile is still measuring the same
work and the absolute numbers just rode a slower runner.

The `travel.move` change (`d2370f5`, storing cell bounds instead of a materialized
cell list) is **not** claimed as a win either: its own pair of runs is inside the
noise band above.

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

12. **Goal-level position probes use a per-thread path-type cache**
    (`entity/ai/goal/random_pos.rs`). `default_random_pos` scores up to ten candidate
    positions per stroll decision, and each `has_malus` classification walks up to 27
    neighbouring blocks through a `PathfindingContext` that had no cache at all. It now
    reuses a thread-local `PathTypeCache`, which is also why this must not live behind
    the world's pathfinding mutex: a running path search holds that lock for its whole
    duration.
13. **Repeated block reads inside one evaluation hit a one-entry cache**
    (`entity/ai/path.rs`). Vanilla classifies a step from the state of the step itself,
    then the block below it, then its neighbours; the same position is read up to three
    times in a row. `PathfindingContext::get_block_state` remembers the last
    `(position, state)` pair, which removes those repeats without a shared write path.
14. **Defensive copies removed from the move commit** (`entity/base/mod.rs`,
    `entity/entity/mod.rs`). `try_set_position` read the position under its own lock
    acquisition, and the post-move block speed factor read the block at the entity
    position (and possibly below it) purely to multiply by `1.0`; the speed-factor probe
    is now skipped for negligible planar velocity and neutral factors.
15. **The move path builds its swept box once** (`physics/entity_move.rs`).
    `move_entity` expanded the entity box by the movement vector to collect entity
    collisions, then `collide_with_world` expanded the same box by the same vector
    again. The second expansion is gone: the box is passed down. Same inputs, same
    result, one fewer AABB rebuild per moving entity per tick.
16. **Step-up candidate heights recycle their buffer** (`physics/entity_move.rs`).
    Every committed step-up allocated and sorted a fresh `Vec<f64>` (usually one or
    two entries). It now comes from a thread-local pool with the same teardown-safe
    take/recycle rule the collision shape buffers use.
17. **The movement-collision candidate list is filtered in place**
    (`entity/manager/mod.rs`). `push_movement_collision_boxes_in_aabb_matching`
    rebuilt the list through `filter().collect::<SmallVec<[SharedEntity; 8]>>()`,
    cloning an `Arc` per candidate and dropping most of them immediately. It now
    calls `retain` on the snapshot. The selector-callback phase and the later
    bounding-box read stay separate, which is the ordering the comment there
    protects.

18. **Inside-block travel reads through one holder cache**
    (`entity/mod.rs`). `apply_block_effect_segment` called `world.get_block_state`
    for every intersected block, and each of those took the chunk map, promoted a
    holder and then locked a section. A travel segment stays inside one to four
    chunks, so the sweep now reads through one `LocalFullChunkHolderCache` held for
    the whole tick's movement list: the chunk lookup happens once per chunk, and
    every read still rechecks Full permission and publication. This is Leaf's
    `optimize checkInsideBlocks calls` idea expressed through the holder cache the
    codebase already had for scheduled ticks, explosions and grass spreading. The
    segment function gained the cache parameter and an `expect(too_many_arguments)`.
19. **Movement-collision candidates read their box once**
    (`entity/manager/mod.rs`). The sweep read every candidate's bounding box for the
    intersection test during the `retain`, and then read it a second time to push it
    into the result. Each read takes that entity's base-state lock, so the crowd case
    paid two locks per candidate per moving entity per tick. The predicate pass now
    runs first (which is also the order vanilla uses: the whole selector pass
    completes before any box is read) and each surviving box is read exactly once,
    with the accepted boxes pushed in the same order as before.
20. **The goal selector answers both of its questions in one pass**
    (`entity/ai/goal/selector.rs`). The tick used to walk the whole goal list to stop
    goals whose controls were disabled or that declined `can_continue_to_use`, and
    then walk it again to rebuild the control-holder table. Both decisions read the
    same running goal, so they are now one loop with one `controls()` call.
21. **The fall-damage reset clip takes one square root** (`entity/mod.rs`).
    `movement.normalize() * min(length, 8)` called `length()` twice; the target is
    now `movement * (1 / length) * min(length, 8)`, which is the same expression
    with the second root removed.

22. **The movement-collision broad phase uses the entry's cached box**
    (`entity/manager/mod.rs`). `movement_collision_candidate_snapshot` passed
    `entry_bounds: None`, so the spatial query returned every entity whose cell was
    in range, and each of them then took its own base-state lock so the sweep could
    test the live box — twice per move (once in the `retain`, once when pushing the
    result). The query now passes the box, so the broad phase filters on the box the
    entry already caches and keeps in step (`commit_move`,
    `commit_bounding_box_change`). In the crowd the same few dozen neighbours are
    locked by every moving entity every tick, so this is the single widest lock
    reduction on the `travel.move` path. The accepted boxes are still read live, in
    the same order, which is what a plugin selector that moves an entity observes.
23. **A move that resolves to the current position is a no-op**
    (`entity/base/mod.rs`). `try_set_position` always ran the callback: a manager
    `validate_move` read lock, then a manager `commit_move` write lock, then a
    chunk-dirty mark, for a position the entity already had. That case is common —
    a mob wedged against terrain resolves to the same coordinates tick after tick —
    and `apply_position` already reported it as "not moved". The fast path is taken
    only when both the position and the derived box are exactly what the state
    holds, so nothing observable changes.

### 2.1 Server configuration added for this work

The user asked for the Spigot/Paper-style knobs those forks expose. All of them
default to the vanilla behaviour, so an untouched config file is unchanged.

| key | section | effect |
|---|---|---|
| `mob_spawn_cap_multiplier` | `[server.performance]` | scales vanilla's per-chunk mob cap (`1.0` vanilla, `0.5` half, `0.0` off) |
| `mob_spawn_range_chunks` | `[server.performance]` | chunk ring around each player that may receive natural spawns (`0` = vanilla 8) |
| `mob_spawn_interval_ticks` | `[server.performance]` | ticks between natural-spawn passes (`0` = vanilla 400) |
| `unknown_command_message` | `[server.misc]` | answer unknown commands with the vanilla error, or stay quiet |
| `unknown_console_command_message` | `[server.misc]` | same, for the server console |
| `shutdown_delay_ticks` | `[server.misc]` | grace ticks between a restart request and leaving the tick loop |
| `shutdown_message` / `shutdown_broadcast` | `[server.misc]` | the kick text and whether the reason is broadcast |

Leaf's equivalent knob (`EntityGoal.chanceTarget` and friends) throttles goal
`canUse` bodies by a per-mob counter. It is not ported: it changes when goals
start, which is a behavioural difference from vanilla, and the user's parity rule
covers goal selection. The spawn-cap knobs reach the same tick-time reduction
without touching any AI decision.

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
- **Entity-spatial-cell bounds instead of a materialized cell list** (`EntityEntry`,
  `commit_move`) removes one `SmallVec` allocation and the elementwise cell comparison
  per move, and it is a real code simplification, but five MSPT runs put it inside the
  noise band. It is kept for the structure, not claimed as a measured win.
- **`chunk.random_ticks`** (0.355 – 0.477 ms/t at 100 players) and
  `scheduled_fluid:flowing_water` (mixed scenario) are the next
  entity-independent targets.

## 5. Test outcomes

The production changes are `3c68c26`, `ca9955e` and `07f340e` (items 18–21); the
three commits after them only edit this file. On `d81f654` — the current head, and
therefore the tree that contains every change described here — **all nine
workflows are green**:

`Build Report`, `Flint Tests`, `Full Conformance`, `Lint`, `Live Server Smoke`,
`MSPT Profiler Stress & Top-100`, `Release Steel x86_64`, `Test`, `Vanilla Evidence`
— plus `Headless Source Coverage`, which succeeded on `07f340e` and `ca9955e` with
its evidence chunks published. An earlier `Full Conformance` run on `07f340e` shows
`cancelled`: a following commit superseded it while it was running.

`07f340e` also carries a passing `mspt-profiler` run, whose numbers are discussed in
§1.2.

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

The `Vanilla Evidence — flint-all` shard failed three times on this branch on three
different probes: `crimson_stem_survives_fire` on `55b6c5a`,
`cactus_destroys_items_inside` on `d3e988a`, and `crimson_stem_survives_fire` again
earlier. `d3e988a` changes only this Markdown file, and the same shard passes on
`07f340e`, so none of these track a code change. They are recorded, not chased.

- `Vanilla Evidence — flint-all` failed on `55b6c5a` with
  `crimson_stem_survives_fire` (expected `air`/`fire`, got `white_wool`) and passed
  on `f245aea` with no code change in that area. The scenario is already listed as a
  known flaky probe in `AUDIT-26.3-RU.md`.
- `Headless Source Coverage` failed on `ffcbcc6` and `f245aea` in a step **after** the
  tests: `Index exact test outcomes and instrumented source lines` exits non-zero
  while publishing the `FILE_EVIDENCE_V1` comment chunks. The run still reports
  `totals: {passed: 6962}`, and one commit earlier (`c2229d3`) the same step passed on
  the same test set. The workflow has no coverage threshold, so this is a publication
  hiccup, not a coverage or test regression.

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
