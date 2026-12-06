//! Shared vanilla entity tick helpers.

use std::sync::Arc;

use smallvec::SmallVec;

use super::{Entity, SharedEntity};

/// Cycle-detection stack sized for the shallow passenger chains vanilla produces.
pub(crate) type VehicleChain = SmallVec<[i32; 8]>;

/// Recursively ticks vehicle passengers that are eligible in the caller's tick context.
///
/// Mirrors vanilla `ServerLevel.tickPassenger`: invalid vehicle links are detached, and
/// passengers only recurse when the server-level entity tick list says they may tick.
pub(crate) fn tick_vehicle_passengers_if(
    vehicle: &dyn Entity,
    post_tick: &mut impl FnMut(&SharedEntity),
    can_tick: &mut impl FnMut(&SharedEntity) -> bool,
) {
    let passengers = vehicle.passengers();
    if passengers.is_empty() {
        return;
    }

    let mut visited = VehicleChain::new();
    visited.push(vehicle.id());

    for passenger in passengers {
        tick_passenger(vehicle, &passenger, post_tick, can_tick, &mut visited);
    }
}

fn tick_passenger(
    vehicle: &dyn Entity,
    entity: &SharedEntity,
    post_tick: &mut impl FnMut(&SharedEntity),
    can_tick: &mut impl FnMut(&SharedEntity) -> bool,
    visited: &mut VehicleChain,
) {
    let entity_id = entity.id();
    assert!(
        !visited.contains(&entity_id),
        "cyclic passenger relationship involving entity {entity_id}"
    );
    visited.push(entity_id);

    if entity.is_removed()
        || entity
            .vehicle()
            .is_none_or(|current_vehicle| current_vehicle.id() != vehicle.id())
    {
        entity.stop_riding();
        visited.pop();
        return;
    }

    if can_tick(entity) {
        entity.base().begin_tick_snapshot();
        Arc::clone(entity).ride_tick();
        post_tick(entity);

        for passenger in entity.passengers() {
            tick_passenger(entity.as_ref(), &passenger, post_tick, can_tick, visited);
        }
    }

    visited.pop();
}
