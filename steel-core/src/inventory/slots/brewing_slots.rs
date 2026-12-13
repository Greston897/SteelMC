use steel_registry::item_stack::ItemStack;
use steel_registry::recipe::PotionIngredient;
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::inventory::lock::{ContainerLockGuard, ContainerRef};
use crate::inventory::slots::{NormalSlot, Slot, SlotStorage};

/// Vanilla `BrewingStandMenu.PotionSlot`: potion inputs only, one item per slot.
pub struct BrewingPotionSlot {
    base: NormalSlot,
}

// SAFETY: This key uniquely identifies Steel's brewing potion slot.
unsafe impl DowncastType for BrewingPotionSlot {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:slot/brewing_potion");
}

impl BrewingPotionSlot {
    /// Creates a bottle slot backed by `index` in `container`.
    #[must_use]
    pub fn new(container: impl Into<ContainerRef>, index: usize) -> Self {
        Self {
            base: NormalSlot::new(container, index),
        }
    }
}

impl Slot for BrewingPotionSlot {
    fn storage(&self) -> &SlotStorage {
        self.base.storage()
    }

    fn get_item<'a>(&self, guard: &'a ContainerLockGuard) -> &'a ItemStack {
        self.base.get_item(guard)
    }

    fn get_item_mut<'a>(&self, guard: &'a mut ContainerLockGuard) -> &'a mut ItemStack {
        self.base.get_item_mut(guard)
    }

    fn set_item(&self, guard: &mut ContainerLockGuard, stack: ItemStack) {
        self.base.set_item(guard, stack);
    }

    fn remove(&self, guard: &mut ContainerLockGuard, amount: i32) -> ItemStack {
        self.base.remove(guard, amount)
    }

    fn may_place(&self, stack: &ItemStack) -> bool {
        PotionIngredient::is_potion_input(stack)
    }

    fn get_max_stack_size(&self, _guard: &ContainerLockGuard) -> i32 {
        1
    }

    fn set_changed(&self, guard: &mut ContainerLockGuard) {
        self.base.set_changed(guard);
    }

    fn get_container_slot(&self) -> usize {
        self.base.get_container_slot()
    }
}
