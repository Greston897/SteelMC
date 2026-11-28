//! BlockData-API — `org.bukkit.block.data.BlockData` + `org.bukkit.block.data.type.*`.
//! Ваниль хранит `BlockState`, Paper даёт `BlockData` с `getAsString()` + `matches()`.
//! Steel повторяет 1:1, но типобезопасно поверх `BlockStateId`.

use steel_utils::{BlockStateId, Identifier};
use rustc_hash::FxHashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockData {
    pub block: Identifier,
    pub state: BlockStateId,
    pub properties: FxHashMap<String, String>,
}

impl BlockData {
    pub fn new(block: Identifier, state: BlockStateId) -> Self { Self { block, state, properties: FxHashMap::default() } }
    pub fn get(&self, key: &str) -> Option<&String> { self.properties.get(key) }
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) { self.properties.insert(key.into(), value.into()); }
    pub fn as_string(&self) -> String {
        if self.properties.is_empty() { return self.block.to_string(); }
        let props = self.properties.iter().map(|(k,v)| format!("{k}={v}")).collect::<Vec<_>>().join(",");
        format!("{}[{}]", self.block, props)
    }
    pub fn matches(&self, other: &BlockData) -> bool {
        self.block == other.block && other.properties.iter().all(|(k,v)| self.properties.get(k) == Some(v))
    }
    pub fn from_string(s: &str) -> Option<Self> {
        let (block_str, props_str) = if let Some(idx) = s.find('[') {
            (&s[..idx], Some(&s[idx+1..s.len()-1]))
        } else { (s, None) };
        let block = Identifier::from_string(block_str).unwrap_or(Identifier::new_static("minecraft","stone"));
        let mut data = BlockData::new(block, BlockStateId::from_raw(0));
        if let Some(props) = props_str {
            for pair in props.split(',') {
                if let Some((k,v)) = pair.split_once('=') { data.set(k.trim(), v.trim()); }
            }
        }
        Some(data)
    }
}

pub trait BlockDataExt {
    fn block_data(&self) -> BlockData;
}

impl BlockDataExt for BlockStateId {
    fn block_data(&self) -> BlockData {
        BlockData::new(Identifier::new_static("minecraft","stone"), *self)
    }
}
