# SteelMC Manual Verification Checklist

Use this checklist on a live Minecraft 26.3 client connected to SteelMC to verify every gameplay, boss, status-effect, gamerule, and performance fix.

## 1. Ender Dragon, End Crystals & Boss Bars

- [ ] **Enter The End (`minecraft:the_end`)**:
  - Dragon spawns over the main island (`Y = 128`), promptly descends into combat altitude (`Y = 64..112`) rather than lingering at `Y = 128..138`, circles obsidian pillars cleanly, and descends to perch on the exit podium without getting stuck in bedrock (`podium_location` queries the live chunk `(0, 0)` heightmap).
  - **Arena containment / no runaway flight**: fly or bridge > 96 blocks away from `(0, 0)` (including onto the `(100, 49, 0)` obsidian spawn platform or high into the sky) -> dragon aborts `StrafePlayer`/`ChargingPlayer` and returns to `HoldingPattern` over the main island; never flies past the `-8..=8` loaded arena or disappears out of tracking range.
  - **Boss bar** appears only for players within 192 blocks of `(0, 128, 0)` in The End, with boss music and world fog flags enabled.
  - **Boss bar cleanup**: leave The End through the portal, die and respawn in the Overworld, or move > 192 blocks away -> the Ender Dragon boss bar disappears immediately and never shows up in Overworld/Nether.
- [ ] **End Crystal beams & healing**:
  - Unlinked spike crystals do **not** spam beam-target metadata at the dragon every tick; only the single nearest crystal within 32 blocks heals the dragon.
  - Break the active healing crystal -> dragon takes 10.0 explosion head damage and switches from `HoldingPattern` to `StrafePlayer` (only for Survival/Adventure players within the 96-block arena; Creative/Spectator/distant players are ignored).
  - Dragon wing sweep does **not** self-damage the dragon or fling Creative/invulnerable players.
  - Crystal explosions do **not** ignite fire (`fire = false`), do **not** chain-re-explode when broken by another explosion, ignore damage from the Ender Dragon, and refresh fire beneath crystals in The End.
- [ ] **End Crystal & Creative item placement**:
  - Placing an End Crystal on Obsidian/Bedrock requires a 1×2×1 free footprint above the base block.
  - In **Creative** mode, using End Crystals, Item Frames, Glow Item Frames, Paintings, Boats/Rafts, Minecarts, Bone Meal, Eyes of Ender (on End Portal Frames), Firework Rockets (ground & Elytra), Honeycomb (waxing copper), Fire Charges, Spawn Eggs (on Spawners), Dyes (on Sheep), Name Tags, and Knowledge Books does **not** decrement the held item stack.
  - In **Survival** mode, all of the above consume 1 item as expected.

## 2. Wither & 3D Multiblock Summons

- [ ] **Wither summon (any skull last, any 3D orientation)**:
  - Build a T of 4 Soul Sand / Soul Soil (mixed allowed) and place 3 Wither Skeleton Skulls (floor or wall variants).
  - Verify placing the **left**, **center**, or **right** skull last all summon the Wither and clear all 7 blocks (4 soul blocks + 3 skulls).
  - Verify placing a solid block in either bottom corner blocks the summon.
  - Verify sideways / upside-down Wither T patterns summon the Wither.
  - Verify Peaceful difficulty blocks Wither summoning.
- [ ] **Wither spawn charge phase**:
  - Immediately after summoning, the Wither floats motionless for 220 ticks (11 seconds), heals +10 HP every 10 ticks from 100 HP up to 300 HP, displays its boss bar to tracking players, and detonates a power-7.0 explosion at countdown 0 before entering combat.
  - Leaving the Wither's tracking range or changing dimensions removes the Wither boss bar cleanly.
- [ ] **Golems in 3D orientations**:
  - Summon Snow Golem, Iron Golem, and Copper Golem upright, sideways (horizontal on floor/wall), and upside-down; verify blocks clear and Copper Golem converts its base copper block to the matching waxed/oxidized Copper Chest.

## 3. Status Effects & `/effect`

- [ ] **`/effect give ... infinite <amplifier> <hideParticles>`**:
  - Run `/effect give @s minecraft:absorption infinite 255 true` -> grants full Absorption hearts (visible on HUD), infinite duration, amplifier 255, and hidden particles.
  - Run `/effect give @s minecraft:speed infinite 10` -> movement speed increases immediately on the next tick (`refresh_dirty_attributes` runs after `tick_mob_effects`).
  - Run `/effect give @s minecraft:instant_health` and `/effect give @s minecraft:instant_health 1 2` -> uses raw ticks (default 1) instead of multiplying by 20.
  - Run `/effect clear @s` and `/effect clear @s minecraft:speed` -> prints confirmation and returns a proper error if the target has no matching effect.
- [ ] **Haste, Conduit Power & Mining Fatigue**:
  - `/effect give @s minecraft:haste 30 255` -> swing animation clamps to 1 tick (never `<= 0`).
  - `/effect give @s minecraft:conduit_power 30 0` -> speeds up swing duration alongside Haste.
  - `/effect give @s minecraft:mining_fatigue 30 10` -> mining slowdown caps at vanilla level 4 (`8.1e-4`), rather than decaying to 0.0.

## 4. GameRules, Cross-Dimension Sync & PvP

- [ ] **Cross-dimension gamerule propagation**:
  - In the Overworld, run `/gamerule keep_inventory true` -> travel to The Nether and The End, die, and confirm inventory, XP, score, and **equipped armor attributes** are all preserved immediately upon respawn.
  - Restart the server -> verify Nether and End still reflect the primary world's saved gamerules.
- [ ] **Live client gamerule sync**:
  - Toggle `/gamerule immediate_respawn true/false`, `/gamerule limited_crafting true/false`, `/gamerule reduced_debug_info true/false`, and `/gamerule advance_time true/false` while players are online in Overworld, Nether, and End (and via `/reload`) -> clients update immediately without relogging.
- [ ] **PvP & team friendly-fire**:
  - Run `/gamerule pvp false` -> direct melee, arrows, tridents, splash potions, and TNT from Player A cannot damage Player B, while Player A can still damage themselves (own arrow/TNT/ender pearl).
  - With `/gamerule pvp true` and both players on a team with `friendlyFire false`, player-vs-player damage is blocked while self-damage remains allowed.

## 5. Random Ticks & Performance

- [ ] **Random block ticks**:
  - Plant crops (wheat/beetroot) on dry and hydrated farmland and verify natural growth/farmland dehydration proceeds uniformly across all Y levels without coordinate starvation.
- [ ] **MSPT**:
  - Verify tick times stay low in The End with an active Ender Dragon fight (no per-tick crystal recount in `link_to_fight`, no per-tick beam-target metadata spam, transition-only dragon chunk-ticket ingress updates, zero-alloc `get_entities_in_aabb_matching` in dragon/wither scans, and zero-alloc `FxHashSet`-free single-player `dirty_mob_effects` dispatch).
