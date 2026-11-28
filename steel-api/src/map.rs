//! Map-API — `org.bukkit.map.MapView`, `MapCanvas`, `MapRenderer`, `MapCursor`.
//! Paper расширяет `Player#getSentMaps`, Steel повторяет 1:1.

use steel_utils::locks::SyncRwLock;
use rustc_hash::FxHashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapCursorType { WhitePointer, GreenPointer, RedPointer, BluePointer, WhiteCross, RedMarker, WhiteCircle, SmallWhiteCircle }

#[derive(Debug, Clone)]
pub struct MapCursor {
    pub x: i8,
    pub y: i8,
    pub direction: u8,
    pub ty: MapCursorType,
    pub visible: bool,
    pub caption: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MapCanvas {
    pub pixels: [[u8; 128]; 128],
    pub cursors: Vec<MapCursor>,
}

impl Default for MapCanvas { fn default() -> Self { Self::new() } }
impl MapCanvas {
    pub fn new() -> Self { Self { pixels: [[0;128];128], cursors: Vec::new() } }
    pub fn set_pixel(&mut self, x: usize, y: usize, color: u8) { if x<128 && y<128 { self.pixels[y][x]=color; } }
    pub fn get_pixel(&self, x: usize, y: usize) -> u8 { if x<128 && y<128 { self.pixels[y][x] } else { 0 } }
    pub fn draw_text(&mut self, x: usize, y: usize, text: &str) { let _ = (x,y,text); }
}

pub trait MapRenderer: Send + Sync + 'static {
    fn render(&self, map_id: i32, player: uuid::Uuid, canvas: &mut MapCanvas);
}

pub struct MapView {
    pub id: i32,
    pub scale: u8,
    pub locked: bool,
    pub tracking_position: bool,
    pub unlimited_tracking: bool,
    pub center_x: i32,
    pub center_z: i32,
    canvas: SyncRwLock<MapCanvas>,
    renderers: SyncRwLock<Vec<std::sync::Arc<dyn MapRenderer>>>,
}

impl MapView {
    pub fn new(id: i32) -> Self {
        Self { id, scale: 0, locked: false, tracking_position: true, unlimited_tracking: false, center_x: 0, center_z: 0, canvas: SyncRwLock::new(MapCanvas::new()), renderers: SyncRwLock::new(Vec::new()) }
    }
    pub fn add_renderer(&self, r: std::sync::Arc<dyn MapRenderer>) { self.renderers.write().push(r); }
    pub fn remove_renderer(&self, idx: usize) -> bool {
        let mut w = self.renderers.write();
        if idx < w.len() { w.remove(idx); true } else { false }
    }
    pub fn render(&self, player: uuid::Uuid) {
        let renderers = self.renderers.read().clone();
        let mut canvas = self.canvas.write();
        for r in renderers { r.render(self.id, player, &mut canvas); }
    }
}

pub struct MapManager {
    maps: SyncRwLock<FxHashMap<i32, std::sync::Arc<MapView>>>,
    next_id: std::sync::atomic::AtomicI32,
}

impl Default for MapManager { fn default() -> Self { Self::new() } }
impl MapManager {
    pub fn new() -> Self { Self { maps: SyncRwLock::new(FxHashMap::default()), next_id: std::sync::atomic::AtomicI32::new(1) } }
    pub fn create(&self) -> std::sync::Arc<MapView> {
        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let view = std::sync::Arc::new(MapView::new(id));
        self.maps.write().insert(id, view.clone()); view
    }
    pub fn get(&self, id: i32) -> Option<std::sync::Arc<MapView>> { self.maps.read().get(&id).cloned() }
}
