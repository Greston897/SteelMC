//! Enchant-события — `org.bukkit.event.enchantment`.

use crate::event::Cancellable;

#[derive(Debug, Clone)]
pub struct EnchantItemEvent { pub player_id: uuid::Uuid, pub item: String, pub level: i32, pub enchants: Vec<(String,i32)>, pub cancelled: bool, pub exp_cost: i32 }
impl Cancellable for EnchantItemEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }

#[derive(Debug, Clone)]
pub struct PrepareItemEnchantEvent { pub player_id: uuid::Uuid, pub item: String, pub offers: Vec<crate::enchantment::EnchantmentOffer>, pub cancelled: bool, pub exp_cost: i32 }
impl Cancellable for PrepareItemEnchantEvent { fn is_cancelled(&self)->bool{self.cancelled} fn set_cancelled(&mut self,c:bool){self.cancelled=c;} }
