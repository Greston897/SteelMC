//! Spyglass item behavior.

use std::sync::Arc;

use steel_macros::item_behavior;
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_events;
use steel_registry::stat::vanilla_stat_types;

use crate::behavior::{InteractionResult, ItemBehavior, ItemUseAnimation, UseItemContext};
use crate::entity::{Entity, LivingEntity, LivingEntityRef};
use crate::world::World;

const USE_DURATION: i32 = 1200;

/// Vanilla spyglass active-use behavior.
#[item_behavior]
pub struct SpyglassItem;

impl SpyglassItem {
    fn stop_using(user: &dyn LivingEntity) {
        user.play_sound(&sound_events::ITEM_SPYGLASS_STOP_USING, 1.0, 1.0);
    }
}

impl ItemBehavior for SpyglassItem {
    fn use_item(&self, context: &mut UseItemContext) -> InteractionResult {
        context
            .player
            .play_sound(&sound_events::ITEM_SPYGLASS_USE, 1.0, 1.0);
        context.inv.with_item(|item| {
            context
                .player
                .award_stat(&vanilla_stat_types::ITEM_USED, item.item());
        });
        context.player.start_using_item(context.hand);
        InteractionResult::Consume
    }

    fn get_use_animation(&self, _stack: &ItemStack) -> ItemUseAnimation {
        ItemUseAnimation::Spyglass
    }

    fn get_use_duration(&self, _stack: &ItemStack, _user: &dyn LivingEntity) -> i32 {
        USE_DURATION
    }

    fn finish_using(
        &self,
        stack: &mut ItemStack,
        _world: &Arc<World>,
        user: LivingEntityRef<'_>,
    ) -> ItemStack {
        Self::stop_using(user.living());
        stack.copy_with_count(stack.count())
    }

    fn release_using(
        &self,
        _stack: &mut ItemStack,
        _world: &Arc<World>,
        user: &dyn LivingEntity,
        _time_left: i32,
    ) -> bool {
        Self::stop_using(user);
        true
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::vanilla_items;
    use steel_utils::types::InteractionHand;

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::bootstrap::init_globals;
    use crate::entity::SharedEntity;
    use crate::player::Player;
    use crate::player::game_mode::use_item;
    use crate::test_support::{TestPlayerBuilder, fresh_test_world};

    #[test]
    fn spyglass_starts_active_use_and_preserves_item_on_finish_and_release() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("spyglass_behavior");
        let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Scout", 54).build();
        player
            .inventory
            .lock()
            .set_selected_item(ItemStack::new(&vanilla_items::SPYGLASS));

        let mut stack = ItemStack::new(&vanilla_items::SPYGLASS);
        assert_eq!(
            SpyglassItem.get_use_animation(&stack),
            ItemUseAnimation::Spyglass
        );
        assert_eq!(
            SpyglassItem.get_use_duration(&stack, player.as_ref()),
            USE_DURATION
        );

        assert_eq!(
            use_item(&player, &fixture.world, InteractionHand::MainHand),
            InteractionResult::Consume
        );
        assert!(player.is_using_item());

        assert!(SpyglassItem.release_using(&mut stack, &fixture.world, player.as_ref(), 600));

        let shared: SharedEntity = Arc::<Player>::clone(&player);
        let living_ref = LivingEntityRef::new(&shared).expect("player is living");
        let finished = SpyglassItem.finish_using(&mut stack, &fixture.world, living_ref);
        assert!(finished.is(&vanilla_items::SPYGLASS));
        assert_eq!(finished.count(), 1);
    }
}
