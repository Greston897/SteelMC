use std::mem;

use super::*;

#[derive(Default)]
enum RelationshipTickAction {
    #[default]
    None,
    StopRiding,
}

struct RelationshipTickTestEntity {
    base: EntityBase,
    events: Arc<SyncMutex<Vec<(i32, &'static str)>>>,
    action: SyncMutex<RelationshipTickAction>,
}

impl RelationshipTickTestEntity {
    fn shared(id: i32, events: &Arc<SyncMutex<Vec<(i32, &'static str)>>>) -> Arc<Self> {
        Arc::new(Self {
            base: EntityBase::with_uuid(
                id,
                Uuid::from_u128(id as u128),
                DVec3::new(1.0, 64.0, 1.0),
                vanilla_entities::ITEM.dimensions,
                Weak::new(),
            ),
            events: Arc::clone(events),
            action: SyncMutex::new(RelationshipTickAction::None),
        })
    }

    fn set_action(&self, action: RelationshipTickAction) {
        *self.action.lock() = action;
    }

    fn run_action(&self) {
        let action = mem::take(&mut *self.action.lock());
        match action {
            RelationshipTickAction::None => {}
            RelationshipTickAction::StopRiding => self.stop_riding(),
        }
    }
}

crate::entity::impl_test_downcast_type!(RelationshipTickTestEntity);

impl Entity for RelationshipTickTestEntity {
    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        &vanilla_entities::ITEM
    }

    fn tick(self: Arc<Self>) {
        self.events.lock().push((self.id(), "tick"));
        self.run_action();
    }

    fn ride_tick(self: Arc<Self>) {
        self.events.lock().push((self.id(), "ride_tick"));
        self.run_action();
    }
}

#[test]
fn tick_entities_skips_external_entities() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let manager_owned = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let external = entity(2, 2, DVec3::new(2.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&manager_owned), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&external), EntityOwnership::External)
            .is_ok()
    );

    let dirty_chunks = manager.tick_entities(12, true, false, 0);

    assert!(dirty_chunks.contains(&chunk));
    assert_eq!(manager_owned.tick_count(), 1);
    assert_eq!(external.tick_count(), 0);
}

#[test]
fn tick_entities_ticks_external_always_ticking_entities_without_dirtying_chunks() {
    let manager = WorldEntityManager::new();
    let entity =
        ManagerTestEntity::shared_always_ticking(1, Uuid::from_u128(1), DVec3::new(1.0, 64.0, 1.0));

    let changes = match manager.add_live_entity(Arc::clone(&entity), EntityOwnership::External) {
        Ok(changes) => changes,
        Err(error) => panic!("always-ticking external entity should register: {error}"),
    };
    assert_eq!(changes.tracking_started.len(), 1);
    assert_eq!(changes.ticking_started.len(), 1);

    let dirty_chunks = manager.tick_entities(0, true, false, 0);

    assert!(dirty_chunks.is_empty());
    assert_eq!(entity.tick_count(), 1);
}

#[test]
fn chunk_unload_retention_preserves_external_always_ticking_passenger() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger =
        ManagerTestEntity::shared_always_ticking(2, Uuid::from_u128(2), DVec3::new(1.0, 65.0, 1.0));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);
    assert!(
        manager
            .add_live_entity(vehicle, EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&passenger), EntityOwnership::External)
            .is_ok()
    );

    manager.begin_chunk_unload(chunk);

    assert!(manager.can_tick_entity_now(passenger.id()));
}

#[test]
fn tick_entities_uses_start_of_tick_snapshot_for_added_entities() {
    let manager = Arc::new(WorldEntityManager::new());
    let initial_chunk = ChunkPos::new(0, 0);
    let late_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, initial_chunk);
    load_chunk(&manager, late_chunk);

    let late_entity = entity(2, 2, DVec3::new(17.0, 64.0, 1.0));
    let adder = AddDuringTickTestEntity::shared(
        1,
        Uuid::from_u128(1),
        DVec3::new(1.0, 64.0, 1.0),
        Arc::clone(&manager),
        Arc::clone(&late_entity),
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&adder), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    manager.tick_entities(0, true, false, 0);

    assert_eq!(adder.tick_count(), 1);
    assert_eq!(late_entity.tick_count(), 0);

    manager.tick_entities(1, true, false, 0);

    assert_eq!(adder.tick_count(), 2);
    assert_eq!(late_entity.tick_count(), 1);
}

#[test]
fn tick_entities_checks_despawn_for_ticking_entities() {
    let manager = WorldEntityManager::new();
    let tickable_chunk = ChunkPos::new(0, 0);
    let non_tickable_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, tickable_chunk);
    load_chunk(&manager, non_tickable_chunk);

    let entity =
        DespawnOnCheckTestEntity::shared(1, Uuid::from_u128(1), DVec3::new(17.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let dirty_chunks = manager.tick_entities(0, true, false, 0);

    assert!(entity.is_removed());
    assert!(dirty_chunks.contains(&non_tickable_chunk));
    assert_eq!(entity.tick_count(), 0);
}

#[test]
fn tick_entities_skips_despawn_for_tracked_non_ticking_entities() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    track_chunk(&manager, chunk);

    let entity =
        DespawnOnCheckTestEntity::shared(1, Uuid::from_u128(1), DVec3::new(1.0, 64.0, 1.0));
    let changes = match manager.add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)
    {
        Ok(changes) => changes,
        Err(error) => panic!("entity should register in tracked chunk: {error}"),
    };
    assert_eq!(changes.tracking_started.len(), 1);
    assert!(changes.ticking_started.is_empty());

    let dirty_chunks = manager.tick_entities(0, true, false, 0);

    assert!(dirty_chunks.is_empty());
    assert!(!entity.is_removed());
}

#[test]
fn tick_entities_skips_pending_world_change_entities() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let entity = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    let Some(pending_token) = entity.begin_pending_world_change() else {
        panic!("fresh entity should accept a pending world change");
    };

    let dirty_chunks = manager.tick_entities(0, true, false, 0);

    assert!(dirty_chunks.is_empty());
    assert_eq!(entity.tick_count(), 0);

    assert!(entity.finish_pending_world_change(pending_token));
    let dirty_chunks = manager.tick_entities(1, true, false, 0);

    assert!(dirty_chunks.contains(&chunk));
    assert_eq!(entity.tick_count(), 1);
}

#[test]
fn tick_entities_skips_passengers_of_pending_world_change_vehicles_before_despawn() {
    let manager = WorldEntityManager::new();
    let vehicle_chunk = ChunkPos::new(0, 0);
    let passenger_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, vehicle_chunk);
    load_chunk(&manager, passenger_chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger =
        DespawnOnCheckTestEntity::shared(2, Uuid::from_u128(2), DVec3::new(17.0, 64.0, 1.0));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);
    assert!(
        manager
            .add_live_entity(Arc::clone(&vehicle), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&passenger), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    let Some(pending_token) = vehicle.begin_pending_world_change() else {
        panic!("fresh vehicle should accept a pending world change");
    };

    let dirty_chunks = manager.tick_entities(0, true, false, 0);

    assert!(dirty_chunks.is_empty());
    assert!(!passenger.is_removed());

    assert!(vehicle.finish_pending_world_change(pending_token));
    let dirty_chunks = manager.tick_entities(1, true, false, 0);

    assert!(dirty_chunks.contains(&passenger_chunk));
    assert!(passenger.is_removed());
}

#[test]
fn tick_entities_skips_frozen_entities_and_despawn_checks() {
    let manager = WorldEntityManager::new();
    let tickable_chunk = ChunkPos::new(0, 0);
    let despawn_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, tickable_chunk);
    load_chunk(&manager, despawn_chunk);

    let ticked = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let despawn =
        DespawnOnCheckTestEntity::shared(2, Uuid::from_u128(2), DVec3::new(17.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&ticked), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&despawn), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let dirty_chunks = manager.tick_entities(0, false, false, 0);

    assert!(dirty_chunks.is_empty());
    assert_eq!(ticked.tick_count(), 0);
    assert!(!despawn.is_removed());
}

#[test]
fn tick_entities_ticks_player_passenger_vehicle_while_frozen() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger = ManagerTestEntity::shared_with_type(
        2,
        Uuid::from_u128(2),
        DVec3::new(1.0, 65.0, 1.0),
        &vanilla_entities::PLAYER,
    );
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);
    assert!(
        manager
            .add_live_entity(Arc::clone(&vehicle), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&passenger), EntityOwnership::External)
            .is_ok()
    );

    let dirty_chunks = manager.tick_entities(0, false, false, 0);

    assert!(dirty_chunks.contains(&chunk));
    assert_eq!(vehicle.tick_count(), 1);
    assert_eq!(passenger.tick_count(), 1);
}

#[test]
fn passenger_detached_during_ride_tick_ticks_again_at_later_root_slot() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let events = Arc::new(SyncMutex::new(Vec::new()));
    let vehicle = RelationshipTickTestEntity::shared(1, &events);
    let passenger = RelationshipTickTestEntity::shared(2, &events);
    let vehicle_entity: SharedEntity = Arc::<RelationshipTickTestEntity>::clone(&vehicle);
    let passenger_entity: SharedEntity = Arc::<RelationshipTickTestEntity>::clone(&passenger);
    EntityBase::restore_passenger_relationship(&vehicle_entity, &passenger_entity);
    passenger.set_action(RelationshipTickAction::StopRiding);

    assert!(
        manager
            .add_live_entity(vehicle_entity, EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(passenger_entity, EntityOwnership::ManagerOwned)
            .is_ok()
    );

    manager.tick_entities(0, true, false, 0);

    assert_eq!(
        *events.lock(),
        vec![(1, "tick"), (2, "ride_tick"), (2, "tick")]
    );
    assert_eq!(vehicle.tick_count(), 1);
    assert_eq!(passenger.tick_count(), 2);
    assert!(!passenger.is_passenger());
}

#[test]
fn stable_passenger_tree_ticks_once_in_vehicle_depth_first_order() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let events = Arc::new(SyncMutex::new(Vec::new()));
    let vehicle = RelationshipTickTestEntity::shared(1, &events);
    let passenger = RelationshipTickTestEntity::shared(2, &events);
    let vehicle_entity: SharedEntity = Arc::<RelationshipTickTestEntity>::clone(&vehicle);
    let passenger_entity: SharedEntity = Arc::<RelationshipTickTestEntity>::clone(&passenger);
    EntityBase::restore_passenger_relationship(&vehicle_entity, &passenger_entity);

    assert!(
        manager
            .add_live_entity(vehicle_entity, EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(passenger_entity, EntityOwnership::ManagerOwned)
            .is_ok()
    );

    manager.tick_entities(0, true, false, 0);

    assert_eq!(*events.lock(), vec![(1, "tick"), (2, "ride_tick")]);
    assert_eq!(vehicle.tick_count(), 1);
    assert_eq!(passenger.tick_count(), 1);
    assert!(passenger.is_passenger());
}

#[test]
fn tick_entities_overload_tier_respects_count() {
    // Честный tier-тест: Deferred (item) деферится сразу, Important (zombie) только после 3.
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    // Item — Deferred tier (MISC + heavy_idle)
    let item = ManagerTestEntity::shared_with_type(
        1,
        Uuid::from_u128(101),
        DVec3::new(1.0, 64.0, 1.0),
        &vanilla_entities::ITEM,
    );
    // Zombie — Important tier (MONSTER)
    let zombie = ManagerTestEntity::shared_with_type(
        2,
        Uuid::from_u128(102),
        DVec3::new(2.0, 64.0, 1.0),
        &vanilla_entities::ZOMBIE,
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&item), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&zombie), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    // Лёгкая перегрузка 1..3 — только Deferred должен пропускать каждый 2-й тик
    // tick 0: item (1+0+1)%2==0 -> skip, zombie -> tick
    // tick 1: item (1+1+1)%2==1 -> tick, zombie -> tick
    // Итого за 2 тика: item 1, zombie 2
    manager.tick_entities(0, true, true, 1);
    manager.tick_entities(1, true, true, 2);
    assert_eq!(
        item.tick_count(),
        1,
        "item Deferred должен дефериться уже при 1"
    );
    assert_eq!(
        zombie.tick_count(),
        2,
        "zombie Important не должен дефериться при 1..3"
    );

    // Сброс для чистоты — новая пара менеджеров проще, но проверим severe:
    let manager2 = WorldEntityManager::new();
    load_chunk(&manager2, chunk);
    let item2 = ManagerTestEntity::shared_with_type(
        1,
        Uuid::from_u128(201),
        DVec3::new(1.0, 64.0, 1.0),
        &vanilla_entities::ITEM,
    );
    let zombie2 = ManagerTestEntity::shared_with_type(
        2,
        Uuid::from_u128(202),
        DVec3::new(2.0, 64.0, 1.0),
        &vanilla_entities::ZOMBIE,
    );
    assert!(
        manager2
            .add_live_entity(Arc::clone(&item2), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager2
            .add_live_entity(Arc::clone(&zombie2), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    // Тяжёлая перегрузка >3 — и Important тоже деферится
    // tick 0: item skip (1+0+1==0), zombie skip (2+0==0) -> оба skip
    // tick 1: item tick (1+1+1==1), zombie tick (2+1==1) -> оба tick
    // Итого за 2 тика: каждый по 1
    manager2.tick_entities(0, true, true, 4);
    manager2.tick_entities(1, true, true, 4);
    assert_eq!(item2.tick_count(), 1, "item и при severe 1");
    assert_eq!(
        zombie2.tick_count(),
        1,
        "zombie при severe должен дефериться"
    );
}

/// Vanilla never keeps a removed entity in the ticking set. Steel used to leave
/// self-removed entities (primed TNT after its explosion) in `tick_list`
/// forever: the MSPT profile showed `entity:tnt` with 57 calls per tick and a
/// 283 ms worst call long after the blast, because each dead TNT was still
/// cloned into the candidate buffer and `is_removed()`-checked every tick.
#[test]
fn tick_entities_purges_self_removed_entities_from_the_tick_list() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let entity = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(manager.has_ticking_entities());

    entity.set_removed(RemovalReason::Discarded);

    let dirty_chunks = manager.tick_entities(0, true, false, 0);

    assert!(
        !manager.has_ticking_entities(),
        "a removed entity must not stay in the ticking set"
    );
    assert!(
        dirty_chunks.contains(&chunk),
        "the removal must still dirty the chunk so clients drop the entity"
    );
}

/// The purge must not disturb entities that are still alive: they keep ticking
/// and the ticking counter stays non-zero.
#[test]
fn tick_entities_keeps_live_entities_while_purging_the_dead_ones() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let alive = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let dead = entity(2, 2, DVec3::new(2.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&alive), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&dead), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    dead.set_removed(RemovalReason::Discarded);

    manager.tick_entities(0, true, false, 0);
    let alive_ticks = alive.tick_count();

    manager.tick_entities(1, true, false, 0);

    assert_eq!(alive.tick_count(), alive_ticks + 1);
    assert!(manager.has_ticking_entities());
}
