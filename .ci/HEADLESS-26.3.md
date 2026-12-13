# Exhaustive Minecraft 26.3 headless parity harness

This harness runs **two real server processes with zero connected Minecraft
players**: the verified official 26.3 server and Steel built with pinned nightly
`2026-10-14`. It does not treat static JSON equality, unit tests, a UI walkthrough,
or an older run as runtime parity.

## Data pins and independent cross-check

- `misode/mcmeta` commit `538b2b167248c648b2198f2c0d56eced10dfc0cf` supplies all
  datapack recipes, advancements, loot tables and item tags.
- The independent `26.3-summary` commit
  `d96c75fec200c4580dd75e033a76341521165461` must agree on all **1,286** block
  property domains, **35,723** block states, and **1,658** default item component
  maps. The expected state SHA-256 is
  `bcbe7e1fa0a125576c8d54f11a6122d8ee008bdfda47b91f487b44438995470d`.
- Recipe, loot and advancement schemas and references are strictly walked.
  Unknown fields/types abort generation rather than silently reducing coverage.

## Executed evidence

The runner generates a pack-format `121.0` function pack and uses authenticated
RCON plus TCP status. It verifies:

- direct and nested `function`/`execute store` primitives plus recursive
  command-storage compound merge and whole-list replacement;
- every block state with strict placement, a positive `execute if block`, an
  actually different negative control, and both predicates again after restart;
- all 1,657 nonempty default items, 50 non-default typed component fixtures,
  69 explicit-default component normalizations, 46 potions and 43 enchanted-book
  variants through real block-entity NBT and disk reload;
- all 161 entity definitions: summon acceptance/rejection and type predicates,
  bounded ticks, disk persistence for all 157 `can_serialize` definitions, and
  absence after restart for summonable non-serializable definitions;
- all 67 biomes, 59 gamerules and 40 effects, including applicable restart checks;
- all 1,447 loot tables in the explicit command/empty context, with acceptance
  compared to Vanilla and random roll emptiness retained only as an observation;
- 1,265 crafting recipes through a redstone-triggered Crafter (output and full
  remaining inventory), all 116 cooking recipes (including 9 Campfire cases with
  dropped-result checks), and all 279 brewing mixes.

Gameplay time is frozen. Each timed case uses a bounded `tick step N` at a high
wall-clock tick rate and waits until `time query gametime` proves that exactly
N gameplay ticks elapsed; there are no wall-clock guesses that a recipe has
finished. SNBT comparison preserves NBT
numeric and array kinds, so an `IntArray` becoming an `Int` is a failure.
Vanilla fixture/lifecycle failures are reported as `ORACLE_ERROR`, never as a
Steel pass.

## Honest boundaries

This is exhaustive for the emitted **headless cases**, not a claim that every
possible player interaction is proven. Rendering, sounds, input packets,
player-only menus, Stonecutter/Smithing click flows and online-client behavior
remain client/protocol evidence. Three network-only components need Rust codec
tests rather than invented disk roundtrips. `map_extending` needs a pre-existing
player-created `MapItemSavedData` with scale below 4 and stays a separate world
fixture/client scenario. The Russian client checklist must not be reduced until
the corresponding real run artifact is green and its boundary is recorded.

## Run

The normal entry point is **Exhaustive 26.3 Headless Parity** in GitHub Actions.
It uploads the manifest, Vanilla oracle observations, Steel observations,
comparison JSON, Markdown anomaly summary, command transcripts and both boot and
restart logs.

A nonzero `smoke_subset` workflow input is only a runner diagnostic. Its manifest
hash is explicitly `SMOKE-SUBSET-NOT-EXHAUSTIVE`; it cannot be used as exhaustive
evidence.

Local invocation (requires Temurin/OpenJDK `25.0.5.1+2`, an official
`server.jar`, and `target/evidence/steel`):

```sh
python3 .ci/test_headless_inventory.py
python3 .ci/headless_manifest.py \
  --datapack /path/to/mcmeta/data/minecraft \
  --summary /path/to/26.3-summary \
  --output /tmp/headless26/manifest.json
cargo build -p steel --profile evidence
python3 .ci/headless_runtime.py \
  --manifest /tmp/headless26/manifest.json \
  --pack /tmp/headless26/generated-pack \
  --binary target/evidence/steel --vanilla-jar /path/to/server.jar \
  --workdir /tmp/headless-worlds --output /tmp/headless-evidence
```
