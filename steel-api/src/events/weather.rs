//! Погода-события — `org.bukkit.event.weather`.

use crate::event::Cancellable;

#[derive(Debug, Clone)]
pub struct WeatherChangeEvent2 { pub world: String, pub to_storm: bool, pub cancelled: bool }
impl Cancellable for WeatherChangeEvent2 { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }

#[derive(Debug, Clone)]
pub struct ThunderChangeEvent { pub world: String, pub to_thunder: bool, pub cancelled: bool }
impl Cancellable for ThunderChangeEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }

#[derive(Debug, Clone)]
pub struct LightningStrikeEvent { pub world: String, pub pos: steel_utils::BlockPos, pub strike_id: i32, pub cause: String, pub cancelled: bool }
impl Cancellable for LightningStrikeEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }
