//! JSON-backed permission store.
//!
//! Groups live in `config/permissions.json` next to `config.toml`. The file is
//! one document — the same one the server keeps in its save root — so a plugin
//! or an API can read and write group definitions and player assignments in a
//! single place instead of juggling TOML plus a per-player file.
//!
//! Only the group half is written from here: the runtime store owns the `groups`
//! document, while per-player state is maintained by `steel-core` under the save
//! root. Unknown fields are rejected so a typo fails loudly.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use steel_core::permission::{
    PermissionGroupConfig, PermissionGroupStore, PermissionGroupStoreError, PermissionGroups,
    PermissionGroupsConfig,
};
use tokio::fs as async_fs;

const DEFAULT_GROUPS: &str = include_str!("../../../package-content/permissions.json");

/// Current `config/permissions.json` layout version.
const CONFIG_PERMISSIONS_VERSION: u32 = 1;

/// The packaged default permission document.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ConfigPermissionsFile {
    pub(super) version: u32,
    pub(super) default_groups: Vec<String>,
    pub(super) groups: BTreeMap<String, PermissionGroupConfig>,
}

/// JSON-backed permission group store.
#[derive(Clone, Debug)]
pub struct FilePermissionGroupStore {
    path: PathBuf,
}

impl FilePermissionGroupStore {
    /// Creates a file-backed group store.
    #[must_use]
    pub const fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl PermissionGroupStore for FilePermissionGroupStore {
    fn save_groups(
        &self,
        config: PermissionGroupsConfig,
    ) -> BoxFuture<'static, Result<(), PermissionGroupStoreError>> {
        let path = self.path.clone();
        Box::pin(async move {
            let serialized = serialize_groups_config(&config).map_err(|error| {
                PermissionGroupStoreError::new(format!(
                    "failed to serialize permissions.json: {error}"
                ))
            })?;
            write_atomic_config(&path, serialized)
                .await
                .map_err(|error| {
                    PermissionGroupStoreError::new(format!(
                        "failed to write permissions.json {}: {error}",
                        path.display()
                    ))
                })
        })
    }

    /// Re-reads `permissions.json` for `/reload`.
    ///
    /// Reuses `load_or_create_groups`, so a reload of a since-deleted file
    /// recreates the default instead of failing, and a broken file is rejected
    /// before the manager swaps anything in.
    fn load_groups(
        &self,
    ) -> BoxFuture<'static, Result<Option<PermissionGroupsConfig>, PermissionGroupStoreError>> {
        let path = self.path.clone();
        Box::pin(async move {
            load_or_create_groups(&path)
                .map(Some)
                .map_err(PermissionGroupStoreError::new)
        })
    }
}

fn serialize_groups_config(config: &PermissionGroupsConfig) -> Result<String, serde_json::Error> {
    let document = ConfigPermissionsFile {
        version: CONFIG_PERMISSIONS_VERSION,
        default_groups: config.default_groups.clone(),
        groups: config.groups.clone(),
    };
    let mut serialized = serde_json::to_string_pretty(&document)?;
    serialized.push('\n');
    Ok(serialized)
}

async fn write_atomic_config(path: &Path, contents: String) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "config path has no parent",
        ));
    };
    async_fs::create_dir_all(parent).await?;
    let temp_path = path.with_extension("json.tmp");
    async_fs::write(&temp_path, contents).await?;
    async_fs::rename(temp_path, path).await
}

/// Loads `permissions.json`, creating the packaged default when it is absent.
pub(super) fn load_or_create_groups(path: &Path) -> Result<PermissionGroupsConfig, String> {
    let config = if path.exists() {
        read_groups_file(path)?
    } else {
        let config = default_permission_groups()?;
        let serialized = serialize_groups_config(&config).map_err(|error| {
            format!(
                "failed to serialize default permissions {}: {error}",
                path.display()
            )
        })?;
        fs::write(path, serialized).map_err(|error| {
            format!(
                "failed to write permissions config {}: {error}",
                path.display()
            )
        })?;
        config
    };
    PermissionGroups::from_config(config.clone()).map_err(|error| {
        format!(
            "failed to validate permissions config {}: {error}",
            path.display()
        )
    })?;
    Ok(config)
}

fn read_groups_file(path: &Path) -> Result<PermissionGroupsConfig, String> {
    let contents = fs::read_to_string(path).map_err(|error| {
        format!(
            "failed to read permissions config {}: {error}",
            path.display()
        )
    })?;
    let document: ConfigPermissionsFile = serde_json::from_str(&contents).map_err(|error| {
        format!(
            "failed to parse permissions config {}: {error}",
            path.display()
        )
    })?;
    if document.version != CONFIG_PERMISSIONS_VERSION {
        let version = document.version;
        return Err(format!(
            "unsupported permissions config version {version} in {} \
             (this build writes {CONFIG_PERMISSIONS_VERSION})",
            path.display()
        ));
    }
    Ok(PermissionGroupsConfig {
        default_groups: document.default_groups,
        groups: document.groups,
    })
}

/// The packaged default groups, parsed from the shipped `permissions.json` so
/// the defaults stay defined in exactly one place.
pub(super) fn default_permission_groups() -> Result<PermissionGroupsConfig, String> {
    let document: ConfigPermissionsFile = serde_json::from_str(DEFAULT_GROUPS)
        .map_err(|error| format!("failed to parse default permissions: {error}"))?;
    Ok(PermissionGroupsConfig {
        default_groups: document.default_groups,
        groups: document.groups,
    })
}
