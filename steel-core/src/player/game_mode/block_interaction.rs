use super::{block_breaking::BlockBreakAction, *};
use crate::player::advancement::predicate::TriggerContext;
use steel_registry::vanilla_criteria_triggers::ANY_BLOCK_USE;

/// Vanilla `ServerGamePacketListenerImpl.addBlockDataToItem`.
fn add_block_data_to_item(block_entity: &dyn BlockEntity, item_stack: &mut ItemStack) {
    let mut nbt = block_entity.save_custom_only();
    block_entity.remove_components_from_tag(&mut nbt);
    if nbt.is_empty() {
        item_stack.remove(vanilla_components::BLOCK_ENTITY_DATA);
    } else if let Some(data) = CustomData::try_from_compound(nbt) {
        item_stack.set(
            vanilla_components::BLOCK_ENTITY_DATA,
            BlockEntityData::new(block_entity.get_type(), data),
        );
    }
    item_stack.apply_components(&block_entity.collect_components());
}

impl Player {
    /// Sends block update packets for a position and its neighbor.
    /// Optionally also sends an update for an additional placement position
    /// (useful for items like buckets that place blocks at different positions).
    fn send_block_updates(&self, pos: BlockPos, direction: Direction) {
        let world = self.get_world();
        let state = world.get_block_state(pos);
        self.send_packet(CBlockUpdate {
            pos,
            block_state: state,
        });

        let neighbor_pos = direction.relative(pos);
        let neighbor_state = world.get_block_state(neighbor_pos);
        self.send_packet(CBlockUpdate {
            pos: neighbor_pos,
            block_state: neighbor_state,
        });
    }

    /// Handles the use of an item on a block.
    ///
    /// Implements the logic from Java's `ServerGamePacketListenerImpl.handleUseItemOn()`.
    pub fn handle_use_item_on(self: &Arc<Self>, packet: SUseItemOn) {
        if !self.has_client_loaded() {
            return;
        }

        self.ack_block_changes_up_to(packet.sequence);

        let pos = packet.block_hit.block_pos;
        let direction = packet.block_hit.direction;

        if !self.is_within_block_interaction_range(pos) {
            self.send_block_updates(pos, direction);
            return;
        }

        let center_x = f64::from(pos.x()) + 0.5;
        let center_y = f64::from(pos.y()) + 0.5;
        let center_z = f64::from(pos.z()) + 0.5;
        let location = &packet.block_hit.location;
        let limit = 1.000_000_1;
        let location_is_valid = (location.x - center_x).abs() < limit
            && (location.y - center_y).abs() < limit
            && (location.z - center_z).abs() < limit;

        if !location_is_valid {
            log::warn!(
                "Rejecting UseItemOnPacket from {}: location {:?} too far from block {:?}",
                self.gameprofile.name(),
                location,
                pos
            );
            self.send_block_updates(pos, direction);
            return;
        }

        self.reset_last_action_time();

        let world = self.get_world();

        if pos.y() >= world.max_build_height() {
            self.send_build_limit_too_high_message(world.get_max_y());
            self.send_block_updates(pos, direction);
            return;
        }
        if self.is_awaiting_teleport() {
            self.send_block_updates(pos, direction);
            return;
        }

        if !world.may_interact(self, pos) {
            self.send_block_updates(pos, direction);
            return;
        }

        let animation = self.interact_animation(packet.hand);
        let result = use_item_on(self, &world, packet.hand, &packet.block_hit);
        if result.consumes_action() && result != InteractionResult::Fail {
            let stack = self.inventory.lock().get_item_in_hand(packet.hand).clone();
            self.trigger_advancement_with_context(
                &ANY_BLOCK_USE,
                &TriggerContext::block_at(&world, pos).with_item_stack(&stack),
            );
        }
        self.swing_after_interaction(packet.hand, animation, result);

        self.send_block_updates(pos, direction);
        self.broadcast_inventory_changes();
    }

    /// Handles a player action packet (block breaking, item dropping, etc.).
    pub fn handle_player_action(self: &Arc<Self>, packet: SPlayerAction) {
        if !self.has_client_loaded() {
            return;
        }

        self.reset_last_action_time();

        let world = self.get_world();
        match packet.action {
            PlayerAction::StartDestroyBlock => {
                self.block_breaking.lock().handle_block_break_action(
                    self,
                    &world,
                    packet.pos,
                    BlockBreakAction::Start,
                    packet.direction,
                );
                self.ack_block_changes_up_to(packet.sequence);
            }
            PlayerAction::ChangeDestroyDirection => {
                self.block_breaking.lock().handle_block_break_action(
                    self,
                    &world,
                    packet.pos,
                    BlockBreakAction::ChangeDirection,
                    packet.direction,
                );
                self.ack_block_changes_up_to(packet.sequence);
            }
            PlayerAction::StopDestroyBlock => {
                self.block_breaking.lock().handle_block_break_action(
                    self,
                    &world,
                    packet.pos,
                    BlockBreakAction::Stop,
                    packet.direction,
                );
                self.ack_block_changes_up_to(packet.sequence);
            }
            PlayerAction::AbortDestroyBlock => {
                self.block_breaking.lock().handle_block_break_action(
                    self,
                    &world,
                    packet.pos,
                    BlockBreakAction::Abort,
                    packet.direction,
                );
                self.ack_block_changes_up_to(packet.sequence);
            }
            PlayerAction::DropAllItems => {
                self.drop_from_selected(true);
            }
            PlayerAction::DropItem => {
                self.drop_from_selected(false);
            }
            PlayerAction::ReleaseUseItem => {
                let player: SharedEntity = Arc::<Player>::clone(self);
                self.release_using_item(&player);
            }
            PlayerAction::SwapItemWithOffhand => {
                if self.game_mode() == GameType::Spectator {
                    return;
                }

                let changed = self.inventory.lock().swap_hands();
                self.stop_using_item();
                if changed {
                    self.broadcast_inventory_changes();
                }
            }
            PlayerAction::Stab => {
                if self.game_mode() == GameType::Spectator {
                    return;
                }

                let main_hand_item = {
                    let inventory = self.inventory.lock();
                    let stack = inventory.get_item_in_hand(InteractionHand::MainHand);
                    stack.copy_with_count(stack.count())
                };
                if self.cannot_attack_with_item(&main_hand_item, 5) {
                    return;
                }
                if let Some(piercing_weapon) = main_hand_item.get_piercing_weapon() {
                    self.piercing_attack(&main_hand_item, piercing_weapon);
                }
            }
        }
    }

    /// Handles the pick block action (middle click on a block).
    ///
    /// # Panics
    ///
    /// Panics if the behavior registry has not been initialized.
    pub fn handle_pick_item_from_block(&self, packet: SPickItemFromBlock) {
        if !self.is_within_block_interaction_range(packet.pos) {
            return;
        }

        let world = self.get_world();

        let state = world.get_block_state(packet.pos);
        if state.is_air() {
            return;
        }

        let block = state.get_block();
        let block_behaviors = &*BLOCK_BEHAVIORS;
        let behavior = block_behaviors.get_behavior(block);

        let block_entity = world.get_block_entity(packet.pos);
        let include_data = self.has_infinite_materials() && packet.include_data;

        let Some(item_stack) =
            behavior.get_clone_item_stack(block, state, block_entity.clone(), include_data)
        else {
            return;
        };

        if item_stack.is_empty() {
            return;
        }

        let mut item_stack = item_stack;
        if include_data && let Some(block_entity) = block_entity {
            add_block_data_to_item(block_entity.as_ref(), &mut item_stack);
        }

        let mut inventory = self.inventory.lock();

        match inventory.find_slot_matching_item_with_same_components(&item_stack) {
            Some(slot_with_item) => {
                if PlayerInventory::is_hotbar_slot(slot_with_item) {
                    inventory.set_selected_slot(slot_with_item);
                } else {
                    let slot = inventory.get_suitable_hotbar_slot();

                    inventory.set_selected_slot(slot);
                    inventory.pick_slot(slot_with_item);
                }
            }
            None => {
                if self.has_infinite_materials() {
                    let slot = inventory.get_suitable_hotbar_slot();

                    inventory.set_selected_slot(slot);
                    inventory.add_and_pick_item(item_stack);
                } else {
                    return;
                }
            }
        }

        self.send_packet(CSetHeldSlot {
            slot: i32::from(inventory.get_selected_slot()),
        });

        drop(inventory);
        self.inventory_menu
            .lock()
            .behavior_mut()
            .broadcast_changes(&self.connection);
    }

    /// Vanilla `ServerGamePacketListenerImpl.handleBundleItemSelectedPacket`:
    /// remembers which item is selected inside the bundle in that slot.
    pub fn handle_bundle_item_selected(&self, packet: SBundleItemSelected) {
        let Ok(slot_id) = usize::try_from(packet.slot_id) else {
            return;
        };
        let menu = self.inventory_menu.lock();
        let Some(slot) = menu.behavior().slots().get(slot_id) else {
            return;
        };
        slot.set_selected_bundle_item_index(packet.selected_item_index);
    }

    /// Vanilla `ServerGamePacketListenerImpl.handlePickItemFromEntity`: a middle
    /// click on an entity picks the stack its `pick_result` reports, provided the
    /// entity is inside the player's interaction range plus three blocks.
    pub fn handle_pick_item_from_entity(&self, packet: SPickItemFromEntity) {
        let world = self.get_world();
        let Some(entity) = world.get_entity_by_id(packet.entity_id) else {
            return;
        };
        // Vanilla `isWithinEntityInteractionRange(entity, 3.0)`.
        if !self.is_within_entity_interaction_range_with_buffer(entity.bounding_box(), 3.0) {
            return;
        }
        let Some(item_stack) = entity.pick_result() else {
            return;
        };
        if item_stack.is_empty() {
            return;
        }
        self.pick_item_stack(item_stack);
    }

    /// Copy of vanilla `ServerGamePacketListenerImpl.tryPickItem`'s inventory
    /// side: select a matching hotbar slot, move a matching item into the hotbar,
    /// or (in creative) add a fresh stack.
    fn pick_item_stack(&self, item_stack: ItemStack) {
        let mut inventory = self.inventory.lock();

        if let Some(slot_with_item) =
            inventory.find_slot_matching_item_with_same_components(&item_stack)
        {
            if PlayerInventory::is_hotbar_slot(slot_with_item) {
                inventory.set_selected_slot(slot_with_item);
            } else {
                let slot = inventory.get_suitable_hotbar_slot();
                inventory.set_selected_slot(slot);
                inventory.pick_slot(slot_with_item);
            }
        } else {
            if !self.has_infinite_materials() {
                return;
            }
            let slot = inventory.get_suitable_hotbar_slot();
            inventory.set_selected_slot(slot);
            inventory.add_and_pick_item(item_stack);
        }

        self.send_packet(CSetHeldSlot {
            slot: i32::from(inventory.get_selected_slot()),
        });

        drop(inventory);
        self.inventory_menu
            .lock()
            .behavior_mut()
            .broadcast_changes(&self.connection);
    }

    /// Handles a sign update packet from the client.
    pub fn handle_sign_update(&self, packet: SSignUpdate) {
        if !self.is_within_block_interaction_range(packet.pos) {
            return;
        }

        self.reset_last_action_time();

        let world = self.get_world();

        let Some(block_entity) = world.get_block_entity(packet.pos) else {
            return;
        };

        let Some(sign) = block_entity.downcast_ref::<SignBlockEntity>() else {
            return;
        };

        if sign.is_waxed() {
            return;
        }

        if sign.get_player_who_may_edit() != Some(self.gameprofile.id()) {
            log::warn!(
                "Player {} tried to edit sign they're not allowed to edit",
                self.gameprofile.name()
            );
            return;
        }

        let mut text = sign.get_text(packet.slot);
        for (i, line) in packet.lines.iter().enumerate() {
            if i < 4 {
                let stripped = strip_formatting_codes(line);
                text.set_message(i, TextComponent::plain(stripped));
            }
        }

        sign.set_text(text, packet.slot);
        sign.set_player_who_may_edit(None);
        sign.set_changed();

        let update_tag = sign.get_update_tag();
        let block_entity_type = sign.get_type();
        let pos = packet.pos;

        if let Some(nbt) = update_tag {
            world.broadcast_block_entity_update(pos, block_entity_type, nbt);
        }
    }

    /// Opens the sign editor for the player.
    ///
    /// # Arguments
    /// * `pos` - Position of the sign block
    /// * `slot` - Which side of the sign to edit
    pub fn open_sign_editor(&self, pos: BlockPos, slot: SignTextSlot) {
        let world = self.get_world();

        if let Some(block_entity) = world.get_block_entity(pos)
            && let Some(sign) = block_entity.downcast_ref::<SignBlockEntity>()
        {
            sign.set_player_who_may_edit(Some(self.gameprofile.id()));
        }

        let state = world.get_block_state(pos);
        self.send_packet(CBlockUpdate {
            pos,
            block_state: state,
        });

        self.send_packet(COpenSignEditor { pos, slot });
    }
}

/// Strips Minecraft formatting codes (§ followed by a character) from a string.
///
/// This is equivalent to vanilla's `ChatFormatting.stripFormatting()`.
fn strip_formatting_codes(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars();

    while let Some(c) = chars.next() {
        if c == '§' {
            chars.next();
        } else {
            result.push(c);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::behavior::init_behaviors;
    use crate::block_entity::entities::DecoratedPotBlockEntity;
    use crate::bootstrap::init_globals;
    use crate::player::connection::NetworkConnection as _;
    use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};
    use steel_registry::ItemStackTemplate;
    use steel_registry::data_components::components::PotDecorations;
    use steel_registry::data_components::vanilla_components::{CONTAINER, POT_DECORATIONS};
    use steel_registry::{vanilla_blocks, vanilla_items};
    use steel_utils::{ChunkPos, types::UpdateFlags};

    #[test]
    fn use_item_on_rejects_non_finite_hit_locations() {
        let world_fixture = fresh_test_world("use_item_on_non_finite_hit_location");
        let world = &world_fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        init_behaviors();
        let player = TestPlayerBuilder::new(Arc::clone(world), "TestPlayer", 1).build();
        player.set_client_loaded(true);
        player
            .inventory
            .lock()
            .set_selected_item(ItemStack::new(&vanilla_items::FIREWORK_ROCKET));

        for (sequence, location) in [
            (1, DVec3::new(f64::NAN, 0.5, 0.5)),
            (2, DVec3::new(0.5, f64::INFINITY, 0.5)),
            (3, DVec3::new(0.5, 0.5, f64::NEG_INFINITY)),
        ] {
            player.handle_use_item_on(SUseItemOn {
                hand: InteractionHand::MainHand,
                block_hit: BlockHitResult {
                    location,
                    direction: Direction::Up,
                    block_pos: BlockPos::ZERO,
                    miss: false,
                    inside: false,
                    world_border_hit: false,
                },
                sequence,
            });
        }

        let inventory = player.inventory.lock();
        let held_item = inventory.get_item_in_hand(InteractionHand::MainHand);
        assert!(held_item.is(&vanilla_items::FIREWORK_ROCKET));
        assert_eq!(held_item.count(), 1);
        assert!(!player.connection.closed());
    }

    #[test]
    fn decorated_pot_pick_block_distinguishes_plain_and_component_clones() {
        init_globals();
        let world_fixture = fresh_test_world("decorated_pot_pick_block_clone");
        let world = &world_fixture.world;
        let pos = BlockPos::new(8, 64, 8);
        let _holder = insert_ready_full_chunk(world, ChunkPos::from_block_pos(pos));
        let state = vanilla_blocks::DECORATED_POT.default_state();
        assert!(world.set_block(pos, state, UpdateFlags::UPDATE_ALL));
        let block_entity = world.get_block_entity(pos).unwrap();
        let pot = block_entity
            .downcast_ref::<DecoratedPotBlockEntity>()
            .unwrap();
        let decorations = PotDecorations::new(
            Some(ItemStackTemplate::new(&vanilla_items::BRICK)),
            Some(ItemStackTemplate::new(&vanilla_items::ANGLER_POTTERY_SHERD)),
            Some(ItemStackTemplate::new(&vanilla_items::ARCHER_POTTERY_SHERD)),
            Some(ItemStackTemplate::new(
                &vanilla_items::ARMS_UP_POTTERY_SHERD,
            )),
        );
        pot.set_decorations(decorations.clone());
        pot.set_the_item(ItemStack::with_count(&vanilla_items::DIAMOND, 5));

        let behavior = BLOCK_BEHAVIORS.get_behavior(&vanilla_blocks::DECORATED_POT);
        let plain = behavior
            .get_clone_item_stack(
                &vanilla_blocks::DECORATED_POT,
                state,
                Some(Arc::clone(&block_entity)),
                false,
            )
            .unwrap();
        assert_eq!(plain.get(POT_DECORATIONS), Some(&decorations));
        assert!(
            plain
                .get(CONTAINER)
                .unwrap()
                .items()
                .iter()
                .all(Option::is_none)
        );

        let mut with_data = behavior
            .get_clone_item_stack(
                &vanilla_blocks::DECORATED_POT,
                state,
                Some(Arc::clone(&block_entity)),
                true,
            )
            .unwrap();
        add_block_data_to_item(block_entity.as_ref(), &mut with_data);
        assert!(
            with_data
                .get(vanilla_components::BLOCK_ENTITY_DATA)
                .is_none()
        );
        assert_eq!(with_data.get(POT_DECORATIONS), Some(&decorations));
        let stored = with_data.get(CONTAINER).unwrap().items()[0]
            .as_ref()
            .unwrap()
            .create();
        assert!(stored.is(&vanilla_items::DIAMOND));
        assert_eq!(stored.count(), 5);
    }
}
