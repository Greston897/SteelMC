//! Inventory of what Steel actually implements, measured from the registries.
//!
//! The audit used to be built from `//!` headers, which repeatedly claimed
//! behaviour was missing when the code had it (the elder-guardian curse, the
//! warden shrieker summon, the creaking gaze-freeze, the charged creeper). This
//! module answers the same question from the live behaviour registries instead:
//! for every vanilla block and item, which concrete behaviour class handles it,
//! and how many blocks/items fall back to the default no-op behaviour.
//!
//! It is not a parity scoreboard. A concrete behavior class is *evidence that
//! someone ported something*, not proof of vanilla behaviour; the numbers below
//! are the ceiling, and the per-file tests are what pins the details.

#[cfg(feature = "test-framework")]
#[cfg(feature = "test-framework")]
use std::collections::BTreeMap;

use core::ptr;

use steel_registry::blocks::BlockRef;
#[cfg(feature = "test-framework")]
use steel_registry::items::ItemRef;
use steel_registry::{REGISTRY, vanilla_blocks};

use crate::behavior::{BLOCK_BEHAVIORS, ITEM_BEHAVIORS, init_behaviors};

/// Every concrete behavior class, keyed by its Rust type name.
///
/// `type_name` is gated behind `test-framework`, and the default build (which the
/// Conformance job checks with `--all-features` *and* the plain build use) does
/// not enable it, so the inventory is compiled out there and the coarse
/// invariants below run instead.
#[cfg(feature = "test-framework")]
fn block_class(block: BlockRef) -> Option<&'static str> {
    (!BLOCK_BEHAVIORS.is_default_behavior(block))
        .then(|| BLOCK_BEHAVIORS.get_behavior(block).type_name())
}

#[cfg(feature = "test-framework")]
fn item_class(item: ItemRef) -> Option<&'static str> {
    let name = ITEM_BEHAVIORS.get_behavior(item).type_name();
    (!name.ends_with("DefaultItemBehavior")).then_some(name)
}

/// The two behaviour registries must both be populated for every registered
/// block and item, and every concrete behaviour must report a type name.
///
/// This is the load-bearing invariant for the rest of this module: if a block or
/// item had no entry, `get_behavior` would index the vector with an id that does
/// not exist and either panic or silently return another block's behaviour.
#[test]
fn every_registered_block_and_item_has_a_behavior_slot() {
    init_behaviors();

    let mut ported = 0_usize;
    for (_, block) in REGISTRY.blocks.iter() {
        // Indexing the registry with every registered block is the assertion:
        // a short behavior vector would panic here.
        let _ = BLOCK_BEHAVIORS.get_behavior(block);
        if !BLOCK_BEHAVIORS.is_default_behavior(block) {
            ported += 1;
        }
    }
    assert!(
        ported > 0,
        "at least some blocks must have a ported behavior class"
    );

    for (_, item) in REGISTRY.items.iter() {
        let _ = ITEM_BEHAVIORS.get_behavior(item);
    }
}

/// The concrete block behaviour classes, with how many blocks each one owns.
///
/// Sorted and asserted against a floor so a regression that silently drops a
/// ported class (for example by never calling `set_behavior`) fails here instead
/// of in a live server.
#[cfg(feature = "test-framework")]
#[test]
fn block_behavior_class_inventory_is_stable() {
    init_behaviors();

    let mut by_class: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, block) in REGISTRY.blocks.iter() {
        // `DefaultBlockBehavior` is the "nothing ported" fallback.
        if let Some(class) = block_class(block) {
            *by_class.entry(class).or_default() += 1;
        }
    }

    let ported: usize = by_class.values().sum();
    let total = REGISTRY.blocks.iter().count();

    assert!(
        ported >= 300,
        "only {ported} of {total} blocks have a ported behavior class; the port \
         regressed (was >= 300 when this test was written)"
    );
    assert!(
        by_class.len() >= 80,
        "only {} distinct block behavior classes, expected at least 80",
        by_class.len()
    );

    // Spot-check classes that carry a lot of the port. These names are the Rust
    // types the dispatch actually returns, so a rename or a lost registration
    // shows up as a missing key.
    for required in [
        "ChestBlock",
        "BedBlock",
        "WallBlock",
        "CakeBlock",
        "JukeboxBlock",
        "PistonHeadBlock",
        "SculkVeinBlock",
        "BonemealableFeaturePlacerBlock",
        "BuddingAmethystBlock",
        "BarrierBlock",
        "BrushableBlock",
    ] {
        assert!(
            by_class.keys().any(|class| class.ends_with(required)),
            "block behavior class `{required}` is no longer registered; \
             registered names include {:?}",
            by_class.keys().take(8).collect::<Vec<_>>()
        );
    }
}

/// Items: every registered item must have a behavior, and the ported classes are
/// counted the same way. `DefaultItemBehavior` is the no-op fallback.
#[cfg(feature = "test-framework")]
#[test]
fn item_behavior_class_inventory_is_stable() {
    init_behaviors();

    let mut by_class: BTreeMap<&str, usize> = BTreeMap::new();
    let mut default_items = 0;
    for (_, item) in REGISTRY.items.iter() {
        if let Some(class) = item_class(item) {
            *by_class.entry(class).or_default() += 1;
        } else {
            default_items += 1;
        }
    }

    let ported: usize = by_class.values().sum();
    let total = REGISTRY.items.iter().count();

    assert_eq!(default_items + ported, total);
    assert!(
        ported >= 100,
        "only {ported} of {total} items have a ported behavior class (was >= 100)"
    );
    assert!(
        by_class.len() >= 20,
        "only {} distinct item behavior classes, expected at least 20",
        by_class.len()
    );

    for required in [
        "BlockItem",
        "BucketItem",
        "BowItem",
        "ArmorStandItem",
        "BannerItem",
        "BoatItem",
        "BundleItem",
    ] {
        assert!(
            by_class.keys().any(|class| class.ends_with(required)),
            "item behavior class `{required}` is no longer registered; \
             registered names include {:?}",
            by_class.keys().take(8).collect::<Vec<_>>()
        );
    }
}

/// The behavior dispatch must be keyed off the block, not off the state: two
/// states of the same block must return the same behaviour pointer.
#[test]
fn behavior_dispatch_is_per_block_not_per_state() {
    init_behaviors();

    for block in [
        &vanilla_blocks::CHEST,
        &vanilla_blocks::OAK_STAIRS,
        &vanilla_blocks::OAK_FENCE,
        &vanilla_blocks::WHEAT,
        &vanilla_blocks::PISTON,
    ] {
        let default = block.default_state();
        let behavior = BLOCK_BEHAVIORS.get_behavior_for_state(default);
        assert!(
            behavior.is_some(),
            "block {} has no behavior for its default state",
            block.key
        );
        let from_block = BLOCK_BEHAVIORS.get_behavior(block);
        let from_state = BLOCK_BEHAVIORS
            .get_behavior_for_state(block.default_state())
            .expect("default state must resolve");
        assert!(
            ptr::eq(from_block, from_state),
            "block and state dispatch disagree for {}",
            block.key
        );
    }
}

/// Capability traits are the machine-readable half of the inventory: a block that
/// reports `as_fallable`, `as_rail` or `as_bonemealable` promises a whole
/// interaction. Assert the ones vanilla is unambiguous about so a lost
/// `impl` for a capability shows up here rather than as a silent no-op in game.
#[test]
fn capability_traits_are_reported_for_vanilla_blocks() {
    init_behaviors();

    let fallable = |block: BlockRef| BLOCK_BEHAVIORS.get_behavior(block).as_fallable().is_some();
    let rail = |block: BlockRef| BLOCK_BEHAVIORS.get_behavior(block).as_rail().is_some();
    let bonemealable = |block: BlockRef| {
        BLOCK_BEHAVIORS
            .get_behavior(block)
            .as_bonemealable()
            .is_some()
    };

    // Vanilla: sand, gravel, concrete powder and anvils fall.
    assert!(fallable(&vanilla_blocks::SAND), "sand must be fallable");
    assert!(fallable(&vanilla_blocks::GRAVEL), "gravel must be fallable");
    assert!(
        fallable(&vanilla_blocks::RED_CONCRETE_POWDER),
        "concrete powder must be fallable"
    );
    assert!(
        !fallable(&vanilla_blocks::STONE),
        "stone must not be fallable"
    );

    // Rails.
    assert!(rail(&vanilla_blocks::RAIL), "rail must report as a rail");
    assert!(
        rail(&vanilla_blocks::POWERED_RAIL),
        "powered rail must report as a rail"
    );
    assert!(!rail(&vanilla_blocks::STONE), "stone is not a rail");

    // Bonemeal targets.
    assert!(
        bonemealable(&vanilla_blocks::WHEAT),
        "wheat must accept bonemeal"
    );
    assert!(
        bonemealable(&vanilla_blocks::OAK_SAPLING),
        "saplings must accept bonemeal"
    );
    assert!(
        !bonemealable(&vanilla_blocks::STONE),
        "stone must not accept bonemeal"
    );
}

/// Vanilla calls `is_bed` on a bed and on nothing else, and `is_diode` on the
/// redstone diode family. Both drive client prediction and respawn logic, so pin
/// them to concrete blocks.
#[test]
fn structural_predicates_match_vanilla() {
    init_behaviors();

    let bed = BLOCK_BEHAVIORS.get_behavior(&vanilla_blocks::RED_BED);
    assert!(bed.is_bed(), "red bed must report as a bed");
    assert!(
        !BLOCK_BEHAVIORS
            .get_behavior(&vanilla_blocks::STONE)
            .is_bed(),
        "stone must not report as a bed"
    );

    for diode in [&vanilla_blocks::REPEATER, &vanilla_blocks::COMPARATOR] {
        let behavior = BLOCK_BEHAVIORS.get_behavior(diode);
        assert!(behavior.is_diode(), "{} must report as a diode", diode.key);
    }
    let stone = BLOCK_BEHAVIORS.get_behavior(&vanilla_blocks::STONE);
    assert!(!stone.is_diode(), "stone must not report as a diode");
}

/// Sanity anchor for the inventory: the registry sizes the audit quotes must be
/// the sizes the code actually loads, otherwise every percentage elsewhere in the
/// docs is measured against the wrong denominator.
#[test]
fn registry_sizes_match_the_audit_denominators() {
    init_behaviors();

    assert_eq!(
        REGISTRY.blocks.iter().count(),
        1286,
        "block registry size changed; update the audit denominators"
    );
    let items = REGISTRY.items.iter().count();
    assert!(
        items > 1_000,
        "item registry looks unloaded ({items} items)"
    );
}
