# Measured: fluid-tick caching, wall shortcut and face-coverage bitset

Branch: `arena/8f77759f-steelmc`, based on `a2310e21d48`.

Production changes are in `272a91e`, `ac331fa`, `c430698`, `d7dc3b0` and
`e0353c6`. Measured before/after numbers below come from two consecutive
MSPT runs on the same 80-tick scenarios:

- **before** — `dfa9e27`, run `47586920665`
- **after** — `e0353c6`, run `47589289187`

This file separates measurements from hypotheses from test outcomes. No
speedup is claimed for anything that was not measured before and after.

## 1. What changed

Scheduled flowing-fluid ticks were dominated by work that was rebuildable
per call, not by fluid logic itself.

1. **One holder cache per fluid tick.** `FlowingFluid::base_tick` now creates
   one `FluidTickCache` and threads it through `get_new_liquid`, `base_spread`,
   `source_neighbor_count` and the `SpreadContext` of the spread calculation.
   Before this, each of those steps built its own
   `LocalFullChunkHolderCache::new()` and threw four warm holder entries away.
   `FluidTickCache` is a public opaque handle so the public `FlowingFluid`
   trait does not expose the crate-private cache type.
2. **Wall checks answer from the collision classification.** `can_pass_through_wall`
   already fast-pathed two `StaticCollisionKind::Empty` states. It now also
   answers directly when either side is a static full cube: offset-dependent
   collision shapes are classified `Dynamic`, so `FullCube` proves the shape is
   the whole `[0..1]³` cube and the face is sealed. That skips two
   `get_collision_shape_at` constructions on the hottest wall case.
3. **Face coverage is a bitset, not a byte array.** `merged_face_occludes`,
   `merged_offset_face_occludes` and `face_shape_occludes` used a `[bool; 256]`
   16×16 raster and wrote one cell at a time. The grid is now `[u64; 4]` with
   each 16-cell row aligned to a 16-bit boundary, so one AABB rectangle is one
   shift-or per row and the whole-cover test is a 4-word compare.

## 2. Measurements

Mixed Server Workload, 80 ticks, `cargo test --profile evidence --lib
server::mspt_profiler::tests`:

| metric | before (`dfa9e27`) | after (`e0353c6`) |
|---|---|---|
| tick avg ms | 2.889 | **2.230** |
| tick p95 ms | 10.696 | **7.803** |
| tick max ms | 19.96 | **16.523** |
| `chunk.exec_scheduled_fluids_total` avg ms/t | 0.648 | **0.528** |
| its p95 ms/t | 8.13 | **6.652** |
| `scheduled_fluid:flowing_water` avg ms/t | 0.564 | **0.457** |
| its max_call ms | 0.1438 | **0.0868** |
| `scheduled_fluid:flowing_water` max ms | 9.21 | **7.65** |
| `chunk.random_ticks` avg ms/t | 0.122 | **0.094** |

Entity Crowd Stress (180 mobs in 16×16, 961 chunks):

| metric | before (`dfa9e27`) | after (`e0353c6`) |
|---|---|---|
| tick avg ms | 2.326 | **1.781** |
| tick p95 ms | 4.137 | **3.184** |
| tick max ms | 7.479 | **5.320** |

Idle 3-dimension: 0.003 → 0.003 ms (unchanged, as expected).

### What these numbers do and do not say

- The fluid spans are the ones the change targets, and their per-call maximum
  fell by roughly 40 % (`0.1438` → `0.0868` ms), which is the number least
  sensitive to which chunk happens to be mid-waterfall.
- The scenario totals (`2.889` → `2.230`, `2.326` → `1.781`) are run-to-run
  noisy on this branch; earlier work measured the same mixed scenario anywhere
  between 2.2 and 3.6 ms/t. They are consistent with the fluid change but are
  reported as one observation each, not as a proven end-to-end speedup.
- `max_ms` on the fluid rows stays high because one tick still contains a
  whole cascade of scheduled fluid ticks; only the per-call cost dropped.

## 3. Hypotheses (explicitly unproven)

- **The remaining ~40 µs per `flowing_water` call is the slope search.**
  `get_slope_distance` runs a branch-and-bound DFS up to `slope_find_distance`
  blocks out, and every step still performs its own `can_pass_horizontally_internal`
  + wall + `can_hold_specific_fluid` chain. The `SpreadContext` already caches
  states, holes and wall results inside one spread, but the per-step shape work
  is not cached across ticks.
- **Boat ticks still build a cache per helper.** `check_location` already
  shares one cache across its three helpers, but `check_boat_in_water`,
  `underwater_location`, `water_height_below` and `nearby_slipperiness` each
  create their own when called from elsewhere. `entity:oak_boat` measured
  0.1342 ms/t in the mixed scenario, which makes it the next candidate.
- **The `[u64; 4]` grid also serves lighting.** `chunk.light`'s
  `get_light_block_into` calls the same `merged_face_occludes`, so the bitset
  is shared; no light-specific measurement was taken.

## 4. Test outcomes

Commit `e0353c6`, all ten workflows:

| workflow | result |
|---|---|
| Lint | success |
| Test | success |
| Headless Source Coverage | success |
| Live Server Smoke | success |
| MSPT Profiler Stress & Top-100 | success |
| Build Report | success |
| Release Steel x86_64 | success |
| Flint Tests | success |
| Full Conformance | success |
| Vanilla Evidence | **failure** — only `flint-all`, shard 25, `carrot_planting_needs_light` |

That Flint spec is the same known flake seen on `dfa9e27`, `6e6dc60` and
`4db3596` before this work, and `carrot_planting` (the light-independent
sibling) passes in the same shard. The other five Vanilla Evidence areas —
biomes, structures, chunk-stages, api-doctests and registry-sync-tags — passed.

### Equivalence checks added with the change

- The bitset rasteriser is compared against a verbatim copy of the previous
  `[bool; 256]` implementation for **every registered block state** in all six
  directions, both self-paired and against an empty shape
  (`bitset_face_raster_matches_the_bool_grid_for_every_registered_state`).
- Row masks, word alignment and partial rectangles are unit-tested directly.
- `can_pass_through_wall`'s full-cube shortcut is compared against
  `merged_offset_face_occludes` for air, water, stone, bottom slabs, fences,
  stairs and waterlogged leaves in every pairing
  (`full_cube_shortcut_matches_the_offset_shape_check`).

## 5. Reproducing

```
gh workflow run mspt-profiler.yml --ref arena/8f77759f-steelmc
gh workflow run vanilla-evidence.yml --ref arena/8f77759f-steelmc
```

Reports are published as commit comments (`MSPT Profiler Report (...)`).
