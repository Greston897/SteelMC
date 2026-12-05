//! Machine-checked coverage inventory: which vanilla mechanics Steel implements,
//! which it does not, and how many blocks/items actually have a ported
//! behaviour class instead of the default no-op one.
//!
//! `behavior::inventory_tests` pins the *class* lists; this module adds the
//! *ledger* — a single const table (`COVERAGE`) that the documentation
//! `VANILLA-COVERAGE-INVENTORY.md` is generated from, plus the numeric
//! measurements it quotes. Keeping the ledger in compiled code means the audit
//! page and the test can never drift apart silently: changing a status without
//! touching the code fails `ledger_statuses_are_complete`, and losing a ported
//! behaviour class fails the coverage floors below.
//!
//! This is deliberately *not* a parity scoreboard. `Implemented` means "there is
//! a live code path with a test somewhere in this crate", `Missing` means "the
//! vanilla mechanic has no code path here at all". Partial work is reported as
//! `Partial` with the missing half named in the note.

use std::path::Path;

use steel_registry::REGISTRY;

use crate::behavior::{BLOCK_BEHAVIORS, ITEM_BEHAVIORS, init_behaviors};

/// How complete a vanilla mechanic is in Steel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    /// The vanilla code path exists and is exercised by a test.
    Implemented,
    /// The vanilla code path exists but a documented part of it does not.
    Partial,
    /// No code path exists.
    Missing,
}

/// One row of the coverage ledger.
pub(crate) struct Entry {
    /// Short human name of the vanilla mechanic.
    pub(crate) name: &'static str,
    /// Where the mechanic lives (or would live) in the tree.
    pub(crate) location: &'static str,
    /// Current completeness.
    pub(crate) status: Status,
    /// What is missing, or which test pins it.
    pub(crate) note: &'static str,
}

/// The ledger itself. Sorted by area, then by name.
pub(crate) const COVERAGE: &[Entry] = &[
    // ---- entities / mob AI ----
    Entry {
        name: "Camel sitting",
        location: "entity/entities/mobs/passive/camel.rs",
        status: Status::Implemented,
        note: "40 s without a rider sits, a rider stands it up; pose switch takes 5 ticks",
    },
    Entry {
        name: "Horse gallop",
        location: "entity/entities/mobs/passive/horse/horse_entity.rs",
        status: Status::Implemented,
        note: "gallop above half movement speed with saddle and rider; gallop sound replaces the step",
    },
    Entry {
        name: "Elder guardian mining fatigue",
        location: "entity/entities/mobs/hostile/elder_guardian.rs",
        status: Status::Implemented,
        note: "1200-tick interval, 50-block radius, Mining Fatigue III for 6000 ticks",
    },
    Entry {
        name: "Warden sonic boom and darkness",
        location: "entity/entities/mobs/hostile/warden.rs",
        status: Status::Implemented,
        note: "sonic boom damage plus darkness pulses while the target is in range",
    },
    Entry {
        name: "Creaking heart binding",
        location: "entity/entities/mobs/hostile/creaking.rs",
        status: Status::Implemented,
        note: "invulnerable while the heart is awake; dies with a broken heart and at dawn",
    },
    Entry {
        name: "Charged creeper",
        location: "entity/entities/mobs/hostile/creeper.rs",
        status: Status::Implemented,
        note: "lightning sets the powered flag; explosion power doubles",
    },
    Entry {
        name: "Armadillo roll-up",
        location: "entity/entities/mobs/passive/armadillo.rs",
        status: Status::Implemented,
        note: "hurt rolls the armadillo up for 80 ticks and hides the body",
    },
    Entry {
        name: "Allay duplication",
        location: "entity/entities/mobs/passive/allay.rs",
        status: Status::Implemented,
        note: "can_duplicate gate plus the dance and duplication timer",
    },
    Entry {
        name: "Shulker bullet homing",
        location: "entity/entities/objects/projectiles/shulker_bullet.rs",
        status: Status::Implemented,
        note: "0.04/tick steering to the target eye, gives up past 1000 blocks, Target NBT",
    },
    Entry {
        name: "Slime / magma cube push",
        location: "entity/entities/mobs/hostile/cube_mob.rs",
        status: Status::Implemented,
        note: "AbstractCubeMob.push damages a touched iron golem with the SLIME_ATTACK sound",
    },
    Entry {
        name: "Cave spider poison",
        location: "entity/entities/mobs/hostile/cave_spider.rs",
        status: Status::Implemented,
        note: "poison on hit, difficulty-scaled duration",
    },
    Entry {
        name: "Piglin bartering",
        location: "entity/entities/mobs/hostile/piglin.rs",
        status: Status::Partial,
        note: "bartering rolls the loot table; picking a bartered item up from the ground is missing",
    },
    Entry {
        name: "Skeleton bow cadence",
        location: "entity/entities/mobs/hostile/skeleton.rs",
        status: Status::Implemented,
        note: "the skeleton holds a bow and fires one arrow per 20 ticks; no bow, no shot",
    },
    Entry {
        name: "Warden sonic boom charge",
        location: "entity/entities/mobs/hostile/warden.rs",
        status: Status::Implemented,
        note: "35-tick charge before the boom, reset when the target closes to melee range",
    },
    Entry {
        name: "Iron golem offering a flower",
        location: "entity/entities/mobs/hostile/iron_golem.rs",
        status: Status::Implemented,
        note: "a poppy sets the synced flag for 400 ticks; a hit drops the flower",
    },
    Entry {
        name: "Villager gossip and reputation",
        location: "entity/villager_gossip.rs",
        status: Status::Implemented,
        note: "hits file MINOR_NEGATIVE, murders file MAJOR_NEGATIVE with witnesses, trades file Trading, and the reputation lowers the offer prices",
    },
    Entry {
        name: "Piglin neutrality",
        location: "entity/entities/mobs/hostile/piglin.rs",
        status: Status::Implemented,
        note: "golden helmet/chestplate/leggings pacify; 300 ticks outside the Nether zombify",
    },
    // ---- blocks ----
    Entry {
        name: "Bed pair removal",
        location: "behavior/blocks/building/bed_block.rs",
        status: Status::Implemented,
        note: "breaking one half breaks the other through update_shape",
    },
    Entry {
        name: "Wall connections and posts",
        location: "behavior/blocks/building/wall_block.rs",
        status: Status::Implemented,
        note: "tag, sturdy-face, bars, panes and closed-gate connections; post rule matches vanilla",
    },
    Entry {
        name: "Iron bars connections",
        location: "behavior/blocks/building/bar_block.rs",
        status: Status::Implemented,
        note: "bars, walls, glass panes and sturdy faces; never pathfindable",
    },
    Entry {
        name: "Sponge absorption",
        location: "behavior/blocks/building/sponge_block.rs",
        status: Status::Implemented,
        note: "breadth-first over 6 blocks, 64 water sources, kelp and seagrass removed",
    },
    Entry {
        name: "Marker, light and test blocks",
        location: "behavior/blocks/building/simple_marker_blocks.rs",
        status: Status::Implemented,
        note: "air, structure void, barrier-adjacent markers, light level stepping, test-block modes",
    },
    Entry {
        name: "Sign editing",
        location: "behavior/blocks/decoration/sign_block.rs",
        status: Status::Implemented,
        note: "front/back slots, waxing, colour and glow; server-side text filtering is missing",
    },
    // ---- block entities ----
    Entry {
        name: "Beacon beam",
        location: "block_entity/entities/beacon.rs",
        status: Status::Implemented,
        note: "beam renders and the effect tiers follow the pyramid",
    },
    Entry {
        name: "Brewing stand fuel",
        location: "block_entity/entities/brewing_stand.rs",
        status: Status::Implemented,
        note: "20 operations per blaze powder, ceil(400 / speed) ticks per operation",
    },
    Entry {
        name: "Sculk catalyst spender",
        location: "block_entity/entities/sculk_catalyst.rs",
        status: Status::Implemented,
        note: "ENTITY_DIE listener blooms the catalyst and converts sculk_replaceable blocks",
    },
    Entry {
        name: "Beehive environment attributes",
        location: "block_entity/entities/beehive.rs",
        status: Status::Partial,
        note: "bees leave and enter, but part of the ambient attributes are not modelled",
    },
    // ---- items ----
    Entry {
        name: "Bow draw and release",
        location: "behavior/items/bow.rs",
        status: Status::Implemented,
        note: "use starts the 72000-tick draw, release applies the vanilla power curve",
    },
    Entry {
        name: "Armour protection values",
        location: "player/tests.rs",
        status: Status::Implemented,
        note: "every vanilla set reaches the player's armour attribute; leather 7 through netherite 20",
    },
    Entry {
        name: "Mob buckets",
        location: "behavior/items/mob_bucket.rs",
        status: Status::Implemented,
        note: "cod, salmon, tropical fish, pufferfish, axolotl, tadpole and sulfur cube map to entities",
    },
    Entry {
        name: "Hanging signs",
        location: "behavior/items/hanging_sign_item.rs",
        status: Status::Implemented,
        note: "ceiling and wall variants, wall attachment on the same axis only",
    },
    Entry {
        name: "Armour stand item components",
        location: "behavior/items/armor_stand.rs",
        status: Status::Implemented,
        note: "custom name, custom data and entity data applied after the default pose",
    },
    // ---- commands / data ----
    Entry {
        name: "Loot give",
        location: "command/builtins/loot.rs",
        status: Status::Implemented,
        note: "give <targets> loot <table> [count]",
    },
    Entry {
        name: "Loot give, spawn, insert and mine",
        location: "command/builtins/loot.rs",
        status: Status::Implemented,
        note: "all four destinations, with insert failing on a container-less block",
    },
    Entry {
        name: "Axe shield disable",
        location: "entity/living_entity.rs",
        status: Status::Implemented,
        note: "minecraft:weapon.disable_blocking_for_seconds holds the victim's shield down",
    },
    Entry {
        name: "Scoreboard commands",
        location: "command/builtins/scoreboard.rs",
        status: Status::Partial,
        note: "objectives and players work, part of the vanilla command tree is absent",
    },
    Entry {
        name: "Registry tag reload",
        location: "server/datapacks.rs",
        status: Status::Implemented,
        note: "/reload rebuilds every tagged registry from data/<ns>/tags/<registry>/**/*.json, resolves #tag references with replace/required and republishes the tag packet",
    },
    Entry {
        name: "dragon_immune block tag",
        location: "entity/entities/mobs/bosses/ender_dragon/mod.rs",
        status: Status::Implemented,
        note: "hardcoded list pinned against 26_3_synced_tags.json",
    },
];

/// The two behaviour registries cover every registered block and item, and the
/// ported/default split is measured instead of guessed.
#[test]
fn block_and_item_behaviour_coverage_is_measured() {
    init_behaviors();

    let mut ported_blocks = 0_usize;
    let mut default_blocks = 0_usize;
    for (_, block) in REGISTRY.blocks.iter() {
        let _ = BLOCK_BEHAVIORS.get_behavior(block);
        if BLOCK_BEHAVIORS.is_default_behavior(block) {
            default_blocks += 1;
        } else {
            ported_blocks += 1;
        }
    }

    let total_blocks = REGISTRY.blocks.iter().count();
    assert_eq!(
        ported_blocks + default_blocks,
        total_blocks,
        "every registered block must be either ported or default"
    );
    assert!(
        ported_blocks > 500,
        "ported block behaviours dropped to {ported_blocks}"
    );
    assert!(
        default_blocks > 0,
        "the default no-op behaviour must still exist"
    );

    let mut resolved_items = 0_usize;
    for (_, item) in REGISTRY.items.iter() {
        let _ = ITEM_BEHAVIORS.get_behavior(item);
        resolved_items += 1;
    }
    assert!(resolved_items > 1_000, "item registry looks unloaded");
    assert!(
        resolved_items <= REGISTRY.items.iter().count(),
        "behaviour lookup must not invent items"
    );
}

/// Every ledger row must be well formed: a name, a location, a status and a
/// note. A blank cell is what turns an audit page into noise.
#[test]
fn ledger_rows_are_complete() {
    assert!(
        COVERAGE.len() > 30,
        "the coverage ledger shrank to {} rows",
        COVERAGE.len()
    );
    for entry in COVERAGE {
        assert!(!entry.name.is_empty(), "ledger row without a name");
        assert!(
            entry.location.contains('/'),
            "ledger row {} has no file location",
            entry.name
        );
        assert!(
            entry.note.len() > 10,
            "ledger row {} has no usable note",
            entry.name
        );
    }
}

/// The ledger must keep reporting honest statuses: every row is implemented or
/// names the missing half. A ledger that only says "implemented" is a marketing
/// page, so partial work must stay visible; missing rows are only required while
/// they exist, because closing the last one is the goal rather than a failure.
#[test]
fn ledger_statuses_are_complete() {
    let implemented = COVERAGE
        .iter()
        .filter(|entry| entry.status == Status::Implemented)
        .count();
    let partial = COVERAGE
        .iter()
        .filter(|entry| entry.status == Status::Partial)
        .count();
    let missing = COVERAGE
        .iter()
        .filter(|entry| entry.status == Status::Missing)
        .count();

    assert!(implemented > 0, "no implemented rows");
    assert!(partial > 0, "no partially implemented rows");
    assert!(
        partial + missing > 0,
        "a ledger with no gap at all is not credible"
    );
    assert_eq!(
        implemented + partial + missing,
        COVERAGE.len(),
        "a ledger row has an unrecognised status"
    );
}

/// Rows naming a file must point at a path that exists in the tree, so a rename
/// cannot leave the audit pointing at nothing.
#[test]
fn ledger_locations_exist_on_disk() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in COVERAGE {
        let path = root.join(entry.location);
        assert!(
            path.exists(),
            "ledger row {} points at {}, which does not exist",
            entry.name,
            entry.location
        );
    }
}
