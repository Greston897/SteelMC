use steel_macros::item_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_criteria_triggers;
use steel_registry::{
    REGISTRY,
    blocks::{
        block_state_ext::BlockStateExt,
        properties::{BlockStateProperties, ChestType},
    },
    level_events,
    sound_events::ITEM_HONEYCOMB_WAX_ON,
    vanilla_game_events,
};
use steel_utils::types::{SignTextSlot, UpdateFlags};

use crate::{
    behavior::{
        InteractionResult, ItemBehavior, SignApplicator, UseOnContext,
        waxables::get_waxed_from_normal_variant,
    },
    block_entity::{
        BlockEntity,
        entities::{SignBlockEntity, SignText},
    },
    entity::Entity,
    player::{Player, advancement::predicate::TriggerContext},
    world::{World, game_event::GameEventContext},
};

use super::copper_chest_events::emit_connected_chest_block_change;

/// Behavior for the honeycomb item. Waxes copper blocks and signs.
#[item_behavior]
pub struct HoneycombItem;

impl ItemBehavior for HoneycombItem {
    fn use_on(&self, context: &mut UseOnContext) -> InteractionResult {
        let pos = context.hit_result.block_pos;

        // Try block waxing first
        let old_block_state = context.world.get_block_state(pos);
        let double_chest = old_block_state
            .try_get_value(&BlockStateProperties::CHEST_TYPE)
            .is_some_and(|chest_type| chest_type != ChestType::Single);
        if let Some(waxed_block) = get_waxed_from_normal_variant(old_block_state.get_block()) {
            // Vanilla fires before consuming the honeycomb or changing the block.
            let stack = context.inv.with_item(|item| item.clone());
            context.player.trigger_advancement_with_context(
                &vanilla_criteria_triggers::ITEM_USED_ON_BLOCK,
                &TriggerContext::block_at(context.world, pos).with_item_stack(&stack),
            );
            let has_infinite_materials = context.player.has_infinite_materials();
            context
                .inv
                .with_item(|stack| stack.consume_one(has_infinite_materials));
            let waxed_state = REGISTRY
                .blocks
                .copy_matching_properties(old_block_state, waxed_block);
            context
                .world
                .set_block(pos, waxed_state, UpdateFlags::UPDATE_ALL);
            context.world.game_event(
                &vanilla_game_events::BLOCK_CHANGE,
                pos,
                &GameEventContext::new(Some(context.player.as_ref()), Some(waxed_state)),
            );
            context.world.level_event(
                level_events::PARTICLES_WAX_ON,
                pos,
                0,
                Some(context.player.id()),
            );
            context.world.play_sound(
                &ITEM_HONEYCOMB_WAX_ON,
                SoundSource::Blocks,
                pos,
                1.0,
                1.0,
                Some(context.player.id()),
            );
            emit_connected_chest_block_change(
                context.world,
                pos,
                old_block_state,
                context.player,
                Some(level_events::PARTICLES_WAX_ON),
            );
            if double_chest {
                // Vanilla repeats the sound at the clicked half (not at the
                // neighbor) after emitting the connected half's event.
                context.world.play_sound(
                    &ITEM_HONEYCOMB_WAX_ON,
                    SoundSource::Blocks,
                    pos,
                    1.0,
                    1.0,
                    Some(context.player.id()),
                );
            }
            return InteractionResult::Success;
        }

        InteractionResult::Pass
    }

    fn as_sign_applicator(&self) -> Option<&dyn SignApplicator> {
        Some(self)
    }
}

impl SignApplicator for HoneycombItem {
    fn can_apply_to_sign(&self, _text: &SignText, _item: &ItemStack, _player: &Player) -> bool {
        true
    }

    fn try_apply_to_sign(
        &self,
        world: &World,
        sign: &SignBlockEntity,
        _slot: SignTextSlot,
        _item: &ItemStack,
        _player: &Player,
    ) -> bool {
        if !sign.wax() {
            return false;
        }
        let pos = sign.get_block_pos();
        world.level_event(level_events::PARTICLES_WAX_ON, pos, 0, None);
        world.play_sound(
            &ITEM_HONEYCOMB_WAX_ON,
            SoundSource::Blocks,
            pos,
            1.0,
            1.0,
            None,
        );
        true
    }
}
