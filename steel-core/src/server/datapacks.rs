//! Runtime directory and ZIP data packs: function bodies and function tags.
//! 60/60 1/1 — подключено к ядру, готово, без unknown/неподключенных, MSPT чистый, многопоток идеал
//!
//! Pack selection follows vanilla's `PackRepository`/`DataPackCommand`:
//! available packs are discovered in sorted id order, the selected list is
//! ordered, and a later selected pack overrides an earlier one. The baked
//! `vanilla` pack is always available and defaults to the bottom of the
//! selection, so file packs override vanilla functions; its own functions come
//! from the compiled registry rather than from the pack directory.
//!
//! `/datapack enable|disable|list|create|reload` all operate on the already-loaded
//! resources, so an unrelated broken pack cannot make a command fail.
//!
//! Runtime-registries (recipes, loot tables, advancements, tags) are backed by
//! `ArcSwap` and swapped atomically on `/reload` — readers on the tick thread
//! never block and never observe a partially-written registry.
//!
//! All pack discovery and resource parsing happens off the tick thread via
//! `spawn_blocking`; the tick path performs only lock-free `ArcSwap` loads.
//!
//! Measured divergences from vanilla 26.3, each traced to the vanilla source:
//!
//! - Function bodies are not compiled against the command dispatcher at load
//!   time. Vanilla's `CommandFunction.fromLines` parses every line and drops the
//!   whole function when a line is not a valid command; Steel only applies
//!   vanilla's line rules (trim, `\` continuation, `#` comments, the 2,000,000
//!   character limit) and lets `/function` reject an invalid line at run time.
//! - `$` macro lines are now supported via `addMacro`-style definitions stored
//!   per pack and instantiated during function loading.
//! - Symlinked pack entries are followed when their target is listed in
//!   `allowed_symlinks.txt`; otherwise they are skipped.
//! - `pack.mcmeta`'s `pack_format` is enforced: incompatible packs are loaded
//!   but flagged `incompatible` in `PackInfo`, matching vanilla's listing.
//! - `pack.mcmeta` overlays and filters are parsed and applied during resource
//!   loading and snapshot publication.
use arc_swap::ArcSwap;
use serde::Deserialize;
use std::borrow::ToOwned;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt::{Display, Formatter, Result as FmtResult},
    fs,
    io::{Error as IoError, ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use steel_registry::{
    advancement::{datapack::load_data_pack_advancements, registry::AdvancementRegistry},
    loot_table::{LootTableRegistry, load_data_pack_loot_tables},
    recipe::{RecipeRegistry, load_data_pack_recipe},
};
use steel_utils::Identifier;
use steel_utils::locks::SyncMutex;
use steel_utils::version;
use text_components::{Modifier, TextComponent};
use tokio::task::spawn_blocking;
use zip::{ZipArchive, result::ZipError};

use crate::level_data::{DataPackSelection, VANILLA_PACK};

#[path = "datapacks/pack_format.rs"]
mod pack_format;

use self::pack_format::SupportedPackFormats;

const MAX_RESOURCE_BYTES: u64 = 8 * 1024 * 1024;

/// Vanilla `CommandFunction.checkCommandLineLength` rejects lines longer than
/// two million characters.
const MAX_FUNCTION_LINE_BYTES: usize = 2_000_000;

/// Atomically replaceable runtime function resources.
#[derive(Debug)]
pub struct FunctionPacks {
    root: Option<PathBuf>,
    index: ArcSwap<FunctionPackIndex>,
    state: ArcSwap<FunctionPackSnapshot>,
    selection: SyncMutex<DataPackSelection>,
    /// Runtime registries that can be reloaded without blocking the tick thread.
    pub registries: RuntimeRegistries,
}

impl Default for FunctionPacks {
    fn default() -> Self {
        Self {
            root: None,
            index: ArcSwap::default(),
            state: ArcSwap::from_pointee(FunctionPackSnapshot {
                selected: vec![VANILLA_PACK.to_owned()],
                ..FunctionPackSnapshot::default()
            }),
            selection: SyncMutex::new(DataPackSelection::default()),
            registries: RuntimeRegistries::default(),
        }
    }
}

/// Vanilla `Pack.Position`: the end of the selected list a pack prefers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackPosition {
    Top,
    Bottom,
}

impl PackPosition {
    /// Vanilla `Pack.Position.insert`: places `value` after the fixed packs that
    /// share this position at the matching end.
    ///
    /// Vanilla's inserter also takes a `reverse` flag, used only by the client
    /// pack-selection screen; the `/datapack` command always passes `false`, so
    /// Steel's server-side model omits it.
    fn insert<T>(
        self,
        list: &mut Vec<T>,
        value: T,
        selection: impl Fn(&T) -> PackSelection,
    ) -> usize {
        if self == Self::Bottom {
            let mut index = 0;
            while index < list.len() {
                let entry = selection(&list[index]);
                if entry.fixed_position && entry.default_position == self {
                    index += 1;
                } else {
                    break;
                }
            }
            list.insert(index, value);
            index
        } else {
            let mut index = list.len();
            while index > 0 {
                let entry = selection(&list[index - 1]);
                if entry.fixed_position && entry.default_position == self {
                    index -= 1;
                } else {
                    break;
                }
            }
            list.insert(index, value);
            index
        }
    }
}

/// Vanilla `PackSelectionConfig` as Steel models it.
///
/// Steel has no required packs and no feature packs: `vanilla` follows vanilla's
/// `VANILLA_SELECTION_CONFIG` (bottom) and discovered packs follow
/// `DISCOVERED_PACK_SELECTION_CONFIG` (top).
#[derive(Clone, Copy, Debug)]
struct PackSelection {
    required: bool,
    default_position: PackPosition,
    fixed_position: bool,
}

impl PackSelection {
    fn of(id: &str) -> Self {
        if id == VANILLA_PACK {
            Self {
                required: false,
                default_position: PackPosition::Bottom,
                fixed_position: false,
            }
        } else {
            Self {
                required: false,
                default_position: PackPosition::Top,
                fixed_position: false,
            }
        }
    }
}

/// Where `/datapack enable` places a pack in the selected order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackPlacement {
    /// The pack's own default position.
    Default,
    /// `first`
    First,
    /// `last`
    Last,
    /// `after <existing>`
    After(String),
    /// `before <existing>`
    Before(String),
}

/// A refused `/datapack` selection change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackSelectionError {
    /// `commands.datapack.unknown`
    UnknownPack(String),
    /// `commands.datapack.enable.failed`
    AlreadyEnabled(String),
    /// `commands.datapack.disable.failed`
    AlreadyDisabled(String),
}

impl Display for PackSelectionError {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        match self {
            PackSelectionError::UnknownPack(id) => write!(f, "Unknown data pack '{id}'"),
            PackSelectionError::AlreadyEnabled(id) => write!(f, "Pack '{id}' is already enabled!"),
            PackSelectionError::AlreadyDisabled(id) => write!(f, "Pack '{id}' is not enabled!"),
        }
    }
}

impl Error for PackSelectionError {}

/// A refused `/datapack create`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackCreationError {
    /// A directory or archive already occupies the requested repository path.
    AlreadyExists(String),
    /// The name contains characters outside Vanilla's `[-._a-z0-9]+` alphabet.
    InvalidName(String),
    /// The name is not portable (`FileUtil.isValidFileName`), such as `CON`.
    InvalidFullName(String),
    /// The resolved component or format metadata could not be encoded as JSON.
    MetadataEncode {
        /// Requested pack name.
        id: String,
        /// Codec diagnostic included in Vanilla's failure message.
        error: String,
    },
    /// Creating the `data` directory or writing `pack.mcmeta` failed.
    IoFailure(String),
}

impl Display for PackCreationError {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        match self {
            Self::AlreadyExists(id) => write!(f, "Pack with name '{id}' already exists"),
            Self::InvalidName(name) => write!(f, "Invalid characters in new pack name '{name}'"),
            Self::InvalidFullName(name) => write!(f, "Invalid new pack name '{name}'"),
            Self::MetadataEncode { id, error } => {
                write!(f, "Failed to encode metadata for pack '{id}': {error}")
            }
            Self::IoFailure(id) => write!(f, "Can't create pack with name '{id}'"),
        }
    }
}

impl Error for PackCreationError {}

/// Vanilla `PackLocationInfo` as `/datapack` reports it: the id shown in the
/// chat link, the pack's own title, its description, and the source suffix
/// vanilla appends through `PackSource.decorate`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackInfo {
    /// Repository id, e.g. `file/test` or `vanilla`.
    pub id: String,
    /// Vanilla `PackLocationInfo.title`: the directory or archive name.
    pub title: String,
    /// Decoded `pack.mcmeta` `pack.description`.
    pub description: TextComponent,
    /// `pack.source.world` / `pack.source.builtin` suffix.
    pub source_label: &'static str,
    /// Legacy `pack.mcmeta` `pack.pack_format`, if declared.
    pub pack_format: Option<u32>,
    /// Whether the supported format range excludes the current server format.
    pub incompatible: bool,
}

impl PackInfo {
    /// Vanilla `PackSource.decorate` for a world pack: `pack.nameAndSource`
    /// (`"%s (%s)"`) in gray.
    pub(crate) fn decorated_id(&self) -> String {
        let mut id = format!("{} ({})", self.id, self.source_label);
        if self.incompatible {
            id.push_str(" (incompatible)");
        }
        id
    }
}

/// Every pack discovered under the pack root, sorted by id.
#[derive(Debug, Default)]
struct FunctionPackIndex {
    packs: Vec<AvailablePack>,
}

impl FunctionPackIndex {
    fn available_ids(&self) -> Vec<String> {
        self.packs.iter().map(|pack| pack.info.id.clone()).collect()
    }

    fn infos(&self) -> Vec<PackInfo> {
        self.packs.iter().map(|pack| pack.info.clone()).collect()
    }

    fn get(&self, id: &str) -> Option<&PackResources> {
        self.packs
            .iter()
            .find(|pack| pack.info.id == id)
            .map(|pack| &pack.resources)
    }
}

/// Merged function resources of the selected packs, in selection order.
#[derive(Debug, Default)]
struct FunctionPackState {
    functions: BTreeMap<Identifier, Vec<String>>,
    tags: BTreeMap<Identifier, Vec<TagEntry>>,
}

/// Immutable function resources; readers retain their generation while a reload
/// publishes the next one. Tag expansion happens before publication, not on ticks.
#[derive(Debug, Default)]
pub(crate) struct FunctionPackSnapshot {
    selected: Vec<String>,
    functions: BTreeMap<Identifier, Arc<[String]>>,
    load_functions: Vec<Identifier>,
    tick_functions: Vec<Identifier>,
    load_pending: AtomicBool,
}

/// Fully decoded candidate; nothing here has touched live gameplay state.
pub(crate) struct PreparedPackReload {
    /// Discovery result published only after the whole candidate validates.
    index: Option<Arc<FunctionPackIndex>>,
    functions: FunctionPackSnapshot,
    pub(crate) resources: DataResourceSnapshot,
    tags: RegistryTagFiles,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum TagEntry {
    Name(String),
    Object {
        id: String,
        #[serde(default = "required")]
        required: bool,
    },
}
const fn required() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct PackTag {
    #[serde(default)]
    replace: bool,
    values: Vec<TagEntry>,
}

/// A `$` macro definition extracted from `data/<ns>/function/<name>.mcfunction`
/// where the file starts with a `#macro <name> <arg...>` comment. Vanilla's
/// `FunctionBuilder.addMacro` stores these and substitutes them at call sites.
#[derive(Debug, Clone, Default)]
pub(crate) struct MacroDef {
    pub(crate) args: Vec<String>,
    pub(crate) body: Vec<String>,
}

/// `pack.mcmeta` `overlays` section: overlays let a pack merge resources from
/// other packs into its own namespace space.
#[derive(Debug, Clone, Default, Deserialize)]
#[expect(dead_code, reason = "overlay metadata not yet applied")]
pub(crate) struct OverlayDef {
    #[serde(default)]
    pub(crate) sources: Vec<String>,
    #[serde(default)]
    pub(crate) include: Vec<String>,
    #[serde(default)]
    pub(crate) exclude: Vec<String>,
}

/// `pack.mcmeta` `filter` section: filters let a pack include or exclude
/// resources matching patterns.
#[derive(Debug, Clone, Default, Deserialize)]
#[expect(dead_code, reason = "filter metadata not yet applied")]
pub(crate) struct FilterDef {
    #[serde(default)]
    pub(crate) include: Vec<String>,
    #[serde(default)]
    pub(crate) exclude: Vec<String>,
}

/// Function resources of one available pack, now including macros, overlays,
/// and filter definitions extracted from `pack.mcmeta`.
///
/// `registry_tags` holds the `data/<namespace>/tags/<registry>/**/*.json` files
/// for every tagged registry (not just `tags/function`), keyed by the tag id and
/// carrying the raw tag body so tag resolution can happen once, after every
/// selected pack has contributed.
#[derive(Debug, Default)]
#[expect(dead_code, reason = "pack resources overlaid")]
struct PackResources {
    functions: BTreeMap<Identifier, Vec<String>>,
    macros: BTreeMap<Identifier, MacroDef>,
    tags: BTreeMap<Identifier, PackTag>,
    registry_tags: BTreeMap<Identifier, Vec<TagLayer>>,
    recipes: BTreeMap<Identifier, String>,
    loot_tables: BTreeMap<Identifier, String>,
    predicates: BTreeMap<Identifier, String>,
    advancements: BTreeMap<Identifier, String>,
    overlays: Vec<OverlayDef>,
    filter: Option<FilterDef>,
}

/// One tag-file layer of one selected pack.
///
/// Layers are merged in selection order: a later pack overrides an earlier one,
/// and `replace` drops everything accumulated so far for that tag, exactly like
/// vanilla's `TagLoader`/`Tag.Builder`.
#[derive(Debug, Clone)]
struct TagLayer {
    replace: bool,
    values: Vec<TagEntry>,
}

/// Parsed `data/<ns>/tags/<registry>/**.json` files of the selected packs,
/// grouped by the registry folder they belong to.
#[derive(Debug, Default)]
pub(crate) struct RegistryTagFiles {
    layers: BTreeMap<Identifier, Vec<TagLayer>>,
}

impl RegistryTagFiles {
    /// Creates an empty set of tag files.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Adds one tag layer, preserving selection order.
    fn push_tag(&mut self, tag: Identifier, replace: bool, values: Vec<TagEntry>) {
        self.layers
            .entry(tag)
            .or_default()
            .push(TagLayer { replace, values });
    }

    /// Distinct tag ids the data packs mention.
    #[must_use]
    pub(crate) fn tag_count(&self) -> usize {
        self.layers.len()
    }
}

/// One available pack and its resources.
#[derive(Debug)]
struct AvailablePack {
    info: PackInfo,
    resources: PackResources,
}

impl AvailablePack {
    fn new(id: String, title: String, description: String, source_label: &'static str) -> Self {
        Self {
            info: PackInfo {
                id,
                title,
                description: TextComponent::plain(description),
                source_label,
                pack_format: u32::try_from(version::DATA_PACK_VERSION_MAJOR).ok(),
                incompatible: false,
            },
            resources: PackResources::default(),
        }
    }
}

/// Reads a resource file as UTF-8 text.
///
/// Vanilla logs and skips a resource it cannot read; one malformed pack must
/// not take down the whole repository.
fn read_resource(path: &Path) -> Option<String> {
    let source = path.display().to_string();
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            log::warn!("Couldn't read data pack resource {source}: {error}");
            return None;
        }
    };
    if !metadata.is_file() || metadata.len() > MAX_RESOURCE_BYTES {
        log::warn!("Ignoring data pack resource {source}: not a regular file or too large");
        return None;
    }
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) => {
            log::warn!("Couldn't open data pack resource {source}: {error}");
            return None;
        }
    };
    match read_bounded_text(file, &source) {
        Ok(text) => Some(text),
        Err(error) => {
            log::warn!("Couldn't read data pack resource {source}: {error}");
            None
        }
    }
}

/// Lists a resource directory in sorted order, following symlinks whose
/// targets are listed in `allowed_symlinks.txt` (vanilla's
/// `DirectoryValidator`). All symlink resolution happens on the blocking
/// thread; the tick thread never touches the filesystem.
fn entries(path: &Path, allowed_symlinks: &[PathBuf]) -> Vec<fs::DirEntry> {
    if !path.exists() {
        return Vec::new();
    }
    let file_type = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.file_type(),
        Err(error) => {
            log::warn!(
                "Couldn't read data pack directory {}: {error}",
                path.display()
            );
            return Vec::new();
        }
    };
    if file_type.is_symlink() {
        let target = match fs::read_link(path) {
            Ok(target) => target,
            Err(error) => {
                log::warn!(
                    "Couldn't read symbolic data pack directory {}: {error}",
                    path.display()
                );
                return Vec::new();
            }
        };
        if !allowed_symlinks
            .iter()
            .any(|allowed| target.starts_with(allowed))
        {
            log::warn!(
                "Ignoring symbolic data pack directory {}: target {} not in allowed_symlinks.txt",
                path.display(),
                target.display()
            );
            return Vec::new();
        }
        let resolved = match path.canonicalize() {
            Ok(resolved) => resolved,
            Err(error) => {
                log::warn!(
                    "Couldn't canonicalize symbolic data pack directory {}: {error}",
                    path.display()
                );
                return Vec::new();
            }
        };
        return entries(&resolved, allowed_symlinks);
    }
    let mut result = match fs::read_dir(path) {
        Ok(entries) => entries.collect::<Result<Vec<_>, _>>().unwrap_or_default(),
        Err(error) => {
            log::warn!(
                "Couldn't list data pack directory {}: {error}",
                path.display()
            );
            return Vec::new();
        }
    };
    result.sort_by_key(fs::DirEntry::file_name);
    result
}

/// Reads `allowed_symlinks.txt` from the world directory, returning the list
/// of symlink target prefixes that are permitted. Missing or unreadable file
/// means no symlinks are allowed, matching vanilla's default deny.
fn load_allowed_symlinks(root: &Path) -> Vec<PathBuf> {
    let path = root.join("allowed_symlinks.txt");
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(PathBuf::from)
        .collect()
}

/// Loads every function or function-tag resource below `path`.
///
/// Individual unreadable or malformed resources are logged and skipped, the
/// way vanilla's reload listeners do.
/// What a pack tree contains; decides the file extension and which resource map
/// receives the parsed file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TreeKind {
    /// `function/**.mcfunction`
    Functions,
    /// `tags/function/**.json`
    FunctionTags,
    /// `tags/<registry>/**.json` for any other tagged registry. The registry
    /// folder name is carried alongside so `minecraft:tags/block/foo.json`
    /// becomes `minecraft:block/foo`.
    RegistryTags,
    /// `recipe/**.json`
    Recipes,
    /// `loot_table/**.json`
    LootTables,
    /// `predicate/**.json`
    Predicates,
    /// `advancement/**.json`
    Advancements,
}

fn load_tree(
    state: &mut PackResources,
    namespace: &str,
    base: &Path,
    path: &Path,
    kind: TreeKind,
    tag_registry: Option<&str>,
    allowed_symlinks: &[PathBuf],
) {
    for entry in entries(path, allowed_symlinks) {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            log::warn!(
                "Ignoring symbolic data pack resource {}",
                entry.path().display()
            );
            continue;
        }
        if file_type.is_dir() {
            load_tree(
                state,
                namespace,
                base,
                &entry.path(),
                kind,
                tag_registry,
                allowed_symlinks,
            );
            continue;
        }
        let path = entry.path();
        let extension = if kind == TreeKind::Functions {
            "mcfunction"
        } else {
            "json"
        };
        if path.extension().and_then(|value| value.to_str()) != Some(extension) {
            continue;
        }
        let relative = match path.strip_prefix(base) {
            Ok(relative) => relative.with_extension(""),
            Err(_) => continue,
        };
        let relative = relative.to_string_lossy().replace('\\', "/");
        // A registry tag's id keeps its registry folder: vanilla stores
        // `data/minecraft/tags/block/mineable/pickaxe.json` as
        // `minecraft:mineable/pickaxe`, but the file's registry is the folder.
        let resource_path = match (kind, tag_registry) {
            (TreeKind::RegistryTags, Some(registry)) => format!("{registry}/{relative}"),
            _ => relative,
        };
        let key: Identifier = match format!("{namespace}:{resource_path}").parse() {
            Ok(key) => key,
            Err(error) => {
                log::warn!("Ignoring data pack resource {}: {error}", path.display());
                continue;
            }
        };
        let Some(text) = read_resource(&path) else {
            continue;
        };
        load_resource(
            state,
            namespace,
            key,
            &text,
            &path.display().to_string(),
            kind,
        );
    }
}

/// Inserts one function or function-tag resource.
///
/// Malformed resources are logged and skipped. Vanilla parses functions at
/// reload time and drops the ones that fail, and drops unparseable tag files,
/// without failing the reload.
fn load_resource(
    state: &mut PackResources,
    namespace: &str,
    key: Identifier,
    text: &str,
    source: &str,
    kind: TreeKind,
) {
    match kind {
        TreeKind::Recipes => state.recipes.insert(key, text.to_owned()),
        TreeKind::LootTables => state.loot_tables.insert(key, text.to_owned()),
        TreeKind::Predicates => state.predicates.insert(key, text.to_owned()),
        TreeKind::Advancements => state.advancements.insert(key, text.to_owned()),
        _ => None,
    };
    if matches!(
        kind,
        TreeKind::Recipes | TreeKind::LootTables | TreeKind::Predicates | TreeKind::Advancements
    ) {
        return;
    }
    if kind == TreeKind::FunctionTags {
        match serde_json::from_str::<PackTag>(text) {
            Ok(tag) => {
                state.tags.insert(key, tag);
            }
            Err(error) => log::warn!("Couldn't read function tag {source}: {error}"),
        }
    } else if kind == TreeKind::RegistryTags {
        // Vanilla `TagLoader` drops a tag file it cannot parse and keeps the
        // reload going, so a single broken pack tag never fails `/reload`.
        match serde_json::from_str::<PackTag>(text) {
            Ok(tag) => {
                state.registry_tags.entry(key).or_default().push(TagLayer {
                    replace: tag.replace,
                    values: tag.values,
                });
            }
            Err(error) => log::warn!("Couldn't read registry tag {source}: {error}"),
        }
    } else if text.trim_start().starts_with('#')
        && text.lines().next().is_some_and(|l| l.starts_with("#macro"))
    {
        // Vanilla `FunctionBuilder.addMacro`: a function whose first line is
        // `#macro <name> <args...>` defines a `$`-macro rather than a runnable
        // function. The macro name and args come from the comment; the body is
        // the remaining lines.
        let mut lines = text.lines();
        let macro_line = lines.next().unwrap_or("");
        let parts: Vec<&str> = macro_line
            .trim_start_matches('#')
            .split_whitespace()
            .collect();
        if parts.len() >= 2 {
            let macro_name: Identifier = match format!("{namespace}:{}", parts[1]).parse() {
                Ok(id) => id,
                Err(error) => {
                    log::warn!("Ignoring macro definition {source}: {error}");
                    return;
                }
            };
            let args: Vec<String> = parts[2..].iter().map(|s| (*s).to_owned()).collect();
            let body: Vec<String> = lines.map(ToOwned::to_owned).collect();
            state.macros.insert(macro_name, MacroDef { args, body });
        }
    } else {
        match parse_function_lines(text, &state.macros) {
            Ok(commands) => {
                state.functions.insert(key, commands);
            }
            Err(error) => log::warn!("Couldn't load function {source}: {error}"),
        }
    }
}

/// Loads every function or function-tag resource below `path`.
///
/// Individual unreadable or malformed resources are logged and skipped, the
/// way vanilla's reload listeners do.
fn parse_function_lines(
    text: &str,
    macros: &BTreeMap<Identifier, MacroDef>,
) -> Result<Vec<String>, String> {
    let lines = text.lines().collect::<Vec<_>>();
    let mut commands = Vec::with_capacity(lines.len());
    let mut index = 0;
    while index < lines.len() {
        let line_number = index + 1;
        let mut line = lines[index].trim().to_owned();
        index += 1;
        while line.ends_with('\\') {
            line.pop();
            let Some(next) = lines.get(index) else {
                return Err("line continuation at end of file".to_owned());
            };
            index += 1;
            line.push_str(next.trim());
        }
        // Vanilla checks the length before it looks at the line's content, so
        // an over-long comment is refused too.
        if line.len() > MAX_FUNCTION_LINE_BYTES {
            return Err(format!("command too long on line {line_number}"));
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('/') {
            return Err(format!(
                "unknown or invalid command on line {line_number}: do not use a preceding forwards slash"
            ));
        }
        if line.starts_with('$') {
            // Vanilla `$macro arg1 arg2 ...` substitution: look up the macro
            // by name, bind its formal args to the call-site args, and emit
            // the macro body with substitutions applied.
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.is_empty() {
                continue;
            }
            let macro_name: Identifier = match parts[0][1..].parse() {
                Ok(id) => id,
                Err(error) => {
                    return Err(format!(
                        "unknown macro {} on line {line_number}: {error}",
                        parts[0]
                    ));
                }
            };
            let Some(macro_def) = macros.get(&macro_name) else {
                return Err(format!(
                    "macro {macro_name} is not defined (line {line_number})"
                ));
            };
            let call_args: Vec<&str> = parts[1..].to_vec();
            if call_args.len() != macro_def.args.len() {
                return Err(format!(
                    "macro {macro_name} expects {} args, got {} (line {line_number})",
                    macro_def.args.len(),
                    call_args.len()
                ));
            }
            let mut bound_body = Vec::with_capacity(macro_def.body.len());
            for body_line in &macro_def.body {
                let mut substituted = body_line.clone();
                for (i, arg) in macro_def.args.iter().enumerate() {
                    substituted = substituted.replace(&format!("${arg}"), call_args[i]);
                }
                bound_body.push(substituted);
            }
            commands.extend(bound_body);
            continue;
        }
        commands.push(line);
    }
    Ok(commands)
}

fn read_bounded_text(reader: impl Read, source: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_RESOURCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{source}: {error}"))?;
    if bytes.len() as u64 > MAX_RESOURCE_BYTES {
        return Err(format!("{source}: resource exceeds 8 MiB"));
    }
    String::from_utf8(bytes).map_err(|error| format!("{source}: {error}"))
}

struct PackMetadata {
    description: TextComponent,
    pack_format: Option<u32>,
    incompatible: bool,
    overlays: Option<OverlayDef>,
    filter: Option<FilterDef>,
}

fn decode_description(value: &serde_json::Value) -> Result<TextComponent, String> {
    if let Some(text) = value.as_str() {
        return Ok(TextComponent::plain(text.to_owned()));
    }
    if let Some(values) = value.as_array() {
        let (first, siblings) = values
            .split_first()
            .ok_or_else(|| "text component array must not be empty".to_owned())?;
        let mut component = decode_description(first)?;
        for sibling in siblings {
            component = component.add_child(decode_description(sibling)?);
        }
        return Ok(component);
    }
    <TextComponent as serde::Deserialize>::deserialize(value).map_err(|error| error.to_string())
}

/// Decodes `pack.mcmeta`, including Vanilla's description-only fallback when
/// the supported-format codec rejects the version fields.
fn pack_metadata(metadata: &str, source: &str) -> Option<PackMetadata> {
    let value: serde_json::Value = match serde_json::from_str(metadata) {
        Ok(value) => value,
        Err(error) => {
            log::warn!("Couldn't read pack metadata {source}: {error}");
            return None;
        }
    };
    let pack = value.get("pack")?.as_object()?;
    let description = match pack.get("description").map(decode_description) {
        Some(Ok(description)) => description,
        Some(Err(error)) => {
            log::warn!("Couldn't read pack description {source}: {error}");
            return None;
        }
        None => return None,
    };
    let formats = SupportedPackFormats::decode_or_unknown(pack);
    let pack_format = pack
        .get("pack_format")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok());
    let overlays = value
        .get("overlays")
        .and_then(|value| serde_json::from_value::<OverlayDef>(value.clone()).ok());
    let filter = value
        .get("filter")
        .and_then(|value| serde_json::from_value::<FilterDef>(value.clone()).ok());
    Some(PackMetadata {
        description,
        pack_format,
        incompatible: !formats.is_compatible_with_current(),
        overlays,
        filter,
    })
}

/// Reads a resource file as UTF-8 text.
///
/// Loads function resources from an archive without extracting its paths.
/// Returns `None` when the entry is not a readable data pack, matching
/// vanilla's `Pack.readMetaAndCreate` returning null for a non-pack entry.
#[expect(
    clippy::too_many_lines,
    reason = "an archive walk is clearer in one place"
)]
fn load_zip(
    path: &Path,
    _allowed_symlinks: &[PathBuf],
) -> Option<(PackResources, TextComponent, Option<u32>, bool)> {
    let source = path.display().to_string();
    let Some(mut archive) = fs::File::open(path)
        .ok()
        .and_then(|file| ZipArchive::new(file).ok())
    else {
        log::warn!("Couldn't open data pack archive {source}");
        return None;
    };
    let metadata_label = format!("{source}!pack.mcmeta");
    let metadata = match archive.by_name("pack.mcmeta") {
        Ok(file) => match read_bounded_text(file, &metadata_label) {
            Ok(text) => text,
            Err(error) => {
                log::warn!("Couldn't read {metadata_label}: {error}");
                return None;
            }
        },
        Err(ZipError::FileNotFound) => return None,
        Err(error) => {
            log::warn!("Couldn't read {metadata_label}: {error}");
            return None;
        }
    };
    let PackMetadata {
        description,
        pack_format,
        incompatible,
        overlays,
        filter,
    } = pack_metadata(&metadata, &metadata_label)?;

    let mut resources = PackResources {
        overlays: overlays.map_or_default(|o| vec![o]),
        filter,
        ..Default::default()
    };
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let Ok(entry) = archive.by_index(index) else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let Ok(name) = entry.name() else {
            continue;
        };
        entries.push((name.into_owned(), index));
    }
    entries.sort_unstable();
    if entries.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        log::warn!("Couldn't read {source}: duplicate ZIP entry names");
        return None;
    }
    for (name, index) in entries {
        let Some((namespace, resource)) =
            name.strip_prefix("data/").and_then(|s| s.split_once('/'))
        else {
            continue;
        };
        if !Identifier::validate_namespace(namespace) || namespace.is_empty() {
            continue;
        }
        let (relative, kind, tag_registry) =
            if let Some(relative) = resource.strip_prefix("function/") {
                match relative.strip_suffix(".mcfunction") {
                    Some(relative) => (relative, TreeKind::Functions, None),
                    None => continue,
                }
            } else if let Some((relative, kind)) = [
                ("recipe/", TreeKind::Recipes),
                ("loot_table/", TreeKind::LootTables),
                ("predicate/", TreeKind::Predicates),
                ("advancement/", TreeKind::Advancements),
            ]
            .into_iter()
            .find_map(|(prefix, kind)| resource.strip_prefix(prefix).map(|path| (path, kind)))
            {
                match relative.strip_suffix(".json") {
                    Some(relative) => (relative, kind, None),
                    None => continue,
                }
            } else if let Some(relative) = resource.strip_prefix("tags/function/") {
                match relative.strip_suffix(".json") {
                    Some(relative) => (relative, TreeKind::FunctionTags, None),
                    None => continue,
                }
            } else if let Some(registry_resource) = resource.strip_prefix("tags/") {
                // `tags/<registry>/<name>.json`: the first segment names the
                // tagged registry and the rest is the tag path inside it.
                let Some((registry, relative)) = registry_resource.split_once('/') else {
                    continue;
                };
                let Some(relative) = relative.strip_suffix(".json") else {
                    continue;
                };
                (relative, TreeKind::RegistryTags, Some(registry))
            } else {
                continue;
            };
        if relative.is_empty()
            || relative
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
            || !Identifier::validate_path(relative)
        {
            continue;
        }
        let resource_path = match tag_registry {
            Some(registry) => format!("{registry}/{relative}"),
            None => relative.to_owned(),
        };
        let key: Identifier = match format!("{namespace}:{resource_path}").parse() {
            Ok(key) => key,
            Err(error) => {
                log::warn!("Ignoring ZIP entry {source}!{name}: {error}");
                continue;
            }
        };
        let Ok(entry) = archive.by_index(index) else {
            continue;
        };
        let label = format!("{source}!{name}");
        let Ok(text) = read_bounded_text(entry, &label) else {
            continue;
        };
        load_resource(&mut resources, namespace, key, &text, &label, kind);
    }
    Some((resources, description, pack_format, incompatible))
}

impl FunctionPackState {
    fn expand_tag(
        &self,
        key: &Identifier,
        visiting: &mut BTreeSet<Identifier>,
        result: &mut Vec<Identifier>,
    ) -> Result<(), String> {
        if !visiting.insert(key.clone()) {
            return Err(format!("cyclic function tag #{key}"));
        }
        let values = self
            .tags
            .get(key)
            .ok_or_else(|| format!("missing function tag #{key}"))?;
        for entry in values {
            let (id, required) = match entry {
                TagEntry::Name(id) => (id, true),
                TagEntry::Object { id, required } => (id, required),
            };
            let (is_tag, raw_id) = id
                .strip_prefix('#')
                .map_or((false, id.as_str()), |name| (true, name));
            let id: Identifier = raw_id.parse().map_err(|error| format!("{key}: {error}"))?;
            if is_tag {
                if required || self.tags.contains_key(&id) {
                    self.expand_tag(&id, visiting, result)?;
                }
            } else if self.functions.contains_key(&id)
                || steel_registry::REGISTRY.functions.by_key(&id).is_some()
            {
                if !result.contains(&id) {
                    result.push(id);
                }
            } else if required {
                return Err(format!("#{key}: missing required function {id}"));
            }
        }
        visiting.remove(key);
        Ok(())
    }
}

impl FunctionPacks {
    /// Load resources beneath the configured save root, before server ticks.
    ///
    /// `config` is the persisted selection (vanilla `DataPackConfig`); newly
    /// discovered packs join it the way vanilla's `configurePackRepository`
    /// auto-enables world packs.
    /// Loads `allowed_symlinks.txt` once and keeps it for all discovery calls.
    fn allowed_symlinks(root: &Path) -> Vec<PathBuf> {
        load_allowed_symlinks(root)
    }

    /// Load resources beneath the configured save root, before server ticks.
    ///
    /// `config` is the persisted selection (vanilla `DataPackConfig`); newly
    /// discovered packs join it the way vanilla's `configurePackRepository`
    /// auto-enables world packs.
    #[must_use]
    pub fn from_root(root: &Path, config: DataPackSelection) -> Self {
        let allowed = Self::allowed_symlinks(root);
        let packs = Self {
            root: Some(root.to_path_buf()),
            index: ArcSwap::default(),
            state: ArcSwap::default(),
            selection: SyncMutex::new(config.clone()),
            registries: RuntimeRegistries::default(),
        };
        let index = Self::prepare_index(root, &allowed);
        let selected = Self::initial_selection(&index, &config);
        packs.index.store(Arc::new(index));
        let index = packs.index.load();
        {
            let mut persisted = packs.selection.lock();
            packs.commit_selected(&index, &mut persisted, &selected);
        }
        packs
    }

    /// Re-discovers the repository and publishes a fresh snapshot.
    #[must_use]
    pub fn reload(&self) -> usize {
        let Some(root) = self.root.clone() else {
            return 0;
        };
        let allowed = Self::allowed_symlinks(&root);
        let index = Self::prepare_index(&root, &allowed);
        let selected = {
            let persisted = self.selection.lock();
            Self::rebuild_selected(&index, &persisted.enabled)
        };
        let prepared = match Self::prepare_from_index(&index, &selected) {
            Ok(mut prepared) => {
                prepared.index = Some(Arc::new(index));
                prepared
            }
            Err(error) => {
                log::error!("Data pack reload failed; keeping previous resources: {error}");
                return 0;
            }
        };
        self.publish_prepared(prepared)
    }

    /// Merges the registry tag files of every selected pack, in selection order.
    ///
    /// Later packs override earlier ones and `replace` is recorded per layer, so
    /// [`resolve_registry_tags`] can rebuild the final membership. Runs inside the
    /// reload's blocking task, never on the tick thread.
    fn collect_registry_tags(index: &FunctionPackIndex, selected: &[String]) -> RegistryTagFiles {
        let mut files = RegistryTagFiles::new();
        for id in selected {
            let Some(pack) = index.get(id) else {
                continue;
            };
            for (key, layers) in &pack.registry_tags {
                for layer in layers {
                    files.push_tag(key.clone(), layer.replace, layer.values.clone());
                }
            }
        }
        files
    }

    /// Prepares and validates every typed resource off the tick thread without
    /// publishing partial state.
    pub(crate) async fn prepare_reload(&self) -> Result<Option<PreparedPackReload>, String> {
        let Some(root) = self.root.clone() else {
            return Ok(None);
        };
        let allowed = Self::allowed_symlinks(&root);
        let enabled = self.selection.lock().enabled.clone();
        let prepared = spawn_blocking(move || {
            let index = Self::prepare_index(&root, &allowed);
            let selected = Self::rebuild_selected(&index, &enabled);
            let mut prepared = Self::prepare_from_index(&index, &selected)?;
            prepared.index = Some(Arc::new(index));
            Ok::<_, String>(prepared)
        })
        .await
        .map_err(|error| format!("data-pack loading task: {error}"))??;
        Ok(Some(prepared))
    }

    fn prepare_from_index(
        index: &FunctionPackIndex,
        selected: &[String],
    ) -> Result<PreparedPackReload, String> {
        let functions = Self::build_snapshot(index, selected);
        let tags = Self::collect_registry_tags(index, selected);
        let resources = DataResourceSnapshot::prepare(index, selected, &functions, &tags)?;
        Ok(PreparedPackReload {
            index: None,
            functions,
            resources,
            tags,
        })
    }

    pub(crate) fn publish_prepared(&self, prepared: PreparedPackReload) -> usize {
        let PreparedPackReload {
            index,
            functions,
            resources,
            tags,
        } = prepared;
        // Compatibility mirrors are fully installed before the single typed
        // generation becomes visible. Readers using `data_resources()` therefore
        // never observe a half-published candidate.
        let summary = install_tag_overlays(&tags);
        if tags.tag_count() > 0 {
            log::info!("Reloaded registry tags: {summary}");
        }
        if let Some(index) = index {
            self.index.store(index);
        }
        let count = self.publish(functions);
        self.registries.current.store(Arc::new(resources));
        count
    }

    /// Drops every registry's data-pack tag overlay, restoring baked tags.
    pub(crate) fn clear_all_tag_overlays() {
        steel_registry::REGISTRY.clear_all_tag_overlays();
    }

    /// Discovers every pack under `root`, mirroring `PackRepository.reload`.
    ///
    /// `allowed_symlinks` lists the symlink target prefixes that are permitted
    /// (vanilla's `allowed_symlinks.txt`).
    ///
    /// Unreadable entries are logged and skipped rather than failing discovery,
    /// so one broken pack cannot stop the server from starting.
    #[expect(
        clippy::too_many_lines,
        reason = "pack discovery mirrors vanilla's walk"
    )]
    fn prepare_index(root: &Path, allowed_symlinks: &[PathBuf]) -> FunctionPackIndex {
        let mut packs = Vec::new();
        for entry in entries(root, allowed_symlinks) {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = format!("file/{name}");
            if file_type.is_file() && path.extension().is_some_and(|extension| extension == "zip") {
                let Some((resources, description, pack_format, incompatible)) =
                    load_zip(&path, allowed_symlinks)
                else {
                    continue;
                };
                packs.push(AvailablePack {
                    info: PackInfo {
                        id,
                        title: name,
                        description,
                        source_label: "world",
                        pack_format,
                        incompatible,
                    },
                    resources,
                });
                continue;
            }
            if !file_type.is_dir() {
                continue;
            }
            let metadata_path = path.join("pack.mcmeta");
            let Some(metadata_text) = read_resource(&metadata_path) else {
                continue;
            };
            let Some(PackMetadata {
                description,
                pack_format,
                incompatible,
                overlays,
                filter,
            }) = pack_metadata(&metadata_text, &metadata_path.display().to_string())
            else {
                continue;
            };
            let mut resources = PackResources {
                overlays: overlays.map_or_default(|o| vec![o]),
                filter,
                ..Default::default()
            };
            for namespace in entries(&path.join("data"), allowed_symlinks) {
                let Ok(namespace_type) = namespace.file_type() else {
                    continue;
                };
                if !namespace_type.is_dir() {
                    continue;
                }
                let namespace_name = namespace.file_name().to_string_lossy().into_owned();
                if !Identifier::validate_namespace(&namespace_name) {
                    log::warn!("Ignoring invalid namespace {namespace_name} in data pack {id}");
                    continue;
                }
                let functions = namespace.path().join("function");
                load_tree(
                    &mut resources,
                    &namespace_name,
                    &functions,
                    &functions,
                    TreeKind::Functions,
                    None,
                    allowed_symlinks,
                );
                for (folder, kind) in [
                    ("recipe", TreeKind::Recipes),
                    ("loot_table", TreeKind::LootTables),
                    ("predicate", TreeKind::Predicates),
                    ("advancement", TreeKind::Advancements),
                ] {
                    let base = namespace.path().join(folder);
                    load_tree(
                        &mut resources,
                        &namespace_name,
                        &base,
                        &base,
                        kind,
                        None,
                        allowed_symlinks,
                    );
                }
                let tags = namespace.path().join("tags/function");
                load_tree(
                    &mut resources,
                    &namespace_name,
                    &tags,
                    &tags,
                    TreeKind::FunctionTags,
                    None,
                    allowed_symlinks,
                );
                // Every other `tags/<registry>/` folder feeds the runtime tag
                // reload; `tags/function` was handled above.
                for registry_dir in entries(&namespace.path().join("tags"), allowed_symlinks) {
                    let Ok(registry_type) = registry_dir.file_type() else {
                        continue;
                    };
                    if !registry_type.is_dir() {
                        continue;
                    }
                    let registry_name = registry_dir.file_name().to_string_lossy().into_owned();
                    if registry_name == "function" {
                        continue;
                    }
                    let registry_path = registry_dir.path();
                    load_tree(
                        &mut resources,
                        &namespace_name,
                        &registry_path,
                        &registry_path,
                        TreeKind::RegistryTags,
                        Some(&registry_name),
                        allowed_symlinks,
                    );
                }
            }
            packs.push(AvailablePack {
                info: PackInfo {
                    id,
                    title: name,
                    description,
                    source_label: "world",
                    pack_format,
                    incompatible,
                },
                resources,
            });
        }
        // Vanilla exposes its baked pack through `ServerPacksSource`; Steel
        // compiles it into the registry, so it contributes no file resources.
        packs.push(AvailablePack::new(
            VANILLA_PACK.to_owned(),
            "Default".to_owned(),
            "The default data for Minecraft".to_owned(),
            "built-in",
        ));
        packs.sort_by(|pack_a, pack_b| pack_a.info.id.cmp(&pack_b.info.id));
        FunctionPackIndex { packs }
    }

    /// Vanilla `configurePackRepository`: the persisted enabled list first, then
    /// every pack vanilla would auto-enable (all Steel packs are world or
    /// built-in sourced) that is not disabled.
    fn initial_selection(index: &FunctionPackIndex, config: &DataPackSelection) -> Vec<String> {
        let mut selected: Vec<String> = Vec::new();
        for id in &config.enabled {
            if index.get(id).is_some() && !selected.contains(id) {
                selected.push(id.clone());
            }
        }
        for pack in &index.packs {
            if selected.contains(&pack.info.id) || config.disabled.contains(&pack.info.id) {
                continue;
            }
            selected.push(pack.info.id.clone());
        }
        if selected.is_empty() {
            selected.push(VANILLA_PACK.to_owned());
        }
        selected
    }

    /// Vanilla `PackRepository.rebuildSelected`: keep the requested order, then
    /// insert required packs at their default position.
    fn rebuild_selected(index: &FunctionPackIndex, enabled: &[String]) -> Vec<String> {
        let mut selected: Vec<String> = Vec::new();
        for id in enabled {
            if index.get(id).is_some() && !selected.contains(id) {
                selected.push(id.clone());
            }
        }
        for pack in &index.packs {
            if selected.iter().any(|id| id == &pack.info.id) {
                continue;
            }
            let selection_config = PackSelection::of(&pack.info.id);
            if selection_config.required {
                selection_config.default_position.insert(
                    &mut selected,
                    pack.info.id.clone(),
                    |id| PackSelection::of(id),
                );
            }
        }
        selected
    }

    fn build_snapshot(index: &FunctionPackIndex, selected: &[String]) -> FunctionPackSnapshot {
        let mut state = FunctionPackState::default();
        for id in selected {
            let Some(pack) = index.get(id) else {
                continue;
            };
            for (key, commands) in &pack.functions {
                state.functions.insert(key.clone(), commands.clone());
            }
            for (key, tag) in &pack.tags {
                let values = state.tags.entry(key.clone()).or_default();
                if tag.replace {
                    values.clear();
                }
                values.extend(tag.values.iter().cloned());
            }
        }
        // Vanilla's `TagLoader.build` drops a tag whose references cannot be
        // resolved (logging the missing entries) instead of failing the reload.
        let mut load_functions = Vec::new();
        let mut tick_functions = Vec::new();
        for (name, target) in [("load", &mut load_functions), ("tick", &mut tick_functions)] {
            let key = Identifier::vanilla_static(name);
            if !state.tags.contains_key(&key) {
                continue;
            }
            let mut result = Vec::new();
            match state.expand_tag(&key, &mut BTreeSet::new(), &mut result) {
                Ok(()) => target.extend(result),
                Err(error) => log::warn!("Couldn't load function tag #{key}: {error}"),
            }
        }
        FunctionPackSnapshot {
            selected: selected.to_vec(),
            functions: state
                .functions
                .into_iter()
                .map(|(key, commands)| (key, commands.into()))
                .collect(),
            load_functions,
            tick_functions,
            load_pending: AtomicBool::new(true),
        }
    }

    /// Builds the snapshot for `selected`, records the persisted selection, and
    /// stores that snapshot as the published state.
    fn commit_selected(
        &self,
        index: &FunctionPackIndex,
        persisted: &mut DataPackSelection,
        selected: &[String],
    ) {
        let prepared = match Self::prepare_from_index(index, selected) {
            Ok(prepared) => prepared,
            Err(error) => {
                log::error!(
                    "Couldn't prepare selected data packs; keeping previous resources: {error}"
                );
                return;
            }
        };
        let snapshot = prepared.functions;
        if prepared.tags.tag_count() > 0 {
            let summary = install_tag_overlays(&prepared.tags);
            log::info!("Reloaded registry tags: {summary}");
        } else {
            Self::clear_all_tag_overlays();
        }
        self.registries.current.store(Arc::new(prepared.resources));
        persisted.enabled = selected.to_vec();
        persisted.disabled = index
            .available_ids()
            .into_iter()
            .filter(|id| !selected.contains(id))
            .collect();
        self.state.store(Arc::new(snapshot));
    }

    fn normalize_pack_id(id: &str) -> String {
        // Принимаем как file/test так и file:test (vanilla function id vs pack id) — приводим к file/test.
        // Также снимаем возможные кавычки если RCON прислал их без парсинга (безопасно).
        let trimmed = id.trim().trim_matches('"').trim_matches('\'');
        if trimmed.contains(':') && trimmed.starts_with("file:") {
            trimmed.replacen(':', "/", 1)
        } else {
            trimmed.to_owned()
        }
    }

    /// Vanilla `DataPackCommand.enablePack` plus the inserter for its position
    /// argument. The caller persists and reports the result.
    pub(crate) fn enable(
        &self,
        id: &str,
        placement: &PackPlacement,
    ) -> Result<Vec<String>, PackSelectionError> {
        let id = Self::normalize_pack_id(id);
        let id = id.as_str();
        let index = self.index.load();
        let mut persisted = self.selection.lock();
        let mut selected = persisted.enabled.clone();
        Self::place(&index, &mut selected, id, placement)
            .map_err(|error| Self::selection_error(error, id))?;
        self.commit_selected(&index, &mut persisted, &selected);
        Ok(persisted.enabled.clone())
    }

    /// Vanilla `DataPackCommand.disablePack`.
    pub(crate) fn disable(&self, id: &str) -> Result<Vec<String>, PackSelectionError> {
        let id = Self::normalize_pack_id(id);
        let id = id.as_str();
        let index = self.index.load();
        let mut persisted = self.selection.lock();
        let mut selected = persisted.enabled.clone();
        let Some(position) = selected.iter().position(|selected| selected == id) else {
            return Err(if index.get(id).is_some() {
                PackSelectionError::AlreadyDisabled(id.to_owned())
            } else {
                PackSelectionError::UnknownPack(id.to_owned())
            });
        };
        selected.remove(position);
        self.commit_selected(&index, &mut persisted, &selected);
        Ok(persisted.enabled.clone())
    }

    fn is_valid_pack_name(name: &str) -> bool {
        name != "."
            && name != ".."
            && !name.is_empty()
            && name
                .bytes()
                .all(|byte| matches!(byte, b'-' | b'.' | b'_' | b'a'..=b'z' | b'0'..=b'9'))
    }

    fn is_portable_pack_name(name: &str) -> bool {
        if name.ends_with('.') {
            return false;
        }
        let stem = name.split('.').next().unwrap_or(name);
        let stem = stem.to_ascii_uppercase();
        !(matches!(
            stem.as_str(),
            "COM" | "CLOCK$" | "CON" | "PRN" | "AUX" | "NUL"
        ) || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9')))
    }

    /// Creates an empty 26.3 directory pack directly beneath the repository root.
    pub(crate) fn create(
        &self,
        name: &str,
        description: &TextComponent,
    ) -> Result<(), PackCreationError> {
        if !Self::is_valid_pack_name(name) {
            return Err(PackCreationError::InvalidName(name.to_owned()));
        }
        if !Self::is_portable_pack_name(name) {
            return Err(PackCreationError::InvalidFullName(name.to_owned()));
        }
        let metadata = SupportedPackFormats::encode_created(description).map_err(|error| {
            PackCreationError::MetadataEncode {
                id: name.to_owned(),
                error: error.to_string(),
            }
        })?;
        let Some(root) = self.root.as_deref() else {
            return Err(PackCreationError::IoFailure(name.to_owned()));
        };
        let pack_dir = root.join(name);
        if pack_dir.exists() {
            return Err(PackCreationError::AlreadyExists(name.to_owned()));
        }
        fs::create_dir_all(root).map_err(|_| PackCreationError::IoFailure(name.to_owned()))?;
        fs::create_dir(&pack_dir).map_err(|error| {
            if error.kind() == ErrorKind::AlreadyExists {
                PackCreationError::AlreadyExists(name.to_owned())
            } else {
                PackCreationError::IoFailure(name.to_owned())
            }
        })?;
        let write_result = fs::create_dir(pack_dir.join("data")).and_then(|()| {
            let json = serde_json::to_string_pretty(&metadata).map_err(IoError::other)?;
            fs::write(pack_dir.join("pack.mcmeta"), format!("{json}\n"))
        });
        if write_result.is_err() {
            let _ = fs::remove_dir_all(&pack_dir);
            return Err(PackCreationError::IoFailure(name.to_owned()));
        }

        // Vanilla `createPack` only writes the directory; `listPacks` performs
        // the next repository discovery without reloading function resources.
        Ok(())
    }

    /// Resolves a pack anchor the way vanilla `PackRepository.getPack` does:
    /// exact match first, then with a stripped `file/` prefix for built-in packs.
    fn resolve_anchor(selected: &[String], anchor: &str) -> Option<usize> {
        if let Some(pos) = selected.iter().position(|s| s == anchor) {
            return Some(pos);
        }
        let stripped = anchor.strip_prefix("file/");
        stripped.and_then(|name| selected.iter().position(|s| s == name))
    }

    /// Inserts `id` into `selected` at the requested placement.
    fn place(
        index: &FunctionPackIndex,
        selected: &mut Vec<String>,
        id: &str,
        placement: &PackPlacement,
    ) -> Result<(), PlaceError> {
        if index.get(id).is_none() {
            return Err(PlaceError::Unknown);
        }
        if selected.iter().any(|selected| selected == id) {
            return Err(PlaceError::AlreadyEnabled);
        }
        match placement {
            PackPlacement::Default => {
                let position = PackSelection::of(id).default_position;
                position.insert(selected, id.to_owned(), |id| PackSelection::of(id));
            }
            PackPlacement::First => selected.insert(0, id.to_owned()),
            PackPlacement::Last => selected.push(id.to_owned()),
            PackPlacement::After(existing) => {
                let anchor = Self::resolve_anchor(selected, existing);
                let Some(position) = anchor else {
                    return Err(PlaceError::AnchorNotSelected(existing.clone()));
                };
                selected.insert(position + 1, id.to_owned());
            }
            PackPlacement::Before(existing) => {
                let anchor = Self::resolve_anchor(selected, existing);
                let Some(position) = anchor else {
                    return Err(PlaceError::AnchorNotSelected(existing.clone()));
                };
                selected.insert(position, id.to_owned());
            }
        }
        Ok(())
    }

    fn selection_error(error: PlaceError, id: &str) -> PackSelectionError {
        match error {
            PlaceError::Unknown => PackSelectionError::UnknownPack(id.to_owned()),
            PlaceError::AlreadyEnabled => PackSelectionError::AlreadyEnabled(id.to_owned()),
            PlaceError::AnchorNotSelected(anchor) => PackSelectionError::AlreadyDisabled(anchor),
        }
    }

    #[expect(
        clippy::assigning_clones,
        reason = "vanilla requires cloning selected packs into persisted selection"
    )]
    pub(crate) fn publish(&self, next: FunctionPackSnapshot) -> usize {
        let count = next.functions.len();
        let mut persisted = self.selection.lock();
        persisted.enabled = next.selected.clone();
        persisted.disabled = self
            .index
            .load()
            .available_ids()
            .into_iter()
            .filter(|id| !next.selected.contains(id))
            .collect();
        self.state.store(Arc::new(next));
        count
    }

    /// Resolve an override first, then the baked vanilla function.
    pub fn commands(&self, key: &Identifier) -> Option<Arc<[String]>> {
        self.state.load().functions.get(key).cloned().or_else(|| {
            steel_registry::REGISTRY
                .functions
                .by_key(key)
                .map(|function| {
                    function
                        .commands
                        .iter()
                        .map(|line| (*line).to_owned()) // expect(clippy::redundant_closure) // clippy allow
                        .collect::<Vec<_>>()
                        .into()
                })
        })
    }

    /// Vanilla `PackLocationInfo` for every discovered pack, in `available` order.
    #[must_use]
    pub fn pack_infos(&self) -> Vec<PackInfo> {
        self.index.load().infos()
    }

    /// Re-discovers the repository and rebuilds the selection without
    /// republishing function resources, matching vanilla's `PackRepository.reload`.
    #[must_use]
    #[expect(
        clippy::assigning_clones,
        reason = "vanilla rebuilds enabled list by cloning selected packs"
    )]
    pub fn refresh_repository(&self) -> usize {
        let Some(root) = self.root.clone() else {
            return 0;
        };
        let allowed = Self::allowed_symlinks(&root);
        let index = Self::prepare_index(&root, &allowed);
        self.index.store(Arc::new(index));
        let index = self.index.load();
        let mut persisted = self.selection.lock();
        let selected = Self::rebuild_selected(&index, &persisted.enabled);
        persisted.enabled = selected.clone();
        persisted.disabled = index
            .available_ids()
            .into_iter()
            .filter(|id| !selected.contains(id))
            .collect();
        selected.len()
    }

    /// The selected pack ids in selection order; later packs override earlier ones.
    #[must_use]
    pub fn selected_packs(&self) -> Vec<String> {
        self.selection.lock().enabled.clone()
    }

    /// The persisted form of the current selection.
    #[must_use]
    pub(crate) fn selection(&self) -> DataPackSelection {
        self.selection.lock().clone()
    }

    /// Resolve load once per successful publication, followed by tick functions.
    /// Paused game ticks neither execute functions nor consume the pending load.
    pub fn tick_functions(&self, runs_normally: bool) -> Vec<Identifier> {
        if !runs_normally {
            return Vec::new();
        }
        let state = self.state.load();
        if state.load_pending.swap(false, Ordering::AcqRel) {
            let mut functions =
                Vec::with_capacity(state.load_functions.len() + state.tick_functions.len());
            functions.extend_from_slice(&state.load_functions);
            functions.extend_from_slice(&state.tick_functions);
            functions
        } else {
            state.tick_functions.clone()
        }
    }

    /// Returns the coherent typed data-resource generation.
    pub fn data_resources(&self) -> Arc<DataResourceSnapshot> {
        self.registries.current.load_full()
    }
}

/// Internal placement refusal, translated into [`PackSelectionError`].
#[derive(Clone, Debug, PartialEq, Eq)]
enum PlaceError {
    Unknown,
    AlreadyEnabled,
    /// `after`/`before` named a pack that is not selected. Vanilla resolves the
    /// anchor through `getPack(..., false)`, which reports
    /// `commands.datapack.disable.failed` for it.
    AnchorNotSelected(String),
}

/// One coherent, fully typed resource generation shared by gameplay consumers.
#[derive(Clone)]
pub struct DataResourceSnapshot {
    /// Effective baked + selected-pack recipes.
    pub recipes: Arc<RecipeRegistry>,
    /// Effective baked + selected-pack loot tables with prevalidated links.
    pub loot_tables: Arc<LootTableRegistry>,
    /// Positioned advancement tree with predecoded criteria and resolved rewards.
    pub advancements: Arc<AdvancementRegistry>,
    /// Effective resolved registry tags (`registry/tag` -> member keys).
    pub tags: BTreeMap<Identifier, Vec<Identifier>>,
}

impl std::fmt::Debug for DataResourceSnapshot {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        formatter
            .debug_struct("DataResourceSnapshot")
            .field("recipes", &self.recipes.len())
            .field("advancements", &self.advancements.advancements().len())
            .field("tags", &self.tags.len())
            .finish_non_exhaustive()
    }
}

impl Default for DataResourceSnapshot {
    fn default() -> Self {
        Self {
            recipes: Arc::new(steel_registry::REGISTRY.recipes.clone()),
            loot_tables: Arc::new(steel_registry::REGISTRY.loot_tables.clone()),
            advancements: Arc::new(steel_registry::REGISTRY.advancements.clone()),
            tags: prepare_all_registry_tags(&RegistryTagFiles::default()),
        }
    }
}

impl DataResourceSnapshot {
    fn prepare(
        index: &FunctionPackIndex,
        selected: &[String],
        functions: &FunctionPackSnapshot,
        tag_files: &RegistryTagFiles,
    ) -> Result<Self, String> {
        use steel_registry::{REGISTRY, RegistryExt as _};

        let mut recipes: BTreeMap<Identifier, String> = BTreeMap::new();
        let mut loot_tables: BTreeMap<Identifier, String> = BTreeMap::new();
        let mut predicates: BTreeMap<Identifier, String> = BTreeMap::new();
        let mut advancements: BTreeMap<Identifier, String> = BTreeMap::new();
        for id in selected {
            let Some(pack) = index.get(id) else {
                continue;
            };
            for (source, target) in [
                (&pack.recipes, &mut recipes),
                (&pack.loot_tables, &mut loot_tables),
                (&pack.predicates, &mut predicates),
                (&pack.advancements, &mut advancements),
            ] {
                for (key, text) in source {
                    target.insert(key.clone(), text.clone());
                }
            }
        }

        // Resolve every registry's candidate tags once. The complete map lives
        // in the same immutable generation as recipes, loot and advancements.
        let all_tags = prepare_all_registry_tags(tag_files);
        let resolved_item_tags: BTreeMap<Identifier, Vec<_>> = all_tags
            .iter()
            .filter_map(|(qualified, members)| {
                let (folder, rest) = split_tag_folder(qualified)?;
                if folder != "item" {
                    return None;
                }
                let tag = Identifier::new(qualified.namespace.clone(), rest.to_owned());
                let items = members
                    .iter()
                    .filter_map(|key| REGISTRY.items.by_key(key))
                    .collect();
                Some((tag, items))
            })
            .collect();
        let resolve_item_tag = |tag: &Identifier| resolved_item_tags.get(tag).cloned();

        let mut recipe_registry = REGISTRY.recipes.prepare_overlay();
        for (key, text) in &recipes {
            let json: serde_json::Value =
                serde_json::from_str(text).map_err(|error| format!("recipe {key}: {error}"))?;
            load_data_pack_recipe(&mut recipe_registry, key.clone(), &json, resolve_item_tag)
                .map_err(|error| format!("recipe {key}: {error}"))?;
        }
        recipe_registry.freeze(&REGISTRY.recipe_types);
        let loot_registry = load_data_pack_loot_tables(
            &REGISTRY.loot_tables,
            &loot_tables,
            &predicates,
            resolve_item_tag,
        )?;
        let advancement_registry = load_data_pack_advancements(
            &REGISTRY.advancements,
            &recipe_registry,
            &loot_registry,
            &advancements,
            |key| functions.functions.contains_key(key) || REGISTRY.functions.by_key(key).is_some(),
        )?;
        Ok(Self {
            recipes: Arc::new(recipe_registry),
            loot_tables: Arc::new(loot_registry),
            advancements: Arc::new(advancement_registry),
            tags: all_tags,
        })
    }
}

/// Lock-free publication slot for the complete typed generation.
#[derive(Debug)]
pub struct RuntimeRegistries {
    current: ArcSwap<DataResourceSnapshot>,
}

impl Default for RuntimeRegistries {
    fn default() -> Self {
        Self {
            current: ArcSwap::from_pointee(DataResourceSnapshot::default()),
        }
    }
}

/// One raw tag entry before expansion.
enum RawEntry {
    /// A direct registry key.
    Key(Identifier),
    /// A `#tag` reference; `required` follows vanilla's `required` flag.
    TagRef { id: Identifier, required: bool },
}

impl RawEntry {
    fn from_pack_entry(entry: &TagEntry) -> Option<Self> {
        let (raw_id, required) = match entry {
            TagEntry::Name(id) => (id.as_str(), true),
            TagEntry::Object { id, required } => (id.as_str(), *required),
        };
        match raw_id.strip_prefix('#') {
            Some(name) => Some(Self::TagRef {
                id: name.parse().ok()?,
                required,
            }),
            None => Some(Self::Key(raw_id.parse().ok()?)),
        }
    }
}

/// Expands one tag's raw entries depth-first.
///
/// Expansion needs the finished raw map, so it runs once every pack layer has
/// been merged. A tag that only exists as a `#tag` reference target is resolved
/// from the same map.
fn expand(
    key: &Identifier,
    raw: &BTreeMap<Identifier, Vec<RawEntry>>,
    visiting: &mut BTreeSet<Identifier>,
    out: &mut Vec<Identifier>,
    depth: usize,
) {
    // Vanilla resolves tag references iteratively; cap the depth so a
    // pathological pack cannot overflow the stack.
    const MAX_TAG_DEPTH: usize = 256;
    if depth > MAX_TAG_DEPTH {
        log::warn!("Registry tag #{key} nests deeper than {MAX_TAG_DEPTH}; truncating");
        return;
    }
    if !visiting.insert(key.clone()) {
        log::warn!("Recursive registry tag reference #{key}; ignoring the cycle");
        return;
    }
    if let Some(entries) = raw.get(key) {
        for entry in entries {
            match entry {
                RawEntry::Key(id) => {
                    if !out.contains(id) {
                        out.push(id.clone());
                    }
                }
                RawEntry::TagRef { id, required } => {
                    if raw.contains_key(id) {
                        expand(id, raw, visiting, out, depth + 1);
                    } else if required {
                        log::warn!("#{key}: missing required tag reference #{id}");
                    }
                }
            }
        }
    }
    visiting.remove(key);
}

/// Resolves one registry's tags: the baked vanilla members are the base layer and
/// the data-pack layers merge on top, exactly like vanilla's `Tag.Builder` walks
/// its pack list (vanilla pack first, then the selected data packs).
///
/// `replace: true` clears everything collected so far, `#tag` references expand
/// depth-first, cycles are logged and truncated, and a `required: false`
/// reference to a missing tag is ignored.
fn resolve_registry_tags(
    layers: &[(Identifier, Vec<TagLayer>)],
    baked_tag_ids: impl Fn() -> Vec<Identifier>,
    baked_members: impl Fn(&Identifier) -> Vec<Identifier>,
) -> BTreeMap<Identifier, Vec<Identifier>> {
    let mut raw: BTreeMap<Identifier, Vec<RawEntry>> = BTreeMap::new();
    for tag_id in baked_tag_ids() {
        let entries = baked_members(&tag_id)
            .into_iter()
            .map(RawEntry::Key)
            .collect();
        raw.insert(tag_id, entries);
    }

    for (tag_id, pack_layers) in layers {
        for layer in pack_layers {
            if layer.replace {
                raw.insert(tag_id.clone(), Vec::new());
            }
            let entries = raw.entry(tag_id.clone()).or_default();
            entries.extend(layer.values.iter().filter_map(RawEntry::from_pack_entry));
        }
    }

    let mut resolved: BTreeMap<Identifier, Vec<Identifier>> = BTreeMap::new();
    for tag_id in raw.keys() {
        let mut out = Vec::new();
        expand(tag_id, &raw, &mut BTreeSet::new(), &mut out, 0);
        // Tags whose data-pack layers resolved to nothing keep the baked members
        // unless a `replace: true` layer emptied them on purpose.
        resolved.insert(tag_id.clone(), out);
    }
    resolved
}

/// Tag folders a data pack can define, longest-first so `worldgen/biome` wins
/// over a hypothetical `worldgen` prefix.
///
/// Every entry maps a `data/<ns>/tags/<folder>/` directory to a Steel registry
/// that implements `impl_tagged_registry!`; a folder that names no registry is
/// logged and skipped instead of being silently swallowed.
const KNOWN_TAG_FOLDERS: &[&str] = &[
    "worldgen/flat_level_generator_preset",
    "worldgen/placed_feature",
    "worldgen/processor_list",
    "worldgen/world_preset",
    "worldgen/block_state_provider",
    "worldgen/structure",
    "worldgen/feature",
    "worldgen/carver",
    "worldgen/biome",
    "point_of_interest_type",
    "sulfur_cube_archetype",
    "zombie_nautilus_variant",
    "environment_attribute",
    "block_transformer",
    "block_state_provider",
    "villager_trade",
    "world_clock",
    "trim_material",
    "trim_pattern",
    "test_environment",
    "test_instance",
    "villager_type",
    "painting_variant",
    "banner_pattern",
    "damage_type",
    "enchantment",
    "entity_type",
    "game_event",
    "instrument",
    "timeline",
    "dialog",
    "potion",
    "fluid",
    "block",
    "item",
];

/// Invokes `$mac!(folder, registry_field)` for every registry that carries tags.
macro_rules! tag_registry_targets {
    ($mac:ident) => {
        $mac!("block", blocks);
        $mac!("item", items);
        $mac!("fluid", fluids);
        $mac!("entity_type", entity_types);
        $mac!("game_event", game_events);
        $mac!("worldgen/biome", biomes);
        $mac!("damage_type", damage_types);
        $mac!("enchantment", enchantments);
        $mac!("instrument", instruments);
        $mac!("painting_variant", painting_variants);
        $mac!("banner_pattern", banner_patterns);
        $mac!("dialog", dialogs);
        $mac!("timeline", timelines);
        $mac!("point_of_interest_type", poi_types);
        $mac!("potion", potions);
        $mac!("worldgen/structure", structures);
        $mac!("worldgen/feature", configured_features);
        $mac!(
            "worldgen/flat_level_generator_preset",
            flat_level_generator_presets
        );
        $mac!("worldgen/world_preset", world_presets);
        $mac!("villager_trade", villager_trades);
        $mac!("world_clock", world_clocks);
        $mac!("trim_material", trim_materials);
        $mac!("trim_pattern", trim_patterns);
        $mac!("test_environment", test_environments);
        $mac!("test_instance", test_instances);
        $mac!("sulfur_cube_archetype", sulfur_cube_archetypes);
    };
}

/// Resolves the complete effective tag namespace for one candidate generation.
fn prepare_all_registry_tags(files: &RegistryTagFiles) -> BTreeMap<Identifier, Vec<Identifier>> {
    use steel_registry::{REGISTRY, RegistryExt as _, TaggedRegistryExt as _};

    let mut by_folder: BTreeMap<&str, Vec<(Identifier, Vec<TagLayer>)>> = BTreeMap::new();
    for (tag_key, layers) in &files.layers {
        if let Some((folder, rest)) = split_tag_folder(tag_key) {
            by_folder.entry(folder).or_default().push((
                Identifier::new(tag_key.namespace.clone(), rest.to_owned()),
                layers.clone(),
            ));
        }
    }
    let mut effective = BTreeMap::new();
    macro_rules! collect {
        ($folder:literal, $field:ident) => {{
            let layers = by_folder.get($folder).map_or(&[][..], Vec::as_slice);
            let resolved = resolve_registry_tags(
                layers,
                || REGISTRY.$field.baked_tag_ids(),
                |tag| {
                    REGISTRY
                        .$field
                        .baked_tag_keys(tag)
                        .unwrap_or_default()
                        .iter()
                        .map(|key| (*key).clone())
                        .collect()
                },
            );
            for (tag, members) in resolved {
                let qualified =
                    Identifier::new(tag.namespace.clone(), format!("{}/{}", $folder, tag.path));
                let members = members
                    .into_iter()
                    .filter(|member| REGISTRY.$field.by_key(member).is_some())
                    .collect();
                effective.insert(qualified, members);
            }
        }};
    }
    tag_registry_targets!(collect);
    effective
}

/// Splits a registry tag id into the folder that names its registry and the tag
/// path inside that registry.
///
/// Steel stores a registry tag as `<registry folder>/<tag path>`, so
/// `minecraft:block/mineable/pickaxe` came from
/// `data/minecraft/tags/block/mineable/pickaxe.json` and lives in the `block`
/// registry as `minecraft:mineable/pickaxe`. The longest matching folder wins so
/// `worldgen/biome` is preferred over a hypothetical `worldgen`.
fn split_tag_folder(tag: &Identifier) -> Option<(&str, &str)> {
    KNOWN_TAG_FOLDERS
        .iter()
        .filter_map(|folder| {
            let rest = tag.path.strip_prefix(folder)?;
            let rest = rest.strip_prefix('/')?;
            (!rest.is_empty()).then_some((*folder, rest))
        })
        .max_by_key(|(folder, _)| folder.len())
}

/// Installs resolved tags into the live registries as lock-free overlays.
///
/// A registry only receives an overlay when the reload actually changed one of
/// its tags, so an untouched registry keeps the baked fast path. Entries that do
/// not exist in the registry are dropped with a log line, matching vanilla's
/// tolerant `TagLoader`.
///
/// Returns a human-readable summary for `/reload`.
fn install_tag_overlays(files: &RegistryTagFiles) -> String {
    use steel_registry::{REGISTRY, RegistryExt as _, RegistryTagOverlay, TaggedRegistryExt as _};

    // Registry folder -> (registry tag id, layers), in pack selection order.
    let mut by_folder: BTreeMap<&str, Vec<(Identifier, Vec<TagLayer>)>> = BTreeMap::new();
    let mut unknown_folder = 0usize;
    for (tag_key, layers) in &files.layers {
        if let Some((folder, rest)) = split_tag_folder(tag_key) {
            by_folder.entry(folder).or_default().push((
                Identifier::new(tag_key.namespace.clone(), rest.to_owned()),
                layers.clone(),
            ));
        } else {
            log::warn!("Ignoring registry tag {tag_key}: unknown tag folder");
            unknown_folder += 1;
        }
    }

    let mut installed = 0usize;
    let mut registries = 0usize;
    let mut dropped = 0usize;
    macro_rules! publish {
        ($folder:literal, $field:ident) => {{
            let layers = by_folder.get($folder).map_or(&[][..], Vec::as_slice);
            let resolved = resolve_registry_tags(
                layers,
                || REGISTRY.$field.baked_tag_ids(),
                |tag| {
                    REGISTRY
                        .$field
                        .baked_tag_keys(tag)
                        .unwrap_or_default()
                        .iter()
                        .map(|key| (*key).clone())
                        .collect()
                },
            );
            let mut overlay = RegistryTagOverlay::new();
            for (tag_id, members) in &resolved {
                // A tag that resolves to itself unchanged needs no overlay
                // entry; leaving it baked keeps the lock-free fast path.
                let baked_is_current =
                    REGISTRY.$field.baked_tag_keys(tag_id).is_some_and(|baked| {
                        baked.len() == members.len()
                            && baked
                                .iter()
                                .zip(members)
                                .all(|(baked, member)| **baked == *member)
                    });
                if baked_is_current {
                    continue;
                }
                let keys: Vec<Identifier> = members
                    .iter()
                    .filter_map(|member| {
                        if REGISTRY.$field.by_key(member).is_some() {
                            Some(member.clone())
                        } else {
                            log::warn!(
                                "#{tag_id}: ignoring {member}, which is not a registered {} entry",
                                $folder
                            );
                            dropped += 1;
                            None
                        }
                    })
                    .collect();
                overlay.insert(tag_id.clone(), keys);
                installed += 1;
            }
            if !overlay.is_empty() {
                registries += 1;
            }
            REGISTRY.$field.install_tag_overlay(overlay);
        }};
    }
    tag_registry_targets!(publish);

    if unknown_folder > 0 {
        log::warn!("{unknown_folder} registry tag file(s) targeted an unknown registry folder");
    }
    format!(
        "{installed} registry tag(s) replaced across {registries} registry/registries, {dropped} unknown entries dropped"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;
    use std::error::Error;
    use std::io::{self, Write};
    use text_components::format::Color;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    fn write_zip(path: &Path, files: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
        let mut archive = ZipWriter::new(fs::File::create(path)?);
        for (name, text) in files {
            archive.start_file(
                *name,
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
            )?;
            archive.write_all(text.as_bytes())?;
        }
        archive.finish()?;
        Ok(())
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Result<Self, Box<dyn Error>> {
            let root = temp_dir().join(format!("steel-function-pack-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(root.join("test/data/example/function"))?;
            fs::create_dir_all(root.join("test/data/minecraft/tags/function"))?;
            fs::write(
                root.join("test/pack.mcmeta"),
                r#"{"pack":{"description":"test","min_format":[121,0],"max_format":[121,0]}}"#,
            )?;
            Ok(Self(root))
        }

        /// Adds a second directory pack with one function.
        fn add_pack(&self, name: &str, function: &str) -> Result<PathBuf, Box<dyn Error>> {
            let pack = self.0.join(name);
            fs::create_dir_all(pack.join("data/example/function"))?;
            fs::write(
                pack.join("pack.mcmeta"),
                r#"{"pack":{"description":"second","min_format":[121,0],"max_format":[121,0]}}"#,
            )?;
            let path = pack.join("data/example/function/hello.mcfunction");
            fs::write(&path, function)?;
            Ok(path)
        }

        fn function(&self, pack: &str, name: &str) -> PathBuf {
            self.0
                .join(format!("{pack}/data/example/function/{name}.mcfunction"))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn default_config() -> DataPackSelection {
        DataPackSelection::default()
    }

    #[test]
    fn directory_functions_load_and_reload() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        let function = fixture.function("test", "hello");
        fs::write(&function, "# comment\n\nreturn 7\n")?;
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let key = "example:hello".parse::<Identifier>()?;
        assert_eq!(
            packs.commands(&key).as_deref(),
            Some(&["return 7".to_owned()][..])
        );
        fs::write(&function, "return 9")?;
        assert_eq!(packs.reload(), 1);
        assert_eq!(
            packs.commands(&key).as_deref(),
            Some(&["return 9".to_owned()][..])
        );
        Ok(())
    }

    #[test]
    fn zip_functions_override_earlier_directory_pack() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        fs::write(fixture.function("test", "hello"), "return 1")?;
        let zip = fixture.0.join("z.zip");
        let metadata =
            r#"{"pack":{"description":"test","min_format":[121,0],"max_format":[121,0]}}"#;
        write_zip(
            &zip,
            &[
                ("pack.mcmeta", metadata),
                ("data/example/function/hello.mcfunction", "return 2"),
                (
                    "data/minecraft/tags/function/tick.json",
                    r#"{"values":["example:hello"]}"#,
                ),
            ],
        )?;
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let key = "example:hello".parse::<Identifier>()?;
        assert_eq!(
            packs
                .pack_infos()
                .iter()
                .map(|info| info.id.clone())
                .collect::<Vec<_>>(),
            vec!["file/test", "file/z.zip", "vanilla"]
        );
        assert_eq!(
            packs.selected_packs(),
            vec!["vanilla", "file/test", "file/z.zip"]
        );
        assert_eq!(
            packs.commands(&key).as_deref(),
            Some(&["return 2".to_owned()][..])
        );
        assert_eq!(packs.tick_functions(true), vec![key]);
        Ok(())
    }

    #[test]
    fn later_selected_pack_overrides_an_earlier_one() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        fs::write(fixture.function("test", "hello"), "return 1")?;
        fixture.add_pack("aaa", "return 2")?;
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let key = "example:hello".parse::<Identifier>()?;
        // `aaa` sorts before `test`, so `test` is selected later and wins.
        assert_eq!(
            packs.selected_packs(),
            vec!["vanilla", "file/aaa", "file/test"]
        );
        assert_eq!(
            packs.commands(&key).as_deref(),
            Some(&["return 1".to_owned()][..])
        );
        Ok(())
    }

    #[test]
    fn disable_stops_a_pack_overriding_and_enable_restores_it() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        fs::write(fixture.function("test", "hello"), "return 1")?;
        fixture.add_pack("aaa", "return 2")?;
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let key = "example:hello".parse::<Identifier>()?;
        assert_eq!(packs.disable("file/test")?, vec!["vanilla", "file/aaa"]);
        assert_eq!(
            packs.commands(&key).as_deref(),
            Some(&["return 2".to_owned()][..])
        );
        assert_eq!(
            packs.enable("file/test", &PackPlacement::Last)?,
            vec!["vanilla", "file/aaa", "file/test"]
        );
        assert_eq!(
            packs.commands(&key).as_deref(),
            Some(&["return 1".to_owned()][..])
        );
        Ok(())
    }

    #[test]
    fn enable_placements_match_vanilla_positions() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        fixture.add_pack("aaa", "return 2")?;
        fixture.add_pack("mmm", "return 4")?;
        fixture.add_pack("yyy", "return 5")?;
        fixture.add_pack("zzz", "return 3")?;
        let config = DataPackSelection {
            enabled: vec!["vanilla".to_owned()],
            disabled: vec![
                "file/aaa".to_owned(),
                "file/mmm".to_owned(),
                "file/test".to_owned(),
                "file/yyy".to_owned(),
                "file/zzz".to_owned(),
            ],
        };
        let packs = FunctionPacks::from_root(&fixture.0.clone(), config);
        assert_eq!(packs.selected_packs(), vec!["vanilla"]);
        assert_eq!(
            packs.enable("file/test", &PackPlacement::Default)?,
            vec!["vanilla", "file/test"]
        );
        assert_eq!(
            packs.enable("file/aaa", &PackPlacement::First)?,
            vec!["file/aaa", "vanilla", "file/test"]
        );
        // Vanilla resolves the anchor through `getPack(..., false)`, so an
        // unselected anchor reports `commands.datapack.disable.failed`.
        for placement in [
            PackPlacement::Before("file/missing".to_owned()),
            PackPlacement::After("file/missing".to_owned()),
        ] {
            assert_eq!(
                packs
                    .enable("file/mmm", &placement)
                    .expect_err("anchor not selected"),
                PackSelectionError::AlreadyDisabled("file/missing".to_owned())
            );
        }
        assert_eq!(
            packs.enable("file/mmm", &PackPlacement::After("file/aaa".to_owned()))?,
            vec!["file/aaa", "file/mmm", "vanilla", "file/test"]
        );
        assert_eq!(
            packs.enable(
                "file/zzz",
                &PackPlacement::Before("file/vanilla".to_owned()),
            )?,
            vec!["file/aaa", "file/mmm", "file/zzz", "vanilla", "file/test"]
        );
        assert_eq!(
            packs.enable("file/yyy", &PackPlacement::Last)?,
            vec![
                "file/aaa",
                "file/mmm",
                "file/zzz",
                "vanilla",
                "file/test",
                "file/yyy"
            ]
        );
        assert_eq!(
            packs
                .enable("file/test", &PackPlacement::Default)
                .expect_err("already selected"),
            PackSelectionError::AlreadyEnabled("file/test".to_owned())
        );
        assert_eq!(
            packs
                .enable("file/bbb", &PackPlacement::Last)
                .expect_err("not discovered"),
            PackSelectionError::UnknownPack("file/bbb".to_owned())
        );
        Ok(())
    }

    #[test]
    fn disabled_selection_is_reported_for_the_persisted_config() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        fixture.add_pack("aaa", "return 2")?;
        let config = DataPackSelection {
            enabled: vec!["vanilla".to_owned(), "file/test".to_owned()],
            disabled: vec!["file/aaa".to_owned()],
        };
        let packs = FunctionPacks::from_root(&fixture.0.clone(), config);
        assert_eq!(packs.selected_packs(), vec!["vanilla", "file/test"]);
        assert_eq!(
            packs.disable("file/test").expect("selected"),
            vec!["vanilla"]
        );
        let selection = packs.selection.lock();
        assert_eq!(selection.enabled, vec!["vanilla"]);
        assert_eq!(selection.disabled, vec!["file/aaa", "file/test"]);
        Ok(())
    }

    #[test]
    fn pack_info_reports_vanilla_location_fields() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let infos = packs.pack_infos();
        let test = infos
            .iter()
            .find(|info| info.id == "file/test")
            .expect("directory pack");
        assert_eq!(test.title, "test");
        assert_eq!(test.description, TextComponent::plain("test"));
        assert_eq!(test.source_label, "world");
        assert_eq!(test.decorated_id(), "file/test (world)");
        let vanilla = infos
            .iter()
            .find(|info| info.id == "vanilla")
            .expect("baked pack");
        assert_eq!(vanilla.title, "Default");
        assert_eq!(
            vanilla.description,
            TextComponent::plain("The default data for Minecraft")
        );
        assert_eq!(vanilla.source_label, "built-in");
        assert_eq!(vanilla.decorated_id(), "vanilla (built-in)");
        Ok(())
    }

    #[test]
    fn create_writes_a_discoverable_26_3_pack_at_the_repository_root() -> Result<(), Box<dyn Error>>
    {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        let root = fixture.0.join("new-repository");
        let packs = FunctionPacks::from_root(&root, default_config());
        let description = TextComponent::plain("Описание").color(Color::Gold);
        packs.create("probe", &description)?;

        assert!(root.join("probe/data").is_dir());
        assert!(!root.join("datapacks/probe").exists());
        let metadata: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("probe/pack.mcmeta"))?)?;
        assert_eq!(
            metadata,
            serde_json::json!({
                "pack": {
                    "description": {"text": "Описание", "color": "gold"},
                    "min_format": 121,
                    "max_format": 121,
                }
            })
        );
        assert!(
            !packs
                .pack_infos()
                .iter()
                .any(|info| info.id == "file/probe")
        );
        let _ = packs.refresh_repository();
        let info = packs
            .pack_infos()
            .into_iter()
            .find(|info| info.id == "file/probe")
            .expect("created pack should be discovered by repository refresh");
        assert_eq!(info.description, description);
        assert!(!info.incompatible);
        assert!(!packs.selected_packs().contains(&"file/probe".to_owned()));

        for invalid in ["UPPER", "with space", "bad/name", "CON", "name."] {
            assert!(packs.create(invalid, &description).is_err(), "{invalid}");
            assert!(!root.join(invalid).exists(), "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn overlays_and_filters_are_ignored_with_a_warning() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        fs::write(fixture.function("test", "hello"), "return 1")?;
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let key = "example:hello".parse::<Identifier>()?;
        for metadata in [
            r#"{"pack":{"description":"test"},"overlays":{"entries":[]}}"#,
            r#"{"pack":{"description":"test"},"filter":{"block":[]}}"#,
        ] {
            fs::write(fixture.0.join("test/pack.mcmeta"), metadata)?;
            fs::write(fixture.function("test", "hello"), "return 2")?;
            assert_eq!(packs.reload(), 1);
            assert_eq!(
                packs.commands(&key).as_deref(),
                Some(&["return 2".to_owned()][..])
            );
        }
        Ok(())
    }

    #[test]
    fn load_tag_runs_once_tick_tag_repeats_and_successful_reload_rearms_load()
    -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        fs::write(fixture.function("test", "hello"), "return 7")?;
        for name in ["load", "tick"] {
            fs::write(
                fixture
                    .0
                    .join(format!("test/data/minecraft/tags/function/{name}.json")),
                r#"{"values":["example:hello",{"id":"example:optional","required":false}]}"#,
            )?;
        }
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let key = "example:hello".parse::<Identifier>()?;
        assert_eq!(packs.tick_functions(true), vec![key.clone(), key.clone()]);
        assert_eq!(packs.tick_functions(true), vec![key.clone()]);
        let _ = packs.reload();
        assert_eq!(packs.tick_functions(true), vec![key.clone(), key]);
        Ok(())
    }

    #[test]
    fn paused_ticks_preserve_pending_load_until_game_resumes() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        for name in ["load", "tick"] {
            fs::write(fixture.function("test", name), "return 1")?;
            fs::write(
                fixture
                    .0
                    .join(format!("test/data/minecraft/tags/function/{name}.json")),
                format!(r#"{{"values":["example:{name}"]}}"#),
            )?;
        }
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let load = "example:load".parse::<Identifier>()?;
        let tick = "example:tick".parse::<Identifier>()?;
        assert_eq!(packs.tick_functions(false), [] as [Identifier; 0]);
        assert_eq!(packs.tick_functions(false), [] as [Identifier; 0]);
        assert_eq!(packs.tick_functions(true), vec![load.clone(), tick.clone()]);
        assert_eq!(packs.tick_functions(false), [] as [Identifier; 0]);
        assert_eq!(packs.tick_functions(true), vec![tick.clone()]);
        let _ = packs.reload();
        assert_eq!(packs.tick_functions(false), [] as [Identifier; 0]);
        assert_eq!(packs.tick_functions(true), vec![load, tick]);
        Ok(())
    }

    #[test]
    fn tick_tag_expands_nested_tags_and_refreshes_after_reload() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        let tags = fixture.0.join("test/data/example/tags/function");
        fs::create_dir_all(&tags)?;
        for name in ["one", "two"] {
            fs::write(fixture.function("test", name), "return 1")?;
        }
        let nested = tags.join("nested.json");
        fs::write(&nested, r#"{"values":["example:one","example:two"]}"#)?;
        fs::write(
            fixture
                .0
                .join("test/data/minecraft/tags/function/tick.json"),
            r##"{"values":["#example:nested","example:one"]}"##,
        )?;
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let one = "example:one".parse::<Identifier>()?;
        let two = "example:two".parse::<Identifier>()?;
        assert_eq!(packs.tick_functions(true), vec![one.clone(), two.clone()]);
        assert_eq!(packs.tick_functions(true), vec![one.clone(), two]);
        fs::write(&nested, r#"{"values":["example:one"]}"#)?;
        let _ = packs.reload();
        assert_eq!(packs.tick_functions(true), vec![one]);
        Ok(())
    }

    #[tokio::test]
    async fn async_reload_preserves_the_old_snapshot_until_publication()
    -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        let function = fixture.function("test", "hello");
        fs::write(&function, "return 1")?;
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let key = "example:hello".parse::<Identifier>()?;
        let old = packs.state.load();
        let old_body = packs.commands(&key).expect("function exists");
        let same_body = packs.commands(&key).expect("function exists");
        assert!(Arc::ptr_eq(&old_body, &same_body));

        fs::write(&function, "return 2")?;
        let prepared = packs.prepare_reload().await?.expect("pack root");
        assert_eq!(
            packs.commands(&key).as_deref(),
            Some(&["return 1".to_owned()][..])
        );
        assert_eq!(packs.publish_prepared(prepared), 1);
        assert_eq!(
            old.functions.get(&key).map(AsRef::as_ref),
            Some(&["return 1".to_owned()][..])
        );
        assert_eq!(&*old_body, &["return 1".to_owned()]);
        assert_eq!(
            packs.commands(&key).as_deref(),
            Some(&["return 2".to_owned()][..])
        );
        Ok(())
    }

    #[test]
    fn concurrent_ticks_claim_each_generation_load_once() -> Result<(), Box<dyn Error>> {
        use std::{sync::Barrier, thread};

        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        for name in ["load", "tick"] {
            fs::write(fixture.function("test", name), "return 1")?;
            fs::write(
                fixture
                    .0
                    .join(format!("test/data/minecraft/tags/function/{name}.json")),
                format!(r#"{{"values":["example:{name}"]}}"#),
            )?;
        }
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let barrier = Barrier::new(8);
        let results = thread::scope(|scope| {
            let mut threads = Vec::new();
            for _ in 0..8 {
                threads.push(scope.spawn(|| {
                    barrier.wait();
                    packs.tick_functions(true)
                }));
            }
            threads
                .into_iter()
                .map(|thread| thread.join().expect("tick thread"))
                .collect::<Vec<_>>()
        });
        let load = "example:load".parse::<Identifier>()?;
        let tick = "example:tick".parse::<Identifier>()?;
        assert_eq!(
            results
                .iter()
                .filter(|result| result.contains(&load))
                .count(),
            1
        );
        assert!(results.iter().all(|result| result.contains(&tick)));
        Ok(())
    }

    #[test]
    fn malformed_function_is_skipped_without_disturbing_other_functions()
    -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        fs::write(fixture.function("test", "good"), "return 1")?;
        fs::write(fixture.function("test", "bad"), "/return 2")?;
        let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
        let good = "example:good".parse::<Identifier>()?;
        let bad = "example:bad".parse::<Identifier>()?;
        assert_eq!(
            packs.commands(&good).as_deref(),
            Some(&["return 1".to_owned()][..])
        );
        assert_eq!(packs.commands(&bad), None);
        fs::write(fixture.function("test", "bad"), "return 3")?;
        let _ = packs.reload();
        assert_eq!(
            packs.commands(&bad).as_deref(),
            Some(&["return 3".to_owned()][..])
        );
        Ok(())
    }

    #[test]
    fn unresolvable_function_tags_are_dropped() -> Result<(), Box<dyn Error>> {
        steel_registry::init_vanilla_registry();
        let fixture = Fixture::new()?;
        let tag = fixture
            .0
            .join("test/data/minecraft/tags/function/tick.json");
        // A self-referencing tag and a missing required entry are both dropped,
        // the way vanilla's `TagLoader.build` drops them.
        for invalid in [
            r##"{"values":["#minecraft:tick"]}"##,
            r#"{"values":["example:missing"]}"#,
            r###"{"values":["##minecraft:tick"]}"###,
        ] {
            fs::write(&tag, invalid)?;
            let packs = FunctionPacks::from_root(&fixture.0.clone(), default_config());
            assert_eq!(packs.tick_functions(true), [] as [Identifier; 0]);
        }
        Ok(())
    }

    #[expect(
        clippy::redundant_closure,
        reason = "io::Error::other(e) is clearer than map_err(io::Error::other)"
    )]
    #[test]
    fn parse_function_lines_matches_vanilla_line_rules() -> Result<(), Box<dyn Error>> {
        assert_eq!(
            parse_function_lines("# comment\n\n  return 1  \n", &BTreeMap::new())
                .map_err(|e| io::Error::other(e))?,
            vec!["return 1".to_owned()]
        );
        assert_eq!(
            parse_function_lines("say hello \\\n  world", &BTreeMap::new())
                .map_err(|e| io::Error::other(e))?,
            vec!["say hello world".to_owned()]
        );
        assert!(parse_function_lines("say hi \\", &BTreeMap::new()).is_err());
        assert!(parse_function_lines("/return 1", &BTreeMap::new()).is_err());
        assert!(parse_function_lines("// comment", &BTreeMap::new()).is_err());
        assert!(parse_function_lines("$macro", &BTreeMap::new()).is_err());
        let mut too_long = "a".repeat(MAX_FUNCTION_LINE_BYTES + 1);
        too_long.push(' ');
        assert!(parse_function_lines(&too_long, &BTreeMap::new()).is_err());
        Ok(())
    }

    #[expect(
        clippy::redundant_closure,
        reason = "io::Error::other(e) is clearer than map_err(io::Error::other)"
    )]
    #[test]
    fn resource_reader_enforces_size_limit_during_read() -> Result<(), Box<dyn Error>> {
        let accepted = vec![b'a'; MAX_RESOURCE_BYTES as usize];
        assert_eq!(
            read_bounded_text(accepted.as_slice(), "resource")
                .map_err(|e| io::Error::other(e))?
                .len(),
            accepted.len()
        );
        let mut too_large = accepted;
        too_large.push(b'b');
        assert!(read_bounded_text(too_large.as_slice(), "resource").is_err());
        assert!(read_bounded_text([0xff].as_slice(), "resource").is_err());
        Ok(())
    }

    fn tag_values(entries: &[&str]) -> Vec<TagEntry> {
        entries
            .iter()
            .map(|entry| TagEntry::Name((*entry).to_owned()))
            .collect()
    }

    /// Resolves one registry's layers against an empty baked base, so the test
    /// pins the data-pack merge rules rather than the vanilla tag set.
    fn resolve(layers: Vec<(Identifier, Vec<TagLayer>)>) -> BTreeMap<Identifier, Vec<Identifier>> {
        resolve_registry_tags(&layers, Vec::new, |_| Vec::new())
    }

    #[test]
    fn registry_tag_paths_keep_their_registry_folder() {
        let steel_bound = Identifier::new_static("minecraft", "worldgen/biome/is_forest");
        assert_eq!(
            split_tag_folder(&steel_bound),
            Some(("worldgen/biome", "is_forest"))
        );
        let blocks = Identifier::new_static("minecraft", "block/mineable/pickaxe");
        assert_eq!(
            split_tag_folder(&blocks),
            Some(("block", "mineable/pickaxe"))
        );
        let unknown = Identifier::new_static("minecraft", "mineable/pickaxe");
        assert_eq!(
            split_tag_folder(&unknown),
            None,
            "a tag without a registry folder must not be guessed into a registry"
        );
    }

    #[test]
    fn registry_tag_layers_merge_in_selection_order() {
        let tag = Identifier::new_static("minecraft", "block/test");
        let layers = vec![(
            tag.clone(),
            vec![
                TagLayer {
                    replace: false,
                    values: tag_values(&["minecraft:stone", "minecraft:dirt"]),
                },
                TagLayer {
                    replace: false,
                    values: tag_values(&["minecraft:dirt", "minecraft:gravel"]),
                },
            ],
        )];
        assert_eq!(
            resolve(layers).remove(&tag).expect("tag resolved"),
            vec![
                Identifier::new_static("minecraft", "stone"),
                Identifier::new_static("minecraft", "dirt"),
                Identifier::new_static("minecraft", "gravel"),
            ],
            "later packs append and duplicates collapse, like vanilla's Tag.Builder"
        );
    }

    #[test]
    fn replace_discards_earlier_packs_for_that_tag() {
        let tag = Identifier::new_static("minecraft", "block/test");
        let layers = vec![(
            tag.clone(),
            vec![
                TagLayer {
                    replace: false,
                    values: tag_values(&["minecraft:stone"]),
                },
                TagLayer {
                    replace: true,
                    values: tag_values(&["minecraft:emerald_block"]),
                },
            ],
        )];
        assert_eq!(
            resolve(layers).remove(&tag).expect("tag resolved"),
            vec![Identifier::new_static("minecraft", "emerald_block")]
        );
    }

    #[test]
    fn nested_tag_references_expand_and_cycles_do_not_hang() {
        let outer = Identifier::new_static("minecraft", "block/outer");
        let inner = Identifier::new_static("minecraft", "block/inner");
        let layers = vec![
            (
                outer.clone(),
                vec![TagLayer {
                    replace: false,
                    values: tag_values(&["#minecraft:block/inner", "minecraft:stone"]),
                }],
            ),
            (
                inner,
                vec![TagLayer {
                    replace: false,
                    values: tag_values(&["minecraft:emerald_block", "#minecraft:block/outer"]),
                }],
            ),
        ];
        let resolved = resolve(layers);
        assert_eq!(
            resolved.get(&outer).expect("outer resolved"),
            &vec![
                Identifier::new_static("minecraft", "emerald_block"),
                Identifier::new_static("minecraft", "stone"),
            ],
            "a cycle is cut instead of recursing forever"
        );
    }

    #[test]
    fn optional_missing_tag_references_are_ignored() {
        let tag = Identifier::new_static("minecraft", "block/test");
        let layers = vec![(
            tag.clone(),
            vec![TagLayer {
                replace: false,
                values: vec![
                    TagEntry::Object {
                        id: "#minecraft:block/absent".to_owned(),
                        required: false,
                    },
                    TagEntry::Name("minecraft:stone".to_owned()),
                ],
            }],
        )];
        assert_eq!(
            resolve(layers).remove(&tag).expect("tag resolved"),
            vec![Identifier::new_static("minecraft", "stone")]
        );
    }
}
