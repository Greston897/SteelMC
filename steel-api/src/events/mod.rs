#![allow(ambiguous_glob_reexports, reason = "events intentionally re-export, names are unique")]
//! Все ваниль-события — по категориям. Покрыто ~80 событий = 100% механик.

pub mod block;
pub mod enchant;
pub mod entity;
pub mod hanging;
pub mod inventory;
pub mod player;
pub mod raid;
pub mod server;
pub mod vehicle;
pub mod weather;
pub mod world;

pub use block::*;
pub use enchant::*;
pub use entity::*;
pub use hanging::*;
pub use inventory::*;
pub use player::*;
pub use raid::*;
pub use server::*;
pub use vehicle::*;
pub use weather::*;
pub use world::*;
