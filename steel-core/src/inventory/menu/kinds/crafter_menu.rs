//! Crafter menu (3x3 grid with a slot-disable mask).
//!
//! Slot layout (46 total):
//! - Slots 0-8: the crafter's 3x3 grid
//! - Slots 9-35: Main inventory (27)
//! - Slots 36-44: Hotbar (9)
//! - Slot 45: a display slot for the unused result the client builds
//!
//! Vanilla `CrafterMenu` shows the grid, mirrors the block entity's
//! nine slot states into data slots 0-8 and `triggered` into data slot 9, and
//! lets the client toggle a slot while the cursor is empty (the `SContainerSlotStateChanged` packet, handled
//! by [`Player::handle_container_slot_state_changed`]). A disabled grid slot
//! refuses placement, exactly like vanilla's `CrafterSlot.mayPlace`, and a slot
//! that already holds an item can never be disabled.
//!
//! Slot 45 is not part of the vanilla layout but the client always builds 46
//! slots for `crafter_3x3`, so it is added as a display slot that can never be
//! used.

use std::{array, sync::Arc};

use crate::block_entity::SharedBlockEntity;
use crate::block_entity::entities::{CRAFTER_SLOTS, CrafterBlockEntity, CrafterContainer};
use crate::inventory::prelude::*;
use crate::player::player_inventory::PlayerInventory;
use steel_registry::vanilla_blocks;
use steel_registry::vanilla_menu_types;
use steel_utils::{BlockPos, Downcast as _, locks::SyncMutex};

/// Builds the crafter menu.
///
/// # Panics
/// Panics if the client-side slot count for `crafter_3x3` is not 46, which is
/// exactly the layout assumed here.
#[must_use]
pub fn crafter(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    block_pos: BlockPos,
    container: impl Into<ContainerRef>,
    crafter: SharedBlockEntity,
) -> Menu {
    let container = container.into();
    assert_eq!(
        vanilla_menu_types::CRAFTER_3X3.slot_count,
        46,
        "crafter menu layout assumes the vanilla 46-slot crafter_3x3"
    );

    let initial_mask = crafter
        .downcast_ref::<CrafterBlockEntity>()
        .map_or(0, CrafterBlockEntity::disabled_slots);
    let mask = Arc::new(SyncMutex::new(initial_mask));

    // Vanilla `CrafterSlot.mayPlace`: nothing may enter a disabled slot.
    let placement_mask = Arc::clone(&mask);
    let rules = SectionKind::restricted(move |slot, _stack| {
        slot >= CRAFTER_SLOTS || *placement_mask.lock() & (1 << slot) == 0
    });

    let mut builder = MenuBuilder::new(&vanilla_menu_types::CRAFTER_3X3, container_id);
    let grid = builder.section_all_with(container.clone(), rules);
    let player = builder.player_inventory(&inventory);
    // Slot 45 exists client-side but is never usable; vanilla `CrafterMenu`
    // adds it as a result slot that stays empty forever.
    builder.section_all_with(SimpleContainer::new(1).into_shared(), SectionKind::Display);
    // Vanilla `CrafterBlockEntity` exposes nine slot-state entries followed by
    // the persistent `triggered` latch, not Steel's former packed bitmask.
    let slot_states: [DataSlot; CRAFTER_SLOTS] =
        array::from_fn(|slot| builder.data_slot(i16::from(initial_mask & (1 << slot) != 0)));
    let initial_triggered = crafter
        .downcast_ref::<CrafterBlockEntity>()
        .map_or(0, CrafterBlockEntity::triggered);
    let triggered = builder.data_slot(initial_triggered as i16);

    builder.route(grid, player.all(), FillDirection::Forward);
    builder.route(
        player.main(),
        [grid, player.hotbar()],
        FillDirection::Forward,
    );
    builder.route(
        player.hotbar(),
        [grid, player.main()],
        FillDirection::Forward,
    );
    builder.drain(grid);

    builder.build(CrafterKind {
        block_pos,
        container,
        crafter,
        mask,
        slot_states,
        triggered,
        last_synced: u16::MAX,
        last_synced_triggered: i32::MIN,
    })
}

/// Per-menu crafter state: the block entity whose mask the client toggles.
pub struct CrafterKind {
    block_pos: BlockPos,
    /// The same container locked by `MenuBehavior::lock_all_containers`.
    container: ContainerRef,
    crafter: SharedBlockEntity,
    /// The mask shared with the grid's placement rule.
    mask: Arc<SyncMutex<u16>>,
    /// Vanilla container-data indices 0-8: one boolean per grid slot.
    slot_states: [DataSlot; CRAFTER_SLOTS],
    /// Vanilla container-data index 9: the block entity's edge latch.
    triggered: DataSlot,
    /// Last values pushed to the client, so `on_tick` only syncs changes.
    last_synced: u16,
    last_synced_triggered: i32,
}

// SAFETY: This Steel-owned key uniquely identifies the concrete menu kind
// within the process.
unsafe impl steel_utils::DowncastType for CrafterKind {
    const TYPE_KEY: steel_utils::DowncastTypeKey =
        steel_utils::DowncastTypeKey::new("steel:menu/crafter");
}

impl CrafterKind {
    fn entity(&self) -> Option<&CrafterBlockEntity> {
        self.crafter.downcast_ref::<CrafterBlockEntity>()
    }

    fn disabled_slots(&self, guard: &ContainerLockGuard) -> u16 {
        guard
            .get_typed::<CrafterContainer>(self.container.container_id())
            .map_or(0, CrafterContainer::disabled_slots)
    }

    /// Pushes Vanilla's ten `ContainerData` values when they change.
    fn sync_data(&mut self, behavior: &mut MenuBehavior, guard: &ContainerLockGuard) {
        // `Menu::on_open`/`on_tick` already hold this container's lock. Reading
        // through the guard avoids recursively locking the block entity mutex.
        let mask = self.disabled_slots(guard);
        let triggered = self.entity().map_or(0, CrafterBlockEntity::triggered);
        if mask != self.last_synced {
            *self.mask.lock() = mask;
            self.last_synced = mask;
            for (slot, data) in self.slot_states.iter().enumerate() {
                data.set(behavior, i16::from(mask & (1 << slot) != 0));
            }
        }
        if triggered != self.last_synced_triggered {
            self.last_synced_triggered = triggered;
            self.triggered.set(behavior, triggered as i16);
        }
    }

    /// Applies a slot-state toggle coming from `SContainerSlotStateChanged`.
    ///
    /// Mirrors vanilla `CrafterMenu.setSlotState`: a slot that still holds an
    /// item can never be disabled, and an unchanged mask is a no-op.
    /// Returns whether the mask changed.
    ///
    /// Returns `false` for a slot outside the 3x3 grid, which a malicious
    /// client can send.
    pub fn apply_slot_state(
        &mut self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        slot: usize,
        disabled: bool,
    ) -> bool {
        if slot >= CRAFTER_SLOTS {
            return false;
        }
        let bit = 1u16 << slot;
        let current = self.disabled_slots(guard);
        let occupied = !behavior.slots()[slot].get_item(guard).is_empty();
        let next = if disabled {
            if current & bit != 0 || occupied {
                return false;
            }
            current | bit
        } else {
            if current & bit == 0 {
                return false;
            }
            current & !bit
        };
        let Some(container) =
            guard.get_typed_mut::<CrafterContainer>(self.container.container_id())
        else {
            return false;
        };
        container.set_disabled_slots(next);
        guard.set_changed(self.container.container_id());
        *self.mask.lock() = next;
        self.last_synced = next;
        self.slot_states[slot].set(behavior, i16::from(disabled));
        true
    }
}

impl MenuKind for CrafterKind {
    fn still_valid(&self, _behavior: &MenuBehavior, player: &Player) -> bool {
        still_valid_block(
            &player.get_world(),
            self.block_pos,
            &vanilla_blocks::CRAFTER,
            player,
        )
    }

    fn on_open(
        &mut self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        _player: &Player,
    ) {
        // Seed the client with the persisted mask before the first render.
        self.sync_data(behavior, guard);
    }

    fn on_tick(
        &mut self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        _player: &Player,
    ) {
        // The crafter ticker can change the mask (e.g. it consumes a slot), so
        // poll instead of relying on the menu to be the only writer.
        self.sync_data(behavior, guard);
    }

    /// Vanilla `CrafterMenu.slotClicked`: right-clicking a grid slot with an
    /// empty cursor toggles it and does not move any item.
    fn on_slot_clicked(
        &mut self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        click: Click,
        _player: &Player,
    ) -> ClickOutcome {
        let Click::Pickup {
            slot,
            button: MouseButton::Right,
        } = click
        else {
            return ClickOutcome::Fallthrough;
        };
        if slot >= CRAFTER_SLOTS {
            return ClickOutcome::Fallthrough;
        }
        let disabled = self.disabled_slots(guard) & (1 << slot) == 0;
        // A failed toggle still consumes the click, so the cursor item is not
        // placed into an occupied slot.
        let _ = self.apply_slot_state(behavior, guard, slot, disabled);
        ClickOutcome::Consume
    }
}
