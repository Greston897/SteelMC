//! Profile-API — `org.bukkit.profile.PlayerProfile` + `PlayerTextures` + `com.mojang.authlib.GameProfile`.
//! Paper 1.20+ добавил `PlayerProfile` с `getTextures()`, Steel повторяет 1:1.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerTextures {
    pub skin_url: Option<String>,
    pub cape_url: Option<String>,
    pub elytra_url: Option<String>,
    pub skin_model: String, // "classic" | "slim"
}

impl Default for PlayerTextures { fn default() -> Self { Self { skin_url: None, cape_url: None, elytra_url: None, skin_model: "classic".into() } } }

#[derive(Debug, Clone)]
pub struct PlayerProfile {
    pub id: Option<uuid::Uuid>,
    pub name: Option<String>,
    pub textures: PlayerTextures,
    pub properties: HashMap<String, String>,
}

impl PlayerProfile {
    pub fn new(id: Option<uuid::Uuid>, name: Option<String>) -> Self {
        Self { id, name, textures: PlayerTextures::default(), properties: HashMap::new() }
    }
    pub fn with_name(name: impl Into<String>) -> Self { Self::new(None, Some(name.into())) }
    pub fn with_id(id: uuid::Uuid) -> Self { Self::new(Some(id), None) }
    pub fn is_complete(&self) -> bool { self.id.is_some() && self.name.is_some() }
    pub fn set_skin(&mut self, url: impl Into<String>, slim: bool) {
        self.textures.skin_url = Some(url.into());
        self.textures.skin_model = if slim { "slim".into() } else { "classic".into() };
    }
    pub fn set_property(&mut self, k: impl Into<String>, v: impl Into<String>) { self.properties.insert(k.into(), v.into()); }
    pub fn get_property(&self, k: &str) -> Option<&String> { self.properties.get(k) }
}

pub trait ProfileResolver: Send + Sync + 'static {
    fn fetch(&self, name: &str) -> Option<PlayerProfile> { let _ = name; None }
    fn cache(&self, profile: &PlayerProfile) { let _ = profile; }
}
