//! Raid-события — `org.bukkit.event.raid` + Paper `Raid*Event`.
//! Ваниль рейды на деревню, Paper добавил 5 событий.

use crate::event::Cancellable;

#[derive(Debug, Clone)]
pub struct RaidTriggerEvent { pub player_id: Option<uuid::Uuid>, pub world: String, pub pos: steel_utils::BlockPos, pub raid_id: i32, pub cancelled: bool }
impl Cancellable for RaidTriggerEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }

#[derive(Debug, Clone)]
pub struct RaidSpawnWaveEvent { pub world: String, pub raid_id: i32, pub leader: Option<i32>, pub wave: i32, pub cancelled: bool }
impl Cancellable for RaidSpawnWaveEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }

#[derive(Debug, Clone)]
pub struct RaidFinishEvent { pub world: String, pub raid_id: i32, pub winners: Vec<uuid::Uuid> }

#[derive(Debug, Clone)]
pub struct RaidStopEvent { pub world: String, pub raid_id: i32, pub reason: String }
