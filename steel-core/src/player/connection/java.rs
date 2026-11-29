//! This module contains the `JavaConnection` struct, which is used to represent a connection to a Java client.
use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use steel_protocol::packet_reader::TCPNetworkDecoder;
use steel_protocol::packet_traits::{ClientPacket, CompressionInfo, EncodedPacket, ServerPacket};
use steel_protocol::packet_writer::TCPNetworkEncoder;
use steel_protocol::packets::common::{
    CDisconnect, CKeepAlive, CPongResponse, SClientInformation, SCustomPayload, SKeepAlive,
    SPingRequest,
};
use steel_protocol::packets::game::{
    CBundleDelimiter, CCommandSuggestions, ClientCommandAction, PlayerAction, PlayerCommandAction,
    ResourcePackAction, SAcceptTeleportation, SAttack, SBlockEntityTagQuery, SBundleItemSelected,
    SChangeDifficulty, SChangeGameMode, SChat, SChatAck, SChatCommand, SChatCommandSigned,
    SChatSessionUpdate, SChunkBatchReceived, SClientCommand, SClientTickEnd, SCommandSuggestion,
    SConfigurationAcknowledged, SContainerButtonClick, SContainerClick, SContainerClose,
    SContainerSlotStateChanged, SCookieResponse, SCustomClickAction, SDebugSubscriptionRequest,
    SEditBook, SEntityTagQuery, SInteract, SJigsawGenerate, SLockDifficulty, SMovePlayer,
    SMovePlayerPos, SMovePlayerPosRot, SMovePlayerRot, SMovePlayerStatusOnly, SMoveVehicle,
    SPaddleBoat, SPickItemFromBlock, SPickItemFromEntity, SPlaceRecipe, SPlayerAbilities,
    SPlayerAction, SPlayerCommand, SPlayerInput, SPlayerLoad, SPong, SPunch,
    SRecipeBookChangeSettings, SRecipeBookSeenRecipe, SRenameItem, SResourcePack, SSeenAdvancement,
    SSelectTrade, SSetBeacon, SSetCarriedItem, SSetCommandBlock, SSetCommandMinecart,
    SSetCreativeModeSlot, SSetGameRule, SSetJigsawBlock, SSetStructureBlock, SSetTestBlock,
    SSignUpdate, SSpectatorAction, STeleportToEntity, STestInstanceBlockAction, SUseItem,
    SUseItemOn,
};
use steel_utils::translations_registry::TRANSLATIONS;

use crate::command::{handle_client_request, sender::CommandSender};
use steel_protocol::utils::{ConnectionProtocol, PacketError, RawPacket};
use steel_registry::packets::play;
use steel_utils::locks::{AsyncMutex, SyncMutex};
use steel_utils::translations;
use text_components::content::Resolvable;
use text_components::custom::CustomData;
use text_components::resolving::TextResolutor;
use text_components::translation::TranslatedMessage;
use text_components::{Modifier, TextComponent, format::Color};
use tokio::io::{AsyncRead, AsyncWrite, BufReader, BufWriter};
use tokio::select;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, error::TryRecvError};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::player::connection::NetworkConnection;
use crate::player::connection::packet_budget::{PacketBudget, ViolationBudget};
use crate::player::{Player, PlayerSession};
use crate::server::Server;

/// Boxed read half of a Java client transport (a TCP socket or an in-memory pipe).
pub type JavaTransportRead = Box<dyn AsyncRead + Send + Unpin>;
/// Boxed write half of a Java client transport.
pub type JavaTransportWrite = Box<dyn AsyncWrite + Send + Unpin>;
/// Packet decoder over the read half of a Java client transport.
pub type JavaNetworkReader = TCPNetworkDecoder<BufReader<JavaTransportRead>>;
/// Shared Java socket writer.
pub type JavaNetworkWriter =
    Arc<AsyncMutex<Option<TCPNetworkEncoder<BufWriter<JavaTransportWrite>>>>>;

const DISCONNECT_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);
/// Size of the write buffer in front of the socket.
///
/// Matches the login-side transport: a batch of chunk packets must fit without
/// the buffer flushing on its own mid-batch.
#[cfg(test)]
const OUTBOUND_BUFFER_BYTES: usize = 64 * 1024;

/// Outbound packet queue message for Java connections.
pub enum OutboundPacket {
    /// Normal packet write that may be interrupted by connection shutdown.
    Packet(EncodedPacket),
    /// Final disconnect packet that is flushed on a bounded best-effort basis.
    Disconnect(EncodedPacket),
}

/// A decoded play packet whose handler runs in the server's inter-tick packet phase.
pub(crate) struct ScheduledPlayPacket(ScheduledPlayPacketKind);

/// Cross-player concurrency permitted for a scheduled packet handler.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScheduledPacketExecution {
    /// The handler may overlap handlers for other players, but never its own player lane.
    ///
    /// Shared mutations must be fully linearized by their resource locks, and the handler must
    /// tolerate cross-player execution order differing from packet submission order.
    PlayerLocal,
    /// The handler may overlap player-local work, but not another serialized handler. Serialized
    /// handlers start in global packet submission order.
    Serialized,
    /// The handler is a global submission-order barrier and must not overlap scheduled work.
    Exclusive,
}

enum ScheduledPlayPacketKind {
    AcceptTeleportation(SAcceptTeleportation),
    Attack(SAttack),
    Interact(SInteract),
    CustomPayload(SCustomPayload),
    Chat(Box<SChat>),
    ChatAck(SChatAck),
    ChatSessionUpdate(Box<SChatSessionUpdate>),
    ClientInformation(Box<SClientInformation>),
    ClientTickEnd,
    MovePlayer(SMovePlayer),
    MoveVehicle(SMoveVehicle),
    PlayerLoaded,
    ChatCommand(SChatCommand),
    CommandSuggestion(SCommandSuggestion),
    ContainerButtonClick(SContainerButtonClick),
    ContainerClick(Box<SContainerClick>),
    ContainerClose(SContainerClose),
    ContainerSlotStateChanged(SContainerSlotStateChanged),
    EditBook(Box<SEditBook>),
    SetCreativeModeSlot(Box<SSetCreativeModeSlot>),
    PlayerInput(SPlayerInput),
    PaddleBoat(SPaddleBoat),
    PlayerCommand(SPlayerCommand),
    PlayerAbilities(SPlayerAbilities),
    RenameItem(SRenameItem),
    UseItemOn(SUseItemOn),
    UseItem(SUseItem),
    SetBeacon(SSetBeacon),
    SetCarriedItem(SSetCarriedItem),
    Punch(SPunch),
    PlayerAction(SPlayerAction),
    PickItemFromBlock(SPickItemFromBlock),
    SignUpdate(Box<SSignUpdate>),
    SpectatorAction(SSpectatorAction),
    ClientCommand(SClientCommand),
    ChangeGameMode(SChangeGameMode),
    ChangeDifficulty(SChangeDifficulty),
    UpdateSelectedTab(SSeenAdvancement),
    BlockEntityTagQuery(SBlockEntityTagQuery),
    BundleItemSelected(SBundleItemSelected),
    ChatCommandSigned(Box<SChatCommandSigned>),
    ConfigurationAcknowledged(SConfigurationAcknowledged),
    CookieResponse(SCookieResponse),
    DebugSubscriptionRequest(SDebugSubscriptionRequest),
    EntityTagQuery(SEntityTagQuery),
    JigsawGenerate(SJigsawGenerate),
    LockDifficulty(SLockDifficulty),
    PickItemFromEntity(SPickItemFromEntity),
    PlaceRecipe(SPlaceRecipe),
    Pong(SPong),
    RecipeBookChangeSettings(SRecipeBookChangeSettings),
    RecipeBookSeenRecipe(SRecipeBookSeenRecipe),
    ResourcePack(SResourcePack),
    SelectTrade(SSelectTrade),
    SetCommandBlock(Box<SSetCommandBlock>),
    SetCommandMinecart(Box<SSetCommandMinecart>),
    SetGameRule(SSetGameRule),
    SetJigsawBlock(Box<SSetJigsawBlock>),
    SetStructureBlock(Box<SSetStructureBlock>),
    SetTestBlock(Box<SSetTestBlock>),
    TeleportToEntity(STeleportToEntity),
    TestInstanceBlockAction(Box<STestInstanceBlockAction>),
    CustomClickAction(Box<SCustomClickAction>),
}

enum ImmediatePlayPacket {
    KeepAlive(SKeepAlive),
    PingRequest(SPingRequest),
    ChunkBatchReceived(SChunkBatchReceived),
    Unknown(i32),
}

enum DecodedPlayPacket {
    Scheduled(ScheduledPlayPacket),
    Immediate(ImmediatePlayPacket),
}

impl ScheduledPlayPacket {
    /// Returns the static profiler label for this inbound play packet.
    #[expect(
        clippy::too_many_lines,
        reason = "exhaustive match assigns a zero-allocation profiler label to every scheduled play packet"
    )]
    pub(crate) const fn profiler_name(&self) -> &'static str {
        match self.0 {
            ScheduledPlayPacketKind::AcceptTeleportation(_) => "packet:accept_teleportation",
            ScheduledPlayPacketKind::Attack(_) => "packet:attack",
            ScheduledPlayPacketKind::Interact(_) => "packet:interact",
            ScheduledPlayPacketKind::CustomPayload(_) => "packet:custom_payload",
            ScheduledPlayPacketKind::Chat(_) => "packet:chat",
            ScheduledPlayPacketKind::ChatAck(_) => "packet:chat_ack",
            ScheduledPlayPacketKind::ChatSessionUpdate(_) => "packet:chat_session_update",
            ScheduledPlayPacketKind::ClientInformation(_) => "packet:client_information",
            ScheduledPlayPacketKind::ClientTickEnd => "packet:client_tick_end",
            ScheduledPlayPacketKind::MovePlayer(_) => "packet:move_player",
            ScheduledPlayPacketKind::MoveVehicle(_) => "packet:move_vehicle",
            ScheduledPlayPacketKind::PlayerLoaded => "packet:player_loaded",
            ScheduledPlayPacketKind::ChatCommand(_) => "packet:chat_command",
            ScheduledPlayPacketKind::CommandSuggestion(_) => "packet:command_suggestion",
            ScheduledPlayPacketKind::ContainerButtonClick(_) => "packet:container_button_click",
            ScheduledPlayPacketKind::ContainerClick(_) => "packet:container_click",
            ScheduledPlayPacketKind::ContainerClose(_) => "packet:container_close",
            ScheduledPlayPacketKind::ContainerSlotStateChanged(_) => {
                "packet:container_slot_state_changed"
            }
            ScheduledPlayPacketKind::EditBook(_) => "packet:edit_book",
            ScheduledPlayPacketKind::SetCreativeModeSlot(_) => "packet:set_creative_mode_slot",
            ScheduledPlayPacketKind::PlayerInput(_) => "packet:player_input",
            ScheduledPlayPacketKind::PaddleBoat(_) => "packet:paddle_boat",
            ScheduledPlayPacketKind::PlayerCommand(_) => "packet:player_command",
            ScheduledPlayPacketKind::PlayerAbilities(_) => "packet:player_abilities",
            ScheduledPlayPacketKind::RenameItem(_) => "packet:rename_item",
            ScheduledPlayPacketKind::UseItemOn(_) => "packet:use_item_on",
            ScheduledPlayPacketKind::UseItem(_) => "packet:use_item",
            ScheduledPlayPacketKind::SetBeacon(_) => "packet:set_beacon",
            ScheduledPlayPacketKind::SetCarriedItem(_) => "packet:set_carried_item",
            ScheduledPlayPacketKind::Punch(_) => "packet:punch",
            ScheduledPlayPacketKind::PlayerAction(_) => "packet:player_action",
            ScheduledPlayPacketKind::PickItemFromBlock(_) => "packet:pick_item_from_block",
            ScheduledPlayPacketKind::SignUpdate(_) => "packet:sign_update",
            ScheduledPlayPacketKind::SpectatorAction(_) => "packet:spectator_action",
            ScheduledPlayPacketKind::ClientCommand(_) => "packet:client_command",
            ScheduledPlayPacketKind::ChangeGameMode(_) => "packet:change_game_mode",
            ScheduledPlayPacketKind::ChangeDifficulty(_) => "packet:change_difficulty",
            ScheduledPlayPacketKind::UpdateSelectedTab(_) => "packet:update_selected_tab",
            ScheduledPlayPacketKind::BlockEntityTagQuery(_) => "packet:block_entity_tag_query",
            ScheduledPlayPacketKind::BundleItemSelected(_) => "packet:bundle_item_selected",
            ScheduledPlayPacketKind::ChatCommandSigned(_) => "packet:chat_command_signed",
            ScheduledPlayPacketKind::ConfigurationAcknowledged(_) => {
                "packet:configuration_acknowledged"
            }
            ScheduledPlayPacketKind::CookieResponse(_) => "packet:cookie_response",
            ScheduledPlayPacketKind::DebugSubscriptionRequest(_) => {
                "packet:debug_subscription_request"
            }
            ScheduledPlayPacketKind::EntityTagQuery(_) => "packet:entity_tag_query",
            ScheduledPlayPacketKind::JigsawGenerate(_) => "packet:jigsaw_generate",
            ScheduledPlayPacketKind::LockDifficulty(_) => "packet:lock_difficulty",
            ScheduledPlayPacketKind::PickItemFromEntity(_) => "packet:pick_item_from_entity",
            ScheduledPlayPacketKind::PlaceRecipe(_) => "packet:place_recipe",
            ScheduledPlayPacketKind::Pong(_) => "packet:pong",
            ScheduledPlayPacketKind::RecipeBookChangeSettings(_) => {
                "packet:recipe_book_change_settings"
            }
            ScheduledPlayPacketKind::RecipeBookSeenRecipe(_) => "packet:recipe_book_seen_recipe",
            ScheduledPlayPacketKind::ResourcePack(_) => "packet:resource_pack",
            ScheduledPlayPacketKind::SelectTrade(_) => "packet:select_trade",
            ScheduledPlayPacketKind::SetCommandBlock(_) => "packet:set_command_block",
            ScheduledPlayPacketKind::SetCommandMinecart(_) => "packet:set_command_minecart",
            ScheduledPlayPacketKind::SetGameRule(_) => "packet:set_game_rule",
            ScheduledPlayPacketKind::SetJigsawBlock(_) => "packet:set_jigsaw_block",
            ScheduledPlayPacketKind::SetStructureBlock(_) => "packet:set_structure_block",
            ScheduledPlayPacketKind::SetTestBlock(_) => "packet:set_test_block",
            ScheduledPlayPacketKind::TeleportToEntity(_) => "packet:teleport_to_entity",
            ScheduledPlayPacketKind::TestInstanceBlockAction(_) => {
                "packet:test_instance_block_action"
            }
            ScheduledPlayPacketKind::CustomClickAction(_) => "packet:custom_click_action",
        }
    }

    /// Returns whether this packet acknowledges target-world synchronization.
    pub(crate) const fn is_domain_handshake_packet(&self) -> bool {
        matches!(
            self.0,
            ScheduledPlayPacketKind::AcceptTeleportation(_) | ScheduledPlayPacketKind::PlayerLoaded
        )
    }

    /// Returns whether this is the death screen's one-shot respawn request.
    pub(crate) const fn is_perform_respawn(&self) -> bool {
        matches!(
            self.0,
            ScheduledPlayPacketKind::ClientCommand(SClientCommand {
                action: ClientCommandAction::PerformRespawn,
            })
        )
    }

    #[cfg(test)]
    pub(crate) const fn perform_respawn_for_test() -> Self {
        Self(ScheduledPlayPacketKind::ClientCommand(SClientCommand {
            action: ClientCommandAction::PerformRespawn,
        }))
    }

    /// Returns the handler's audited cross-player concurrency class.
    ///
    /// This match is intentionally exhaustive so every newly implemented packet requires an
    /// explicit concurrency decision.
    pub(crate) const fn execution(&self) -> ScheduledPacketExecution {
        match &self.0 {
            // These handlers touch player-owned state or use an individually linearizable shared
            // operation. The player lane preserves same-player order.
            ScheduledPlayPacketKind::ChatSessionUpdate(_)
            | ScheduledPlayPacketKind::ClientInformation(_)
            | ScheduledPlayPacketKind::ClientTickEnd
            | ScheduledPlayPacketKind::PlayerLoaded
            | ScheduledPlayPacketKind::ChatCommand(_)
            | ScheduledPlayPacketKind::CommandSuggestion(_)
            | ScheduledPlayPacketKind::ContainerClose(_)
            | ScheduledPlayPacketKind::SetCreativeModeSlot(_)
            | ScheduledPlayPacketKind::PlayerInput(_)
            | ScheduledPlayPacketKind::PaddleBoat(_)
            | ScheduledPlayPacketKind::PlayerAbilities(_)
            | ScheduledPlayPacketKind::SetCarriedItem(_)
            | ScheduledPlayPacketKind::Punch(_)
            | ScheduledPlayPacketKind::PickItemFromBlock(_)
            | ScheduledPlayPacketKind::ClientCommand(_)
            // Recipe book toggles only touch player-owned state.
            | ScheduledPlayPacketKind::RecipeBookChangeSettings(_)
            | ScheduledPlayPacketKind::RecipeBookSeenRecipe(_) => {
                ScheduledPacketExecution::PlayerLocal
            }
            ScheduledPlayPacketKind::PlayerCommand(packet) => match packet.action {
                PlayerCommandAction::StartSprinting
                | PlayerCommandAction::StopSprinting
                | PlayerCommandAction::StartFallFlying => ScheduledPacketExecution::PlayerLocal,
                PlayerCommandAction::LeaveBed => ScheduledPacketExecution::Serialized,
                // Vehicle jump charge and mount-inventory open span both rider and vehicle state,
                // so keep them exclusive against concurrent player-local work.
                PlayerCommandAction::StartRidingJump
                | PlayerCommandAction::StopRidingJump
                | PlayerCommandAction::OpenVehicleInventory => ScheduledPacketExecution::Exclusive,
            },
            ScheduledPlayPacketKind::PlayerAction(packet) => match packet.action {
                PlayerAction::AbortDestroyBlock | PlayerAction::SwapItemWithOffhand => {
                    ScheduledPacketExecution::PlayerLocal
                }
                PlayerAction::StartDestroyBlock
                | PlayerAction::ChangeDestroyDirection
                | PlayerAction::StopDestroyBlock
                | PlayerAction::DropAllItems
                | PlayerAction::DropItem => ScheduledPacketExecution::Serialized,
                // Active-use release may invoke item behavior and mutate inventory, while stab
                // spans independently locked targets; neither can overlap player-local work.
                PlayerAction::ReleaseUseItem | PlayerAction::Stab => {
                    ScheduledPacketExecution::Exclusive
                }
            },
            // Position, world, menu, chat, and domain mutations may overlap player-local work but
            // retain one global mutation order matching the packet submission order.
            ScheduledPlayPacketKind::AcceptTeleportation(_)
            | ScheduledPlayPacketKind::Chat(_)
            | ScheduledPlayPacketKind::ChatAck(_)
            | ScheduledPlayPacketKind::MovePlayer(_)
            | ScheduledPlayPacketKind::MoveVehicle(_)
            | ScheduledPlayPacketKind::ContainerClick(_)
            | ScheduledPlayPacketKind::RenameItem(_)
            | ScheduledPlayPacketKind::EditBook(_)
            | ScheduledPlayPacketKind::UseItemOn(_)
            | ScheduledPlayPacketKind::UseItem(_)
            | ScheduledPlayPacketKind::SignUpdate(_)
            | ScheduledPlayPacketKind::SpectatorAction(_)
            | ScheduledPlayPacketKind::ChangeGameMode(_)
            | ScheduledPlayPacketKind::ChangeDifficulty(_)
            | ScheduledPlayPacketKind::SetGameRule(_)
            | ScheduledPlayPacketKind::UpdateSelectedTab(_) => ScheduledPacketExecution::Serialized,
            // Combat spans source and target state, custom payloads have no constrained resource
            // contract, and the unimplemented menu handlers have no auditable transaction yet.
            ScheduledPlayPacketKind::Attack(_)
            | ScheduledPlayPacketKind::Interact(_)
            | ScheduledPlayPacketKind::CustomPayload(_)
            | ScheduledPlayPacketKind::ContainerButtonClick(_)
            | ScheduledPlayPacketKind::SetBeacon(_)
            | ScheduledPlayPacketKind::ContainerSlotStateChanged(_)
            | ScheduledPlayPacketKind::BlockEntityTagQuery(_)
            | ScheduledPlayPacketKind::BundleItemSelected(_)
            | ScheduledPlayPacketKind::ChatCommandSigned(_)
            | ScheduledPlayPacketKind::ConfigurationAcknowledged(_)
            | ScheduledPlayPacketKind::CookieResponse(_)
            | ScheduledPlayPacketKind::DebugSubscriptionRequest(_)
            | ScheduledPlayPacketKind::EntityTagQuery(_)
            | ScheduledPlayPacketKind::JigsawGenerate(_)
            | ScheduledPlayPacketKind::LockDifficulty(_)
            | ScheduledPlayPacketKind::PickItemFromEntity(_)
            | ScheduledPlayPacketKind::PlaceRecipe(_)
            | ScheduledPlayPacketKind::Pong(_)
            | ScheduledPlayPacketKind::ResourcePack(_)
            | ScheduledPlayPacketKind::SelectTrade(_)
            | ScheduledPlayPacketKind::SetCommandBlock(_)
            | ScheduledPlayPacketKind::SetCommandMinecart(_)
            | ScheduledPlayPacketKind::SetJigsawBlock(_)
            | ScheduledPlayPacketKind::SetStructureBlock(_)
            | ScheduledPlayPacketKind::SetTestBlock(_)
            | ScheduledPlayPacketKind::TeleportToEntity(_)
            | ScheduledPlayPacketKind::TestInstanceBlockAction(_)
            | ScheduledPlayPacketKind::CustomClickAction(_) => ScheduledPacketExecution::Exclusive,
        }
    }

    pub(crate) const fn can_process_before_join(&self) -> bool {
        matches!(
            &self.0,
            ScheduledPlayPacketKind::AcceptTeleportation(_)
                | ScheduledPlayPacketKind::ClientInformation(_)
                | ScheduledPlayPacketKind::ClientTickEnd
                | ScheduledPlayPacketKind::CustomPayload(_)
                | ScheduledPlayPacketKind::ChatAck(_)
                | ScheduledPlayPacketKind::ChatSessionUpdate(_)
                | ScheduledPlayPacketKind::PlayerLoaded
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "flat dispatch over every scheduled packet kind"
    )]
    pub(crate) fn handle(self, player: Arc<Player>, server: &Arc<Server>) {
        if !player.has_joined_world() && !self.can_process_before_join() {
            return;
        }

        match self.0 {
            ScheduledPlayPacketKind::AcceptTeleportation(packet) => {
                player.handle_accept_teleportation(packet);
            }
            ScheduledPlayPacketKind::Attack(packet) => player.handle_attack(packet),
            ScheduledPlayPacketKind::Interact(packet) => player.handle_interact(packet),
            ScheduledPlayPacketKind::CustomPayload(packet) => {
                player.handle_custom_payload(packet);
            }
            ScheduledPlayPacketKind::Chat(packet) => {
                player.handle_chat(*packet);
            }
            ScheduledPlayPacketKind::ChatAck(packet) => player.handle_chat_ack(packet),
            ScheduledPlayPacketKind::ChatSessionUpdate(packet) => {
                player.handle_chat_session_update(*packet);
            }
            ScheduledPlayPacketKind::ClientInformation(packet) => {
                player.handle_client_information(*packet);
            }
            ScheduledPlayPacketKind::ClientTickEnd => player.handle_client_tick_end(),
            ScheduledPlayPacketKind::MovePlayer(packet) => player.handle_move_player(packet),
            ScheduledPlayPacketKind::MoveVehicle(packet) => player.handle_move_vehicle(packet),
            ScheduledPlayPacketKind::PlayerLoaded => {
                if player.mark_client_loaded_from_network() {
                    player.send_inventory_to_remote();
                }
            }
            ScheduledPlayPacketKind::ChatCommand(packet) => {
                player.reset_last_action_time();
                if server
                    .submit_command(CommandSender::Player(Arc::clone(&player)), packet.command)
                    .is_err()
                {
                    player.send_message(
                        &TextComponent::const_plain("Command queue is full").color(Color::Red),
                    );
                }
                player.detect_command_rate_spam();
            }
            ScheduledPlayPacketKind::CommandSuggestion(packet) => {
                if server
                    .submit_command_suggestions(Arc::clone(&player), packet.id, packet.command)
                    .is_err()
                {
                    player.send_packet(CCommandSuggestions::new(packet.id, 0, 0, Vec::new()));
                }
            }
            ScheduledPlayPacketKind::ContainerButtonClick(packet) => {
                player.handle_container_button_click(packet);
            }
            ScheduledPlayPacketKind::SetBeacon(packet) => {
                player.handle_set_beacon_packet(packet);
            }
            ScheduledPlayPacketKind::ContainerClick(packet) => {
                player.handle_container_click(*packet);
            }
            ScheduledPlayPacketKind::ContainerClose(packet) => {
                player.handle_container_close(packet);
            }
            ScheduledPlayPacketKind::ContainerSlotStateChanged(packet) => {
                player.handle_container_slot_state_changed(packet);
            }
            ScheduledPlayPacketKind::SetCreativeModeSlot(packet) => {
                player.handle_set_creative_mode_slot(*packet);
            }
            ScheduledPlayPacketKind::PlayerInput(packet) => player.handle_player_input(packet),
            ScheduledPlayPacketKind::PaddleBoat(packet) => player.handle_paddle_boat(packet),
            ScheduledPlayPacketKind::PlayerCommand(packet) => {
                player.handle_player_command(packet);
            }
            ScheduledPlayPacketKind::PlayerAbilities(packet) => {
                player.handle_player_abilities(packet);
            }
            ScheduledPlayPacketKind::RenameItem(packet) => player.handle_rename_item(packet),
            ScheduledPlayPacketKind::EditBook(packet) => player.handle_edit_book(*packet),
            ScheduledPlayPacketKind::UseItemOn(packet) => player.handle_use_item_on(packet),
            ScheduledPlayPacketKind::UseItem(packet) => player.handle_use_item(packet),
            ScheduledPlayPacketKind::SetCarriedItem(packet) => {
                player.handle_set_carried_item(packet);
            }
            ScheduledPlayPacketKind::Punch(packet) => player.handle_punch(&packet),
            ScheduledPlayPacketKind::PlayerAction(packet) => {
                player.handle_player_action(packet);
            }
            ScheduledPlayPacketKind::PickItemFromBlock(packet) => {
                player.handle_pick_item_from_block(packet);
            }
            ScheduledPlayPacketKind::SignUpdate(packet) => player.handle_sign_update(*packet),
            ScheduledPlayPacketKind::SpectatorAction(packet) => {
                player.handle_spectator_action(packet);
            }
            ScheduledPlayPacketKind::ClientCommand(packet) => {
                player.handle_client_command(packet.action);
            }
            ScheduledPlayPacketKind::ChangeGameMode(packet) => {
                handle_client_request(&player, server, packet.gamemode);
            }
            ScheduledPlayPacketKind::ChangeDifficulty(packet) => {
                player.handle_change_difficulty(packet.difficulty);
            }
            ScheduledPlayPacketKind::UpdateSelectedTab(packet) => {
                player.handle_seen_advancement(packet);
            }
            ScheduledPlayPacketKind::BlockEntityTagQuery(packet) => {
                player.handle_block_entity_tag_query(packet);
            }
            ScheduledPlayPacketKind::BundleItemSelected(packet) => {
                player.handle_bundle_item_selected(packet);
            }
            ScheduledPlayPacketKind::ChatCommandSigned(packet) => {
                // Vanilla `handleChatCommand` runs signed and unsigned commands
                // through the same dispatcher; the signature chain only feeds
                // chat reporting, which Steel does not model. The command text is
                // identical, so it is executed here the same way.
                player.reset_last_action_time();
                if server
                    .submit_command(CommandSender::Player(Arc::clone(&player)), packet.command)
                    .is_err()
                {
                    player.send_message(
                        &TextComponent::const_plain("Command queue is full").color(Color::Red),
                    );
                }
                player.detect_command_rate_spam();
            }
            ScheduledPlayPacketKind::ConfigurationAcknowledged(_packet) => {
                player.handle_configuration_acknowledged();
            }
            ScheduledPlayPacketKind::CookieResponse(packet) => {
                player.handle_cookie_response(packet);
            }
            ScheduledPlayPacketKind::DebugSubscriptionRequest(packet) => {
                player.handle_debug_subscription_request(packet);
            }
            ScheduledPlayPacketKind::EntityTagQuery(packet) => {
                player.handle_entity_tag_query(packet);
            }
            ScheduledPlayPacketKind::JigsawGenerate(packet) => {
                player.handle_jigsaw_generate(packet);
            }
            ScheduledPlayPacketKind::LockDifficulty(packet) => {
                player.handle_lock_difficulty(packet);
            }
            ScheduledPlayPacketKind::PickItemFromEntity(packet) => {
                player.handle_pick_item_from_entity(packet);
            }
            ScheduledPlayPacketKind::PlaceRecipe(packet) => {
                player.handle_place_recipe(packet);
            }
            ScheduledPlayPacketKind::Pong(packet) => {
                player.handle_pong(packet.id);
            }
            ScheduledPlayPacketKind::RecipeBookChangeSettings(packet) => {
                player.handle_recipe_book_change_settings(packet);
            }
            ScheduledPlayPacketKind::RecipeBookSeenRecipe(packet) => {
                player.handle_recipe_book_seen_recipe(packet);
            }
            ScheduledPlayPacketKind::ResourcePack(packet) => {
                // Vanilla `ServerCommonPacketListenerImpl.handleResourcePackResponse`
                // only reacts to `DECLINED` when the server requires a pack.
                let declined = packet.decoded_action() == Some(ResourcePackAction::Declined);
                let required = player
                    .try_server()
                    .and_then(|server| {
                        server
                            .config
                            .resource_pack
                            .as_ref()
                            .map(|pack| pack.required)
                    })
                    .unwrap_or(false);
                if declined && required {
                    log::info!(
                        "Disconnecting {} due to resource pack {} rejection",
                        player.gameprofile.name(),
                        packet.id
                    );
                    player.disconnect(TextComponent::translated(TranslatedMessage {
                        key: "multiplayer.requiredTexturePrompt.disconnect".into(),
                        fallback: None,
                        args: None,
                    }));
                }
            }
            ScheduledPlayPacketKind::SelectTrade(packet) => {
                player.handle_select_trade(packet);
            }
            ScheduledPlayPacketKind::SetCommandBlock(packet) => {
                player.handle_set_command_block(*packet);
            }
            ScheduledPlayPacketKind::SetCommandMinecart(packet) => {
                player.handle_set_command_minecart(*packet);
            }
            ScheduledPlayPacketKind::SetGameRule(packet) => player.handle_set_game_rule(packet),
            ScheduledPlayPacketKind::SetJigsawBlock(packet) => {
                player.handle_set_jigsaw_block(*packet);
            }
            ScheduledPlayPacketKind::SetStructureBlock(packet) => {
                player.handle_set_structure_block(*packet);
            }
            ScheduledPlayPacketKind::SetTestBlock(packet) => {
                player.handle_set_test_block(*packet);
            }
            ScheduledPlayPacketKind::TeleportToEntity(packet) => {
                player.handle_teleport_to_entity(packet);
            }
            ScheduledPlayPacketKind::TestInstanceBlockAction(packet) => {
                player.handle_test_instance_block_action(*packet);
            }
            ScheduledPlayPacketKind::CustomClickAction(packet) => {
                player.handle_custom_click_action(*packet);
            }
        }
    }
}

/// Builder for creating packet bundles.
///
/// Used with [`JavaConnection::send_bundle`] to send multiple packets atomically.
pub struct BundleBuilder {
    packets: Vec<EncodedPacket>,
    compression: Option<CompressionInfo>,
}

impl BundleBuilder {
    /// Creates a new `BundleBuilder` with the given compression settings.
    #[must_use]
    pub const fn new(compression: Option<CompressionInfo>) -> Self {
        Self {
            packets: Vec::new(),
            compression,
        }
    }

    /// Adds a packet to the bundle.
    ///
    /// # Panics
    /// Panics if the packet fails to encode.
    pub fn add<P: ClientPacket>(&mut self, packet: P) {
        let encoded = EncodedPacket::from_bare(packet, self.compression, ConnectionProtocol::Play)
            .expect("Failed to encode packet");
        self.packets.push(encoded);
    }

    /// Consumes the builder and returns the collected encoded packets.
    #[must_use]
    pub fn into_packets(self) -> Vec<EncodedPacket> {
        self.packets
    }
}

#[expect(
    clippy::struct_field_names,
    reason = "alive_ prefix is intentional to group related keep-alive fields"
)]
struct KeepAliveTracker {
    alive_time: u64,
    alive_pending: bool,
    alive_id: u64,
}

/// A connection to a Java client.
pub struct JavaConnection {
    outgoing_packets: UnboundedSender<OutboundPacket>,
    cancel_token: CancellationToken,
    compression: Option<CompressionInfo>,
    network_writer: JavaNetworkWriter,
    id: u64,

    session: Arc<PlayerSession>,
    keep_alive_tracker: SyncMutex<KeepAliveTracker>,
    latency: SyncMutex<u32>,
}

impl JavaConnection {
    /// Creates a new `JavaConnection`.
    pub const fn new(
        outgoing_packets: UnboundedSender<OutboundPacket>,
        cancel_token: CancellationToken,
        compression: Option<CompressionInfo>,
        network_writer: JavaNetworkWriter,
        id: u64,
        session: Arc<PlayerSession>,
    ) -> Self {
        Self {
            outgoing_packets,
            cancel_token,
            compression,
            network_writer,
            id,
            session,
            keep_alive_tracker: SyncMutex::new(KeepAliveTracker {
                alive_time: 0,
                alive_pending: false,
                alive_id: 0,
            }),
            latency: SyncMutex::new(0),
        }
    }

    async fn write_packet_batch(&self, packets: &[EncodedPacket]) -> Result<(), PacketError> {
        let mut network_writer = self.network_writer.lock().await;
        let Some(network_writer) = network_writer.as_mut() else {
            return Err(PacketError::ConnectionClosed);
        };
        for packet in packets {
            network_writer.write_packet_buffered(packet).await?;
        }
        network_writer.flush().await
    }

    async fn finish_disconnect(&self, disconnect_packet: Option<EncodedPacket>) {
        let finish = async {
            let Some(mut network_writer) = self.network_writer.lock().await.take() else {
                return Ok(());
            };
            let Some(packet) = disconnect_packet else {
                return Ok(());
            };
            network_writer.write_packet(&packet).await
        };

        match timeout(DISCONNECT_FLUSH_TIMEOUT, finish).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log::debug!(
                "Best-effort disconnect write for client {} failed: {error}",
                self.id
            ),
            Err(_) => log::debug!(
                "Best-effort disconnect write for client {} timed out",
                self.id
            ),
        }
    }

    /// Ticks the connection.
    pub fn tick(&self) {
        self.keep_connection_alive();
    }

    fn keep_connection_alive(&self) {
        let mut tracker = self.keep_alive_tracker.lock();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("System time before UNIX EPOCH")
            .as_millis() as u64;

        if now - tracker.alive_time >= 15000 {
            if tracker.alive_pending {
                self.disconnect(translations::DISCONNECT_TIMEOUT.msg());
            } else {
                tracker.alive_pending = true;
                tracker.alive_id = now;
                tracker.alive_time = now;
                self.send_packet(CKeepAlive::new(tracker.alive_id as i64));
            }
        }
    }

    /// Handles a keep alive packet.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "latency saturates at u32::MAX ms (~49 days), which is unreachable in practice"
    )]
    fn handle_keep_alive(&self, packet: SKeepAlive) {
        let mut tracker = self.keep_alive_tracker.lock();
        if tracker.alive_pending && packet.id as u64 == tracker.alive_id {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("System time before UNIX EPOCH")
                .as_millis() as u64;

            let time = now.saturating_sub(tracker.alive_time) as u32;
            tracker.alive_pending = false;
            drop(tracker);
            let mut latency = self.latency.lock();
            *latency = (*latency * 3 + time) / 4;
        } else {
            self.disconnect(translations::DISCONNECT_TIMEOUT.msg());
        }
    }

    /// Returns the current latency in milliseconds.
    /// This is a smoothed average calculated from keep-alive round-trip times.
    #[must_use]
    pub fn latency(&self) -> i32 {
        *self.latency.lock() as i32
    }

    /// Disconnects the client.
    pub fn disconnect(&self, reason: impl Into<TextComponent>) {
        let packet = match EncodedPacket::from_bare(
            CDisconnect::new(&reason.into(), self),
            self.compression,
            ConnectionProtocol::Play,
        ) {
            Ok(packet) => packet,
            Err(err) => {
                log::warn!(
                    "Failed to encode disconnect packet for client {}: {err}",
                    self.id
                );
                self.close();
                return;
            }
        };
        if self
            .outgoing_packets
            .send(OutboundPacket::Disconnect(packet))
            .is_err()
        {
            self.close();
            return;
        }
        self.close();
    }

    /// Sends a packet to the client.
    ///
    /// # Panics
    /// - If the packet fails to be encoded.
    /// - If the packet fails to be sent through the channel.
    pub fn send_packet<P: ClientPacket>(&self, packet: P) {
        let packet = EncodedPacket::from_bare(packet, self.compression, ConnectionProtocol::Play)
            .expect("Failed to encode packet");
        if self
            .outgoing_packets
            .send(OutboundPacket::Packet(packet))
            .is_err()
        {
            self.close();
        }
    }

    /// Sends an encoded packet to the client.
    ///
    /// # Panics
    /// - If the packet fails to be sent through the channel.
    pub fn send_encoded_packet(&self, packet: EncodedPacket) {
        if self
            .outgoing_packets
            .send(OutboundPacket::Packet(packet))
            .is_err()
        {
            self.close();
        }
    }

    /// Closes the connection.
    pub fn close(&self) {
        self.cancel_token.cancel();
    }

    /// Returns whether the connection is closed.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// Waits for the connection to be closed.
    pub async fn wait_for_close(&self) {
        self.cancel_token.cancelled().await;
    }

    const fn can_process_before_join(packet_id: i32) -> bool {
        matches!(
            packet_id,
            play::S_ACCEPT_TELEPORTATION
                | play::S_KEEP_ALIVE
                | play::S_PING_REQUEST
                | play::S_CLIENT_INFORMATION
                | play::S_CUSTOM_PAYLOAD
                | play::S_CHUNK_BATCH_RECEIVED
                | play::S_CHAT_SESSION_UPDATE
                | play::S_CHAT_ACK
                | play::S_CLIENT_TICK_END
                | play::S_PLAYER_LOADED
        )
    }

    const fn can_process_during_domain_handshake(packet_id: i32) -> bool {
        matches!(
            packet_id,
            play::S_ACCEPT_TELEPORTATION | play::S_CHUNK_BATCH_RECEIVED | play::S_PLAYER_LOADED
        )
    }

    /// Decodes and dispatches one packet received from the client.
    fn process_packet(
        &self,
        packet: RawPacket,
        player: Arc<Player>,
        server: &Server,
    ) -> Result<(), PacketError> {
        if !player.has_joined_world() && !Self::can_process_before_join(packet.id) {
            return Ok(());
        }

        let payload_bytes = packet.payload().len();
        let Some(packet) = Self::decode_domain_gated_packet(packet, &player)? else {
            return Ok(());
        };

        match packet {
            DecodedPlayPacket::Scheduled(packet) => {
                server.schedule_play_packet(player, packet, payload_bytes);
            }
            DecodedPlayPacket::Immediate(packet) => {
                self.handle_immediate_packet(packet);
            }
        }
        Ok(())
    }

    fn decode_domain_gated_packet(
        packet: RawPacket,
        player: &Player,
    ) -> Result<Option<DecodedPlayPacket>, PacketError> {
        let maintenance_packet = matches!(packet.id, play::S_KEEP_ALIVE | play::S_PING_REQUEST);
        let handshake_packet = Self::can_process_during_domain_handshake(packet.id);
        if packet.id == play::S_CLIENT_COMMAND {
            let decoded = Self::decode_play_packet(packet)?;
            let perform_respawn = matches!(
                &decoded,
                DecodedPlayPacket::Scheduled(packet) if packet.is_perform_respawn()
            );
            if player.gate_domain_switch_packet(false, perform_respawn) {
                return Ok(Some(decoded));
            }
            return Ok(None);
        }

        if !maintenance_packet && !player.gate_domain_switch_packet(handshake_packet, false) {
            return Ok(None);
        }

        Self::decode_play_packet(packet).map(Some)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "single match decode over all implemented play packets keeps protocol routing auditable"
    )]
    fn decode_play_packet(packet: RawPacket) -> Result<DecodedPlayPacket, PacketError> {
        let data = &mut Cursor::new(packet.payload());
        let scheduled = |packet| DecodedPlayPacket::Scheduled(ScheduledPlayPacket(packet));

        Ok(match packet.id {
            play::S_ACCEPT_TELEPORTATION => {
                scheduled(ScheduledPlayPacketKind::AcceptTeleportation(
                    SAcceptTeleportation::read_packet(data)?,
                ))
            }
            play::S_ATTACK => {
                scheduled(ScheduledPlayPacketKind::Attack(SAttack::read_packet(data)?))
            }
            play::S_INTERACT => scheduled(ScheduledPlayPacketKind::Interact(
                SInteract::read_packet(data)?,
            )),
            play::S_CUSTOM_PAYLOAD => scheduled(ScheduledPlayPacketKind::CustomPayload(
                SCustomPayload::read_packet(data)?,
            )),
            play::S_CHAT => scheduled(ScheduledPlayPacketKind::Chat(Box::new(SChat::read_packet(
                data,
            )?))),
            play::S_CHAT_SESSION_UPDATE => scheduled(ScheduledPlayPacketKind::ChatSessionUpdate(
                Box::new(SChatSessionUpdate::read_packet(data)?),
            )),
            play::S_CHAT_ACK => scheduled(ScheduledPlayPacketKind::ChatAck(SChatAck::read_packet(
                data,
            )?)),
            play::S_CLIENT_INFORMATION => scheduled(ScheduledPlayPacketKind::ClientInformation(
                Box::new(SClientInformation::read_packet(data)?),
            )),
            play::S_CLIENT_TICK_END => {
                let _ = SClientTickEnd::read_packet(data)?;
                scheduled(ScheduledPlayPacketKind::ClientTickEnd)
            }
            play::S_CHUNK_BATCH_RECEIVED => DecodedPlayPacket::Immediate(
                ImmediatePlayPacket::ChunkBatchReceived(SChunkBatchReceived::read_packet(data)?),
            ),
            play::S_KEEP_ALIVE => DecodedPlayPacket::Immediate(ImmediatePlayPacket::KeepAlive(
                SKeepAlive::read_packet(data)?,
            )),
            play::S_MOVE_PLAYER_POS => scheduled(ScheduledPlayPacketKind::MovePlayer(
                SMovePlayerPos::read_packet(data)?.into(),
            )),
            play::S_MOVE_PLAYER_POS_ROT => scheduled(ScheduledPlayPacketKind::MovePlayer(
                SMovePlayerPosRot::read_packet(data)?.into(),
            )),
            play::S_MOVE_PLAYER_ROT => scheduled(ScheduledPlayPacketKind::MovePlayer(
                SMovePlayerRot::read_packet(data)?.into(),
            )),
            play::S_MOVE_PLAYER_STATUS_ONLY => scheduled(ScheduledPlayPacketKind::MovePlayer(
                SMovePlayerStatusOnly::read_packet(data)?.into(),
            )),
            play::S_MOVE_VEHICLE => scheduled(ScheduledPlayPacketKind::MoveVehicle(
                SMoveVehicle::read_packet(data)?,
            )),
            play::S_PLAYER_LOADED => {
                let _ = SPlayerLoad::read_packet(data)?;
                scheduled(ScheduledPlayPacketKind::PlayerLoaded)
            }
            play::S_CHAT_COMMAND => scheduled(ScheduledPlayPacketKind::ChatCommand(
                SChatCommand::read_packet(data)?,
            )),
            play::S_COMMAND_SUGGESTION => scheduled(ScheduledPlayPacketKind::CommandSuggestion(
                SCommandSuggestion::read_packet(data)?,
            )),
            play::S_CONTAINER_BUTTON_CLICK => {
                scheduled(ScheduledPlayPacketKind::ContainerButtonClick(
                    SContainerButtonClick::read_packet(data)?,
                ))
            }
            play::S_CONTAINER_CLICK => scheduled(ScheduledPlayPacketKind::ContainerClick(
                Box::new(SContainerClick::read_packet(data)?),
            )),
            play::S_CONTAINER_CLOSE => scheduled(ScheduledPlayPacketKind::ContainerClose(
                SContainerClose::read_packet(data)?,
            )),
            play::S_COOKIE_RESPONSE => scheduled(ScheduledPlayPacketKind::CookieResponse(
                SCookieResponse::read_packet(data)?,
            )),
            play::S_CONTAINER_SLOT_STATE_CHANGED => {
                scheduled(ScheduledPlayPacketKind::ContainerSlotStateChanged(
                    SContainerSlotStateChanged::read_packet(data)?,
                ))
            }
            play::S_EDIT_BOOK => scheduled(ScheduledPlayPacketKind::EditBook(Box::new(
                SEditBook::read_packet(data)?,
            ))),
            play::S_SET_CREATIVE_MODE_SLOT => {
                scheduled(ScheduledPlayPacketKind::SetCreativeModeSlot(Box::new(
                    SSetCreativeModeSlot::read_packet(data)?,
                )))
            }
            play::S_SET_BEACON => scheduled(ScheduledPlayPacketKind::SetBeacon(
                SSetBeacon::read_packet(data)?,
            )),
            play::S_PLAYER_INPUT => scheduled(ScheduledPlayPacketKind::PlayerInput(
                SPlayerInput::read_packet(data)?,
            )),
            play::S_PADDLE_BOAT => scheduled(ScheduledPlayPacketKind::PaddleBoat(
                SPaddleBoat::read_packet(data)?,
            )),
            play::S_PLAYER_COMMAND => scheduled(ScheduledPlayPacketKind::PlayerCommand(
                SPlayerCommand::read_packet(data)?,
            )),
            play::S_PLAYER_ABILITIES => scheduled(ScheduledPlayPacketKind::PlayerAbilities(
                SPlayerAbilities::read_packet(data)?,
            )),
            play::S_RENAME_ITEM => scheduled(ScheduledPlayPacketKind::RenameItem(
                SRenameItem::read_packet(data)?,
            )),
            play::S_USE_ITEM_ON => scheduled(ScheduledPlayPacketKind::UseItemOn(
                SUseItemOn::read_packet(data)?,
            )),
            play::S_USE_ITEM => scheduled(ScheduledPlayPacketKind::UseItem(SUseItem::read_packet(
                data,
            )?)),
            play::S_SET_CARRIED_ITEM => scheduled(ScheduledPlayPacketKind::SetCarriedItem(
                SSetCarriedItem::read_packet(data)?,
            )),
            play::S_PUNCH => scheduled(ScheduledPlayPacketKind::Punch(SPunch::read_packet(data)?)),
            play::S_PLAYER_ACTION => scheduled(ScheduledPlayPacketKind::PlayerAction(
                SPlayerAction::read_packet(data)?,
            )),
            play::S_PICK_ITEM_FROM_BLOCK => scheduled(ScheduledPlayPacketKind::PickItemFromBlock(
                SPickItemFromBlock::read_packet(data)?,
            )),
            play::S_SIGN_UPDATE => scheduled(ScheduledPlayPacketKind::SignUpdate(Box::new(
                SSignUpdate::read_packet(data)?,
            ))),
            play::S_SPECTATOR_ACTION => scheduled(ScheduledPlayPacketKind::SpectatorAction(
                SSpectatorAction::read_packet(data)?,
            )),
            play::S_CLIENT_COMMAND => scheduled(ScheduledPlayPacketKind::ClientCommand(
                SClientCommand::read_packet(data)?,
            )),
            play::S_PING_REQUEST => DecodedPlayPacket::Immediate(ImmediatePlayPacket::PingRequest(
                SPingRequest::read_packet(data)?,
            )),
            play::S_CHANGE_GAME_MODE => scheduled(ScheduledPlayPacketKind::ChangeGameMode(
                SChangeGameMode::read_packet(data)?,
            )),
            play::S_CHANGE_DIFFICULTY => scheduled(ScheduledPlayPacketKind::ChangeDifficulty(
                SChangeDifficulty::read_packet(data)?,
            )),
            play::S_SEEN_ADVANCEMENTS => scheduled(ScheduledPlayPacketKind::UpdateSelectedTab(
                SSeenAdvancement::read_packet(data)?,
            )),
            play::S_BLOCK_ENTITY_TAG_QUERY => {
                scheduled(ScheduledPlayPacketKind::BlockEntityTagQuery(
                    SBlockEntityTagQuery::read_packet(data)?,
                ))
            }
            play::S_BUNDLE_ITEM_SELECTED => scheduled(ScheduledPlayPacketKind::BundleItemSelected(
                SBundleItemSelected::read_packet(data)?,
            )),
            play::S_CHAT_COMMAND_SIGNED => scheduled(ScheduledPlayPacketKind::ChatCommandSigned(
                Box::new(SChatCommandSigned::read_packet(data)?),
            )),
            play::S_CONFIGURATION_ACKNOWLEDGED => {
                scheduled(ScheduledPlayPacketKind::ConfigurationAcknowledged(
                    SConfigurationAcknowledged::read_packet(data)?,
                ))
            }
            play::S_DEBUG_SUBSCRIPTION_REQUEST => {
                scheduled(ScheduledPlayPacketKind::DebugSubscriptionRequest(
                    SDebugSubscriptionRequest::read_packet(data)?,
                ))
            }
            play::S_ENTITY_TAG_QUERY => scheduled(ScheduledPlayPacketKind::EntityTagQuery(
                SEntityTagQuery::read_packet(data)?,
            )),
            play::S_JIGSAW_GENERATE => scheduled(ScheduledPlayPacketKind::JigsawGenerate(
                SJigsawGenerate::read_packet(data)?,
            )),
            play::S_LOCK_DIFFICULTY => scheduled(ScheduledPlayPacketKind::LockDifficulty(
                SLockDifficulty::read_packet(data)?,
            )),
            play::S_PICK_ITEM_FROM_ENTITY => {
                scheduled(ScheduledPlayPacketKind::PickItemFromEntity(
                    SPickItemFromEntity::read_packet(data)?,
                ))
            }
            play::S_PLACE_RECIPE => scheduled(ScheduledPlayPacketKind::PlaceRecipe(
                SPlaceRecipe::read_packet(data)?,
            )),
            play::S_PONG => scheduled(ScheduledPlayPacketKind::Pong(SPong::read_packet(data)?)),
            play::S_RECIPE_BOOK_CHANGE_SETTINGS => {
                scheduled(ScheduledPlayPacketKind::RecipeBookChangeSettings(
                    SRecipeBookChangeSettings::read_packet(data)?,
                ))
            }
            play::S_RECIPE_BOOK_SEEN_RECIPE => {
                scheduled(ScheduledPlayPacketKind::RecipeBookSeenRecipe(
                    SRecipeBookSeenRecipe::read_packet(data)?,
                ))
            }
            play::S_RESOURCE_PACK => scheduled(ScheduledPlayPacketKind::ResourcePack(
                SResourcePack::read_packet(data)?,
            )),
            play::S_SELECT_TRADE => scheduled(ScheduledPlayPacketKind::SelectTrade(
                SSelectTrade::read_packet(data)?,
            )),
            play::S_SET_COMMAND_BLOCK => scheduled(ScheduledPlayPacketKind::SetCommandBlock(
                Box::new(SSetCommandBlock::read_packet(data)?),
            )),
            play::S_SET_COMMAND_MINECART => scheduled(ScheduledPlayPacketKind::SetCommandMinecart(
                Box::new(SSetCommandMinecart::read_packet(data)?),
            )),
            play::S_SET_GAME_RULE => scheduled(ScheduledPlayPacketKind::SetGameRule(
                SSetGameRule::read_packet(data)?,
            )),
            play::S_SET_JIGSAW_BLOCK => scheduled(ScheduledPlayPacketKind::SetJigsawBlock(
                Box::new(SSetJigsawBlock::read_packet(data)?),
            )),
            play::S_SET_STRUCTURE_BLOCK => scheduled(ScheduledPlayPacketKind::SetStructureBlock(
                Box::new(SSetStructureBlock::read_packet(data)?),
            )),
            play::S_SET_TEST_BLOCK => scheduled(ScheduledPlayPacketKind::SetTestBlock(Box::new(
                SSetTestBlock::read_packet(data)?,
            ))),
            play::S_TELEPORT_TO_ENTITY => scheduled(ScheduledPlayPacketKind::TeleportToEntity(
                STeleportToEntity::read_packet(data)?,
            )),
            play::S_TEST_INSTANCE_BLOCK_ACTION => {
                scheduled(ScheduledPlayPacketKind::TestInstanceBlockAction(Box::new(
                    STestInstanceBlockAction::read_packet(data)?,
                )))
            }
            play::S_CUSTOM_CLICK_ACTION => scheduled(ScheduledPlayPacketKind::CustomClickAction(
                Box::new(SCustomClickAction::read_packet(data)?),
            )),
            id => DecodedPlayPacket::Immediate(ImmediatePlayPacket::Unknown(id)),
        })
    }

    fn handle_immediate_packet(&self, packet: ImmediatePlayPacket) {
        match packet {
            ImmediatePlayPacket::KeepAlive(packet) => self.handle_keep_alive(packet),
            ImmediatePlayPacket::PingRequest(packet) => {
                self.send_packet(CPongResponse::new(packet.time));
            }
            ImmediatePlayPacket::ChunkBatchReceived(packet) => {
                self.session
                    .chunk_sender()
                    .lock()
                    .on_chunk_batch_received_by_client(packet.desired_chunks_per_tick);
            }
            ImmediatePlayPacket::Unknown(id) => log::info!("play packet id {id} is not known"),
        }
    }

    /// Listens for packets from the client.
    ///
    /// Every inbound packet passes through a [`PacketBudget`] first, so a client
    /// that floods the server — millions of book edits, container clicks, or
    /// oversized custom payloads — is throttled and then disconnected instead of
    /// queuing unbounded work on the game loop. Malformed packets go through a
    /// [`ViolationBudget`]: a couple of transient failures are tolerated, but a
    /// peer that keeps sending garbage is closed, exactly like vanilla's
    /// `DecoderException` path.
    pub async fn listener(&self, mut reader: JavaNetworkReader, server: Arc<Server>) {
        let mut budget = PacketBudget::with_packet_limit(server.config.rate_limit);
        let mut violations = ViolationBudget::default();
        loop {
            select! {
                () = self.wait_for_close() => {
                    break;
                }
                packet = reader.get_raw_packet() => {
                    match packet {
                        Ok(packet) => {
                            let payload_bytes = packet.payload().len();
                            let admission = budget.admit(payload_bytes);
                            if !admission.is_allowed() {
                                // The packet is discarded before decoding: no
                                // allocation, no dispatch, no game-loop work.
                                if admission.exceeds_drop_threshold() {
                                    log::warn!(
                                        "Closing connection {} for exceeding the inbound packet budget",
                                        self.id
                                    );
                                    self.close();
                                    break;
                                }
                                continue;
                            }

                            if let Some(player) = self.session.current_player()
                                && let Err(err) = self.process_packet(packet, player, &server) {
                                log::warn!(
                                    "Rejected packet from client {}: {err}",
                                    self.id
                                );
                                if violations.record() {
                                    log::warn!(
                                        "Closing connection {} after {} malformed packets",
                                        self.id,
                                        violations.count()
                                    );
                                    self.close();
                                    break;
                                }
                            }
                        }
                        Err(err) => {
                            log::debug!("Failed to get raw packet from client {}: {err}", self.id);
                            self.close();
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Sends packets to the client.
    ///
    pub async fn sender(&self, mut sender_recv: UnboundedReceiver<OutboundPacket>) {
        // Coalesce immediately available outbound packets into a single buffered
        // flush so bursty game ticks (entity sync, block deltas, chunk batches)
        // avoid one socket syscall and writer lock per packet.
        const MAX_OUTBOUND_BATCH: usize = 64;
        let mut batch = Vec::with_capacity(MAX_OUTBOUND_BATCH);

        let disconnect_packet = loop {
            select! {
                biased;
                () = self.wait_for_close() => {
                    break Self::take_queued_disconnect(&mut sender_recv);
                }
                outbound = sender_recv.recv() => {
                    let Some(outbound) = outbound else {
                        self.close();
                        break None;
                    };

                    let first_packet = match outbound {
                        OutboundPacket::Packet(packet) => packet,
                        OutboundPacket::Disconnect(packet) => {
                            self.close();
                            break Some(packet);
                        }
                    };

                    batch.clear();
                    batch.push(first_packet);
                    let mut pending_disconnect = None;
                    while batch.len() < MAX_OUTBOUND_BATCH {
                        match sender_recv.try_recv() {
                            Ok(OutboundPacket::Packet(next)) => batch.push(next),
                            Ok(OutboundPacket::Disconnect(disconnect)) => {
                                pending_disconnect = Some(disconnect);
                                break;
                            }
                            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                        }
                    }

                    let write_result = self.write_packet_batch(&batch);
                    select! {
                        biased;
                        () = self.wait_for_close() => {
                            break Self::take_queued_disconnect(&mut sender_recv)
                                .or(pending_disconnect);
                        },
                        result = write_result => {
                            if let Err(err) = result {
                                log::warn!("Failed to send packet to client {}: {err}", self.id);
                                self.close();
                                break None;
                            }
                        }
                    }

                    if let Some(disconnect) = pending_disconnect {
                        self.close();
                        break Some(disconnect);
                    }
                }
            }
        };

        self.finish_disconnect(disconnect_packet).await;
    }

    fn take_queued_disconnect(
        sender_recv: &mut UnboundedReceiver<OutboundPacket>,
    ) -> Option<EncodedPacket> {
        let mut disconnect_packet = None;
        loop {
            match sender_recv.try_recv() {
                Ok(OutboundPacket::Packet(_)) => {}
                Ok(OutboundPacket::Disconnect(packet)) => disconnect_packet = Some(packet),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        disconnect_packet
    }
}

impl TextResolutor for JavaConnection {
    /// Connection-level text has no player scope yet (the connection exists
    /// before a player is attached), so content that needs a viewer resolves to
    /// an empty component.
    fn resolve_content(&self, _resolvable: &Resolvable) -> TextComponent {
        TextComponent::new()
    }

    /// Vanilla resolves `custom` content from the client's registered custom
    /// text data, which the server never receives.
    fn resolve_custom(&self, _data: &CustomData) -> Option<TextComponent> {
        None
    }

    /// Uses the English translation table, like a server-side view of a
    /// translatable component.
    fn translate(&self, key: &str) -> Option<String> {
        TRANSLATIONS.get(key).map(|value| (*value).to_owned())
    }
}

impl NetworkConnection for JavaConnection {
    fn compression(&self) -> Option<CompressionInfo> {
        self.compression
    }

    fn send_encoded(&self, packet: EncodedPacket) {
        self.send_encoded_packet(packet);
    }

    fn send_encoded_bundle(&self, packets: Vec<EncodedPacket>) {
        self.send_packet(CBundleDelimiter);
        for packet in packets {
            self.send_encoded_packet(packet);
        }
        self.send_packet(CBundleDelimiter);
    }

    fn disconnect_with_reason(&self, reason: TextComponent) {
        self.disconnect(reason);
    }

    fn tick(&self) {
        self.keep_connection_alive();
    }

    fn latency(&self) -> i32 {
        *self.latency.lock() as i32
    }

    fn close(&self) {
        JavaConnection::close(self);
    }

    fn closed(&self) -> bool {
        self.cancel_token.is_cancelled()
    }
}

#[cfg(test)]
mod tests {
    use std::array;

    use crate::{
        entity::{Entity as _, LivingEntity as _},
        test_support::{TestPlayerBuilder, fresh_test_world},
    };
    use rustc_hash::FxHashMap;
    use steel_protocol::packets::common::{ChatVisibility, HumanoidArm, ParticleStatus};
    use steel_protocol::packets::game::{ClickType, ClientCommandAction, HashedStack};
    use steel_registry::{blocks::properties::Direction, item_stack::ItemStack};
    use steel_utils::{BlockPos, codec::VarInt, types::SignTextSlot};
    use tokio::{
        io::{AsyncReadExt as _, duplex},
        sync::mpsc,
        task,
    };
    use uuid::Uuid;

    use super::*;

    fn decode(packet: RawPacket) -> DecodedPlayPacket {
        let Ok(decoded) = JavaConnection::decode_play_packet(packet) else {
            panic!("test play packet should decode");
        };
        decoded
    }

    fn execution(kind: ScheduledPlayPacketKind) -> ScheduledPacketExecution {
        ScheduledPlayPacket(kind).execution()
    }

    #[test]
    fn pre_join_custom_payload_uses_serverbound_play_packet_id() {
        assert!(JavaConnection::can_process_before_join(
            play::S_CUSTOM_PAYLOAD
        ));
        assert!(!JavaConnection::can_process_before_join(
            play::C_CUSTOM_PAYLOAD
        ));
    }

    #[test]
    fn queued_domain_switch_records_only_perform_respawn_at_connection_gate() {
        let world_fixture = fresh_test_world("queued_domain_switch_respawn_packet");
        let world = &world_fixture.world;
        let player = TestPlayerBuilder::new(Arc::clone(world), "RespawnTester", 1).build();
        let Some(token) = player.begin_pending_world_change() else {
            panic!("test player should acquire a world-change token");
        };
        assert!(player.begin_domain_switch(token));
        player.set_health(0.0);

        let request_stats = JavaConnection::decode_domain_gated_packet(
            RawPacket::new(
                play::S_CLIENT_COMMAND,
                vec![ClientCommandAction::RequestStats as u8],
            ),
            &player,
        );
        assert!(matches!(request_stats, Ok(None)));
        assert!(!player.has_deferred_death_respawn_for_test());

        let perform_respawn = JavaConnection::decode_domain_gated_packet(
            RawPacket::new(
                play::S_CLIENT_COMMAND,
                vec![ClientCommandAction::PerformRespawn as u8],
            ),
            &player,
        );
        assert!(matches!(perform_respawn, Ok(None)));
        assert!(player.has_deferred_death_respawn_for_test());

        assert!(player.finish_domain_switch(token));
        assert!(player.finish_pending_world_change(token));
    }

    #[test]
    fn custom_payload_defaults_to_global_exclusive_scheduling() {
        let channel = b"minecraft:brand";
        let mut payload = vec![channel.len() as u8];
        payload.extend_from_slice(channel);
        payload.extend_from_slice(b"steel");
        let decoded = decode(RawPacket::new(play::S_CUSTOM_PAYLOAD, payload));
        let DecodedPlayPacket::Scheduled(
            packet @ ScheduledPlayPacket(ScheduledPlayPacketKind::CustomPayload(_)),
        ) = decoded
        else {
            panic!("custom payload should use the scheduled packet path");
        };

        assert_eq!(packet.execution(), ScheduledPacketExecution::Exclusive);
    }

    #[test]
    fn pre_join_allows_initial_play_acknowledgements() {
        assert!(JavaConnection::can_process_before_join(
            play::S_ACCEPT_TELEPORTATION
        ));
        assert!(JavaConnection::can_process_before_join(
            play::S_CHUNK_BATCH_RECEIVED
        ));
        assert!(JavaConnection::can_process_before_join(
            play::S_PLAYER_LOADED
        ));
        assert!(JavaConnection::can_process_during_domain_handshake(
            play::S_ACCEPT_TELEPORTATION
        ));
        assert!(JavaConnection::can_process_during_domain_handshake(
            play::S_CHUNK_BATCH_RECEIVED
        ));
        assert!(JavaConnection::can_process_during_domain_handshake(
            play::S_PLAYER_LOADED
        ));
        assert!(!JavaConnection::can_process_during_domain_handshake(
            play::S_MOVE_PLAYER_POS
        ));
    }

    #[test]
    fn scheduled_domain_handshake_classification_is_narrow() {
        // Teleport id, then the acknowledged position and rotation.
        let mut accept_payload = vec![0];
        accept_payload.extend_from_slice(&[0; size_of::<f64>() * 3 + size_of::<f32>() * 2]);
        let accept = decode(RawPacket::new(play::S_ACCEPT_TELEPORTATION, accept_payload));
        let DecodedPlayPacket::Scheduled(accept) = accept else {
            panic!("teleport acknowledgement should be scheduled");
        };
        assert!(accept.is_domain_handshake_packet());

        let client_tick_end = decode(RawPacket::new(play::S_CLIENT_TICK_END, Vec::new()));
        let DecodedPlayPacket::Scheduled(client_tick_end) = client_tick_end else {
            panic!("client tick end should be scheduled");
        };
        assert!(!client_tick_end.is_domain_handshake_packet());
    }

    #[test]
    fn client_tick_end_is_scheduled_for_the_inter_tick_phase() {
        let decoded = decode(RawPacket::new(play::S_CLIENT_TICK_END, Vec::new()));

        assert!(matches!(
            decoded,
            DecodedPlayPacket::Scheduled(ScheduledPlayPacket(
                ScheduledPlayPacketKind::ClientTickEnd
            ))
        ));
    }

    #[test]
    fn packet_execution_classification_separates_local_and_serialized_work() {
        assert_eq!(
            execution(ScheduledPlayPacketKind::PlayerAbilities(SPlayerAbilities {
                flags: 0
            },)),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::MovePlayer(
                SMovePlayerStatusOnly { packed_byte: 0 }.into(),
            )),
            ScheduledPacketExecution::Serialized
        );
    }

    #[test]
    fn inventory_execution_reflects_complete_transaction_boundaries() {
        let click = SContainerClick {
            container_id: 0,
            state_id: 0,
            slot_num: 0,
            button_num: 0,
            click_type: ClickType::Pickup,
            changed_slots: FxHashMap::default(),
            carried_item: HashedStack::Empty,
        };

        assert_eq!(
            execution(ScheduledPlayPacketKind::ContainerClick(Box::new(click))),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ContainerClose(SContainerClose {
                container_id: 0,
            })),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::SetCreativeModeSlot(Box::new(
                SSetCreativeModeSlot {
                    slot_num: 1,
                    item_stack: ItemStack::empty(),
                },
            ))),
            ScheduledPacketExecution::PlayerLocal
        );
    }

    #[test]
    fn player_command_execution_is_action_sensitive() {
        let command = |action| {
            execution(ScheduledPlayPacketKind::PlayerCommand(SPlayerCommand {
                entity_id: 1,
                action,
                data: 0,
            }))
        };

        assert_eq!(
            command(PlayerCommandAction::StartSprinting),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            command(PlayerCommandAction::StartFallFlying),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            command(PlayerCommandAction::LeaveBed),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            command(PlayerCommandAction::OpenVehicleInventory),
            ScheduledPacketExecution::Exclusive
        );
    }

    #[test]
    fn player_action_execution_is_action_sensitive() {
        let action = |action| {
            execution(ScheduledPlayPacketKind::PlayerAction(SPlayerAction {
                action,
                pos: BlockPos::new(0, 64, 0),
                direction: Direction::Down,
                sequence: 0,
            }))
        };

        assert_eq!(
            action(PlayerAction::AbortDestroyBlock),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            action(PlayerAction::SwapItemWithOffhand),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            action(PlayerAction::StartDestroyBlock),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            action(PlayerAction::Stab),
            ScheduledPacketExecution::Exclusive
        );
    }

    #[test]
    fn chat_message_and_ack_share_the_serialized_commit_lane() {
        assert_eq!(
            execution(ScheduledPlayPacketKind::Chat(Box::new(SChat {
                message: "hello".to_owned(),
                timestamp: 0,
                salt: 0,
                signature: None,
                offset: 0,
                acknowledged: [0; 3],
                checksum: 0,
            }))),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ChatAck(SChatAck {
                offset: VarInt(0),
            })),
            ScheduledPacketExecution::Serialized
        );
    }

    #[test]
    fn cross_player_and_unimplemented_handlers_remain_global_barriers() {
        assert_eq!(
            execution(ScheduledPlayPacketKind::Attack(SAttack { entity_id: 1 })),
            ScheduledPacketExecution::Exclusive
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ContainerButtonClick(
                SContainerButtonClick {
                    container_id: 1,
                    button_id: 0,
                },
            )),
            ScheduledPacketExecution::Exclusive
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::PlayerAction(SPlayerAction {
                action: PlayerAction::ReleaseUseItem,
                pos: BlockPos::new(0, 64, 0),
                direction: Direction::Down,
                sequence: 0,
            })),
            ScheduledPacketExecution::Exclusive
        );
    }

    #[test]
    fn audited_handlers_use_the_narrowest_safe_execution_class() {
        assert_eq!(
            execution(ScheduledPlayPacketKind::AcceptTeleportation(
                SAcceptTeleportation {
                    teleport_id: 1,
                    x: 0.0,
                    y: 64.0,
                    z: 0.0,
                    y_rot: 0.0,
                    x_rot: 0.0,
                },
            )),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::PlayerInput(SPlayerInput {
                flags: 0,
            })),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ChatSessionUpdate(Box::new(
                SChatSessionUpdate {
                    session_id: Uuid::nil(),
                    expires_at: 0,
                    public_key: Vec::new(),
                    key_signature: Vec::new(),
                },
            ))),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ClientInformation(Box::new(
                SClientInformation {
                    language: "en_us".to_owned(),
                    view_distance: 8,
                    chat_visibility: ChatVisibility::Full,
                    chat_colors: true,
                    model_customization: 0,
                    main_hand: HumanoidArm::Right,
                    text_filtering_enabled: false,
                    allows_listing: true,
                    particle_status: ParticleStatus::All,
                },
            ))),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ChatCommand(SChatCommand {
                command: "help".to_owned(),
            })),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::PickItemFromBlock(
                SPickItemFromBlock {
                    pos: BlockPos::new(0, 64, 0),
                    include_data: false,
                },
            )),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::SignUpdate(Box::new(SSignUpdate {
                pos: BlockPos::new(0, 64, 0),
                lines: array::from_fn(|_| String::new()),
                slot: SignTextSlot::Front,
            }))),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::SetGameRule(SSetGameRule {
                entries: Vec::new(),
            })),
            ScheduledPacketExecution::Serialized
        );
        // Oversized cold admin/UI packets are boxed so every queued hot-path packet
        // (MovePlayer, ClientTickEnd, PlayerInput, Attack, Interact, UseItemOn)
        // stays compact and avoids multi-cache-line copies in PacketProcessor.
        assert!(
            size_of::<ScheduledPlayPacket>() <= 96,
            "ScheduledPlayPacket bloated to {} bytes; box cold oversized variants",
            size_of::<ScheduledPlayPacket>(),
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::Punch(SPunch {})),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ClientCommand(SClientCommand {
                action: ClientCommandAction::PerformRespawn,
            })),
            ScheduledPacketExecution::PlayerLocal
        );
    }

    #[test]
    fn keep_alive_remains_on_the_immediate_connection_path() {
        let decoded = decode(RawPacket::new(
            play::S_KEEP_ALIVE,
            42_i64.to_be_bytes().to_vec(),
        ));

        assert!(matches!(
            decoded,
            DecodedPlayPacket::Immediate(ImmediatePlayPacket::KeepAlive(SKeepAlive { id: 42 }))
        ));
    }

    #[test]
    fn chunk_batch_ack_uses_the_immediate_connection_path() {
        let decoded = decode(RawPacket::new(
            play::S_CHUNK_BATCH_RECEIVED,
            12.5_f32.to_be_bytes().to_vec(),
        ));

        assert!(matches!(
            decoded,
            DecodedPlayPacket::Immediate(ImmediatePlayPacket::ChunkBatchReceived(
                SChunkBatchReceived {
                    desired_chunks_per_tick: 12.5
                }
            ))
        ));
    }

    #[tokio::test]
    async fn sender_writes_packets_through_a_boxed_transport() {
        let (server_end, mut client_end) = duplex(1024);
        let transport: JavaTransportWrite = Box::new(server_end);
        let network_writer: JavaNetworkWriter = Arc::new(AsyncMutex::new(Some(
            TCPNetworkEncoder::new(BufWriter::with_capacity(OUTBOUND_BUFFER_BYTES, transport)),
        )));
        let (outgoing_packets, outgoing_receiver) = mpsc::unbounded_channel();
        let cancel_token = CancellationToken::new();
        let connection = Arc::new(JavaConnection::new(
            outgoing_packets,
            cancel_token.clone(),
            None,
            network_writer,
            1,
            Arc::new(PlayerSession::new(10, 10)),
        ));
        let sender = task::spawn({
            let connection = Arc::clone(&connection);
            async move { connection.sender(outgoing_receiver).await }
        });

        let Ok(packet) =
            EncodedPacket::from_bare(CKeepAlive { id: 7 }, None, ConnectionProtocol::Play)
        else {
            panic!("keep alive should encode");
        };
        let expected = packet.encoded_data.as_slice().to_vec();
        connection.send_encoded(packet);

        let mut received = vec![0; expected.len()];
        let Ok(_) = client_end.read_exact(&mut received).await else {
            panic!("client end should receive the framed packet");
        };
        assert_eq!(received, expected);

        cancel_token.cancel();
        let Ok(()) = sender.await else {
            panic!("sender task should finish after cancellation");
        };
    }
}
