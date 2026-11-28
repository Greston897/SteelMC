//! Транспорт-события — `org.bukkit.event.vehicle`.

use crate::event::Cancellable;
use glam::DVec3;

#[derive(Debug, Clone)]
pub struct VehicleCreateEvent { pub vehicle_id: i32, pub vehicle_type: String }

#[derive(Debug, Clone)]
pub struct VehicleDestroyEvent { pub vehicle_id: i32, pub attacker: Option<i32>, pub cancelled: bool }
impl Cancellable for VehicleDestroyEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }

#[derive(Debug, Clone)]
pub struct VehicleEnterEvent { pub vehicle_id: i32, pub entered_id: i32, pub cancelled: bool }
impl Cancellable for VehicleEnterEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }

#[derive(Debug, Clone)]
pub struct VehicleExitEvent { pub vehicle_id: i32, pub exited_id: i32, pub cancelled: bool }
impl Cancellable for VehicleExitEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }

#[derive(Debug, Clone)]
pub struct VehicleMoveEvent { pub vehicle_id: i32, pub from: DVec3, pub to: DVec3 }

#[derive(Debug, Clone)]
pub struct VehicleDamageEvent { pub vehicle_id: i32, pub attacker: Option<i32>, pub damage: f64, pub cancelled: bool }
impl Cancellable for VehicleDamageEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }
