//! Hanging-события — `org.bukkit.event.hanging` (рамки, картины).

use crate::event::Cancellable;

#[derive(Debug, Clone)]
pub struct HangingPlaceEvent { pub player_id: Option<uuid::Uuid>, pub entity_type: String, pub pos: steel_utils::BlockPos, pub cancelled: bool }
impl Cancellable for HangingPlaceEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }

#[derive(Debug, Clone)]
pub struct HangingBreakEvent { pub entity_id: i32, pub cause: String, pub cancelled: bool }
impl Cancellable for HangingBreakEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }

#[derive(Debug, Clone)]
pub struct HangingBreakByEntityEvent { pub entity_id: i32, pub remover_id: Option<i32>, pub cause: String, pub cancelled: bool }
impl Cancellable for HangingBreakByEntityEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }
