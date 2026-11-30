//! Vanilla `Bucketable` interface: mobs that can be caught in a bucket.
//!
//! Vanilla stores the caught mob's state in the `minecraft:bucket_entity_data`
//! data component (`BUCKET_ENTITY_DATA` in Steel) and flips the tracked
//! `FROM_BUCKET` flag, which makes the mob persistent (`cannotDespawn`) and
//! skips the immediate-despawn check.

use simdnbt::owned;
use steel_registry::data_components::components::CustomData;
use steel_registry::data_components::vanilla_components;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_criteria_triggers::FILLED_BUCKET;
use steel_registry::{sound_events, vanilla_items};
use steel_utils::Downcast as _;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::types::InteractionHand;

use crate::behavior::InteractionResult;
use crate::entity::entities::mobs::passive::{
    AxolotlEntity, CodEntity, PufferfishEntity, SalmonEntity, TadpoleEntity, TropicalFishEntity,
};
use crate::entity::{Entity, LivingEntity, Mob, RemovalReason};
use crate::player::Player;
use crate::player::advancement::predicate::TriggerContext;

/// Vanilla `Bucketable`.
pub trait Bucketable: Mob {
    /// Vanilla `fromBucket()`.
    fn is_from_bucket(&self) -> bool;
    /// Vanilla `setFromBucket(boolean)`.
    fn set_from_bucket(&self, from_bucket: bool);
    /// The item produced when the mob is caught.
    fn bucket_item(&self) -> ItemRef;
    /// Vanilla `Bucketable.getPickupSound()`.
    fn pickup_sound(&self) -> SoundEventRef {
        &sound_events::ITEM_BUCKET_FILL_FISH
    }

    /// Vanilla `Bucketable.copyDataToNbt` — base entity state stored in the
    /// bucket component. Subclasses extend this with their own data.
    fn copy_bucket_data_to_nbt(&self, nbt: &mut owned::NbtCompound) {
        write_base_bucket_data(self, nbt);
    }

    /// Vanilla `Bucketable.copyDataFromNbt` counterpart. Subclasses extend this
    /// with the keys they appended in [`Self::copy_bucket_data_to_nbt`].
    fn read_bucket_data_from_nbt(&self, nbt: &owned::NbtCompound) {
        read_base_bucket_data(self, nbt);
    }
}

/// Base `Bucketable.saveDefaultDataToBucketTag` payload; also callable from an
/// override so a subclass can append its own keys after the shared ones.
pub fn write_base_bucket_data<T>(entity: &T, nbt: &mut owned::NbtCompound)
where
    T: Bucketable + ?Sized,
{
    nbt.insert("FromBucket", 1i8);
    nbt.insert("Health", LivingEntity::get_health(entity));
    if Mob::is_no_ai(entity) {
        nbt.insert("NoAI", 1i8);
    }
    if Entity::is_silent(entity) {
        nbt.insert("Silent", 1i8);
    }
    if Entity::is_no_gravity(entity) {
        nbt.insert("NoGravity", 1i8);
    }
    if Entity::has_glowing_tag(entity) {
        nbt.insert("Glowing", 1i8);
    }
    if Entity::is_invulnerable(entity) {
        nbt.insert("Invulnerable", 1i8);
    }
}

/// Base `Bucketable.loadDefaultDataFromBucketTag` counterpart; also callable
/// from an override so a subclass can restore its own keys after the shared ones.
pub fn read_base_bucket_data<T>(entity: &T, nbt: &owned::NbtCompound)
where
    T: Bucketable + ?Sized,
{
    entity.set_from_bucket(nbt.byte_value("FromBucket").unwrap_or(1) != 0);
    if let Some(health) = nbt.float_value("Health") {
        LivingEntity::set_health(entity, health);
    }
    if let Some(no_ai) = nbt.byte_value("NoAI") {
        Mob::set_no_ai(entity, no_ai != 0);
    }
    if let Some(silent) = nbt.byte_value("Silent") {
        Entity::set_silent(entity, silent != 0);
    }
    if let Some(no_gravity) = nbt.byte_value("NoGravity") {
        Entity::set_no_gravity(entity, no_gravity != 0);
    }
    if let Some(glowing) = nbt.byte_value("Glowing") {
        Entity::set_glowing_tag(entity, glowing != 0);
    }
    if let Some(invulnerable) = nbt.byte_value("Invulnerable") {
        Entity::set_invulnerable(entity, invulnerable != 0);
    }
}

/// Vanilla `Bucketable.bucketMobPickup` for one concrete mob type.
///
/// Requires a [`vanilla_items::WATER_BUCKET`] in `hand` and an alive entity,
/// swaps the water bucket for the mob's bucket item carrying
/// `minecraft:bucket_entity_data` (and `minecraft:custom_name` if named),
/// awards the `minecraft:filled_bucket` advancement trigger, and discards the
/// caught mob.
pub fn try_bucket<T>(
    player: &Player,
    hand: InteractionHand,
    entity: &T,
) -> Option<InteractionResult>
where
    T: Bucketable + ?Sized,
{
    let held = {
        let inventory = player.inventory.lock();
        let stack = inventory.get_item_in_hand(hand);
        stack.copy_with_count(stack.count())
    };

    if !held.is(&vanilla_items::WATER_BUCKET) || !Entity::is_alive(entity) {
        return None;
    }

    entity.make_sound(Some(entity.pickup_sound()));

    let bucket_stack = bucket_stack_for(entity);
    player.trigger_advancement_with_context(
        &FILLED_BUCKET,
        &TriggerContext::item(&bucket_stack.item().key).with_item_stack(&bucket_stack),
    );

    let has_infinite_materials = player.has_infinite_materials();
    player
        .inventory
        .lock()
        .apply_filled_result(hand, bucket_stack, has_infinite_materials, true);

    Entity::set_removed(entity, RemovalReason::Discarded);

    Some(InteractionResult::Success)
}

/// Builds the bucket stack vanilla hands back after a catch: the mob item with
/// its `minecraft:bucket_entity_data` payload and optional `minecraft:custom_name`.
fn bucket_stack_for<T>(entity: &T) -> ItemStack
where
    T: Bucketable + ?Sized,
{
    let mut nbt = owned::NbtCompound::new();
    entity.copy_bucket_data_to_nbt(&mut nbt);

    let mut stack = ItemStack::new(entity.bucket_item());
    if let Some(custom_name) = Entity::custom_name(entity) {
        stack.set(vanilla_components::CUSTOM_NAME, custom_name);
    }
    if let Some(data) = CustomData::try_from_compound(nbt) {
        stack.set(vanilla_components::BUCKET_ENTITY_DATA, data);
    }
    stack
}

/// Vanilla `MobBucketItem` release half: restores the stored NBT and custom
/// name onto the freshly spawned mob and ensures `from_bucket` is set.
fn restore_from_bucket<T>(entity: &T, bucket: &ItemStack)
where
    T: Bucketable + ?Sized,
{
    if let Some(custom_name) = bucket.get(vanilla_components::CUSTOM_NAME) {
        Entity::set_custom_name(entity, Some(custom_name.clone()));
    }
    match bucket.get(vanilla_components::BUCKET_ENTITY_DATA) {
        // Vanilla `Bucketable.loadFromBucketTag`: the stored state wins.
        Some(data) => entity.read_bucket_data_from_nbt(data.as_compound()),
        None if !entity.is_from_bucket() => entity.set_from_bucket(true),
        None => {}
    }
}

/// Dispatches [`restore_from_bucket`] for any entity implementing [`Bucketable`].
pub fn release_from_bucket(entity: &dyn Entity, bucket: &ItemStack) {
    if let Some(cod) = entity.downcast_ref::<CodEntity>() {
        restore_from_bucket(cod, bucket);
        return;
    }
    if let Some(salmon) = entity.downcast_ref::<SalmonEntity>() {
        restore_from_bucket(salmon, bucket);
        return;
    }
    if let Some(pufferfish) = entity.downcast_ref::<PufferfishEntity>() {
        restore_from_bucket(pufferfish, bucket);
        return;
    }
    if let Some(tropical_fish) = entity.downcast_ref::<TropicalFishEntity>() {
        restore_from_bucket(tropical_fish, bucket);
        return;
    }
    if let Some(axolotl) = entity.downcast_ref::<AxolotlEntity>() {
        restore_from_bucket(axolotl, bucket);
        return;
    }
    if let Some(tadpole) = entity.downcast_ref::<TadpoleEntity>() {
        restore_from_bucket(tadpole, bucket);
    }
}

/// Dispatches [`try_bucket`] for any entity that implements [`Bucketable`].
///
/// Steel has no trait-object form of `Bucketable` yet, so the dispatch is a
/// downcast chain over the implemented water mobs.
pub fn try_bucket_entity(
    player: &Player,
    hand: InteractionHand,
    entity: &dyn Entity,
) -> Option<InteractionResult> {
    if let Some(cod) = entity.downcast_ref::<CodEntity>() {
        return try_bucket(player, hand, cod);
    }
    if let Some(salmon) = entity.downcast_ref::<SalmonEntity>() {
        return try_bucket(player, hand, salmon);
    }
    if let Some(pufferfish) = entity.downcast_ref::<PufferfishEntity>() {
        return try_bucket(player, hand, pufferfish);
    }
    if let Some(tropical_fish) = entity.downcast_ref::<TropicalFishEntity>() {
        return try_bucket(player, hand, tropical_fish);
    }
    if let Some(axolotl) = entity.downcast_ref::<AxolotlEntity>() {
        return try_bucket(player, hand, axolotl);
    }
    if let Some(tadpole) = entity.downcast_ref::<TadpoleEntity>() {
        return try_bucket(player, hand, tadpole);
    }
    None
}

/// Whether the entity can currently be caught in a bucket.
#[must_use]
pub fn is_bucketable(entity: &dyn Entity) -> bool {
    entity.downcast_ref::<CodEntity>().is_some()
        || entity.downcast_ref::<SalmonEntity>().is_some()
        || entity.downcast_ref::<PufferfishEntity>().is_some()
        || entity.downcast_ref::<TropicalFishEntity>().is_some()
        || entity.downcast_ref::<AxolotlEntity>().is_some()
        || entity.downcast_ref::<TadpoleEntity>().is_some()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use glam::DVec3;
    use steel_registry::entity_type::EntityTypeRef;
    use steel_registry::item_stack::ItemStack;
    use steel_registry::{vanilla_blocks, vanilla_entities, vanilla_items};
    use steel_utils::types::{GameType, InteractionHand, UpdateFlags};
    use steel_utils::{BlockPos, ChunkPos};
    use text_components::TextComponent;

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::bootstrap::init_globals;
    use crate::entity::{
        AgeableMob, EntitySpawnPlacement, EntitySpawnReason, EntitySpawnRequest, SharedEntity,
        spawn_entity,
    };
    use crate::player::game_mode::use_item;
    use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};
    use crate::world::World;

    #[test]
    fn water_bucket_catches_all_six_water_mobs_and_empty_bucket_is_rejected() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("bucketable_catch_all_six");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Angler", 40).build();
        player.base().set_position_local(DVec3::new(8.5, 64.0, 8.5));

        let cases: [(EntityTypeRef, ItemRef); 6] = [
            (&vanilla_entities::COD, &vanilla_items::COD_BUCKET),
            (&vanilla_entities::SALMON, &vanilla_items::SALMON_BUCKET),
            (
                &vanilla_entities::PUFFERFISH,
                &vanilla_items::PUFFERFISH_BUCKET,
            ),
            (
                &vanilla_entities::TROPICAL_FISH,
                &vanilla_items::TROPICAL_FISH_BUCKET,
            ),
            (&vanilla_entities::AXOLOTL, &vanilla_items::AXOLOTL_BUCKET),
            (&vanilla_entities::TADPOLE, &vanilla_items::TADPOLE_BUCKET),
        ];

        for (entity_type, expected_bucket) in cases {
            let mob = spawn_entity(
                &fixture.world,
                EntitySpawnRequest {
                    entity_type,
                    placement: EntitySpawnPlacement::Block {
                        pos: BlockPos::new(8, 64, 9),
                        try_move_down: false,
                        moved_up: false,
                    },
                    reason: EntitySpawnReason::Command,
                    finalize_spawn: false,
                    play_ambient_sound: false,
                    item_stack: None,
                    user_is_operator: false,
                },
            )
            .expect("water mob spawns");
            assert!(is_bucketable(mob.as_ref()));

            // Empty bucket must NOT catch water mobs.
            player
                .inventory
                .lock()
                .set_selected_item(ItemStack::new(&vanilla_items::BUCKET));
            assert!(try_bucket_entity(&player, InteractionHand::MainHand, mob.as_ref()).is_none());
            assert!(!mob.is_removed());
            assert!(
                player
                    .inventory
                    .lock()
                    .get_selected_item()
                    .is(&vanilla_items::BUCKET)
            );

            // Water bucket catches the mob and replaces itself with the mob bucket.
            player
                .inventory
                .lock()
                .set_selected_item(ItemStack::new(&vanilla_items::WATER_BUCKET));
            let result = try_bucket_entity(&player, InteractionHand::MainHand, mob.as_ref());
            assert_eq!(result, Some(InteractionResult::Success));
            assert!(mob.is_removed());
            assert!(
                player
                    .inventory
                    .lock()
                    .get_selected_item()
                    .is(expected_bucket),
                "expected {} after bucketing {}",
                expected_bucket.key,
                entity_type.key
            );
        }
    }

    fn spawn_water_mob(world: &Arc<World>, entity_type: EntityTypeRef) -> SharedEntity {
        spawn_entity(
            world,
            EntitySpawnRequest {
                entity_type,
                placement: EntitySpawnPlacement::Block {
                    pos: BlockPos::new(8, 64, 9),
                    try_move_down: false,
                    moved_up: false,
                },
                reason: EntitySpawnReason::Command,
                finalize_spawn: false,
                play_ambient_sound: false,
                item_stack: None,
                user_is_operator: false,
            },
        )
        .expect("water mob spawns")
    }

    #[test]
    fn axolotl_survival_roundtrip_places_water_restores_nbt_and_returns_empty_bucket() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("bucketable_axolotl_survival");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        let wall_pos = BlockPos::new(8, 65, 10);
        let release_pos = BlockPos::new(8, 65, 9);
        assert!(fixture.world.set_block(
            wall_pos,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_ALL,
        ));

        let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Keeper", 41).build();
        player.base().set_position_local(DVec3::new(8.5, 64.0, 8.5));
        player.set_rotation((0.0, 0.0));
        player.restore_game_modes(GameType::Survival, None);
        player
            .abilities
            .lock()
            .update_for_game_mode(GameType::Survival);

        let axolotl = spawn_water_mob(&fixture.world, &vanilla_entities::AXOLOTL);
        let axolotl_ref = axolotl
            .downcast_ref::<AxolotlEntity>()
            .expect("is AxolotlEntity");
        axolotl_ref.set_variant_id(2);
        AgeableMob::set_age(axolotl_ref, -1200);
        Entity::set_custom_name(axolotl_ref, Some(TextComponent::plain("Goldie")));
        Entity::set_silent(axolotl_ref, true);
        Mob::set_no_ai(axolotl_ref, true);

        player
            .inventory
            .lock()
            .set_selected_item(ItemStack::new(&vanilla_items::WATER_BUCKET));
        assert_eq!(
            try_bucket_entity(&player, InteractionHand::MainHand, axolotl.as_ref()),
            Some(InteractionResult::Success)
        );
        assert!(axolotl.is_removed());
        assert!(
            player
                .inventory
                .lock()
                .get_selected_item()
                .is(&vanilla_items::AXOLOTL_BUCKET)
        );

        let release_result = use_item(&player, &fixture.world, InteractionHand::MainHand);
        assert_eq!(release_result, InteractionResult::Success);
        assert_eq!(
            fixture.world.get_block_state(release_pos),
            vanilla_blocks::WATER.default_state()
        );
        assert!(
            player
                .inventory
                .lock()
                .get_selected_item()
                .is(&vanilla_items::BUCKET),
            "releasing a mob bucket in survival must return an empty BUCKET"
        );

        let search = player.bounding_box().inflate(5.0);
        let spawned = fixture
            .world
            .get_entities_in_aabb_matching(&search, |entity| {
                entity.entity_type() == &vanilla_entities::AXOLOTL && !entity.is_removed()
            });
        assert_eq!(spawned.len(), 1);
        let restored = spawned[0]
            .downcast_ref::<AxolotlEntity>()
            .expect("released entity is AxolotlEntity");
        assert!(restored.is_from_bucket());
        assert_eq!(restored.variant_id(), 2);
        assert_eq!(AgeableMob::get_age(restored), -1200);
        assert_eq!(
            Entity::custom_name(restored),
            Some(TextComponent::plain("Goldie"))
        );
        assert!(Entity::is_silent(restored));
        assert!(Mob::is_no_ai(restored));
    }

    #[test]
    fn tadpole_creative_roundtrip_places_water_keeps_mob_bucket_and_restores_age() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("bucketable_tadpole_creative");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        let wall_pos = BlockPos::new(8, 65, 10);
        let release_pos = BlockPos::new(8, 65, 9);
        assert!(fixture.world.set_block(
            wall_pos,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_ALL,
        ));

        let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Keeper", 42).build();
        player.base().set_position_local(DVec3::new(8.5, 64.0, 8.5));
        player.set_rotation((0.0, 0.0));
        player.restore_game_modes(GameType::Survival, None);
        player
            .abilities
            .lock()
            .update_for_game_mode(GameType::Survival);

        let tadpole = spawn_water_mob(&fixture.world, &vanilla_entities::TADPOLE);
        let tadpole_ref = tadpole
            .downcast_ref::<TadpoleEntity>()
            .expect("is TadpoleEntity");
        AgeableMob::set_age(tadpole_ref, 4567);

        player
            .inventory
            .lock()
            .set_selected_item(ItemStack::new(&vanilla_items::WATER_BUCKET));
        assert_eq!(
            try_bucket_entity(&player, InteractionHand::MainHand, tadpole.as_ref()),
            Some(InteractionResult::Success)
        );
        assert!(
            player
                .inventory
                .lock()
                .get_selected_item()
                .is(&vanilla_items::TADPOLE_BUCKET)
        );

        player.restore_game_modes(GameType::Creative, None);
        player
            .abilities
            .lock()
            .update_for_game_mode(GameType::Creative);
        let creative_release = use_item(&player, &fixture.world, InteractionHand::MainHand);
        assert_eq!(creative_release, InteractionResult::Success);
        assert_eq!(
            fixture.world.get_block_state(release_pos),
            vanilla_blocks::WATER.default_state()
        );
        assert!(
            player
                .inventory
                .lock()
                .get_selected_item()
                .is(&vanilla_items::TADPOLE_BUCKET),
            "creative mode must keep the mob bucket item"
        );

        let search = player.bounding_box().inflate(5.0);
        let spawned = fixture
            .world
            .get_entities_in_aabb_matching(&search, |entity| {
                entity.entity_type() == &vanilla_entities::TADPOLE && !entity.is_removed()
            });
        assert_eq!(spawned.len(), 1);
        let restored = spawned[0]
            .downcast_ref::<TadpoleEntity>()
            .expect("released entity is TadpoleEntity");
        assert!(restored.is_from_bucket());
        assert_eq!(AgeableMob::get_age(restored), 4567);
    }
}
