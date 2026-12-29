use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::Path;
use tauri::{AppHandle, Emitter};
use tokio_stream::StreamExt;

/// The latest published Forge release (drafts and pre-releases are left out).
const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/InnovativeDevSolutions/forge/releases/latest";

/// GitHub refuses API requests without a user agent.
const USER_AGENT: &str = concat!("Forge-Launcher/", env!("CARGO_PKG_VERSION"));

/// Mods the launcher keeps up to date. A release holds one
/// `@<mod>-<version>.zip` for each.
const MOD_NAMES: [&str; 3] = ["forge_client", "forge_mod", "forge_server"];

/// Only servers and hosts need this mod, so it is updated where it is already
/// installed and never offered to other players.
const SERVER_MOD: &str = "forge_server";

/// Folders that always match the release exactly. Anything else the player
/// added to a mod folder (config.toml, logs, ...) is kept.
const REPLACED_FOLDERS: [&str; 2] = ["addons", "keys"];

#[derive(Deserialize, Debug)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize, Debug)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    /// `sha256:<hex>`
    digest: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RemoteModVersion {
    pub name: String,
    pub version: String,
    pub download_url: String,
    pub checksum: Option<String>,
    pub size: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LocalModVersion {
    pub name: String,
    pub version: String,
    pub checksum: Option<String>,
    pub installed_path: String,
    pub last_updated: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ModUpdateInfo {
    pub mod_name: String,
    pub current_version: Option<String>,
    pub remote_version: String,
    pub needs_update: bool,
    pub is_new_mod: bool,
    pub download_url: String,
    pub checksum: Option<String>,
    pub size: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LocalModRegistry {
    pub mods: HashMap<String, LocalModVersion>,
    pub last_check: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ModUpdateProgress {
    pub mod_name: String,
    pub step: String, // "downloading", "extracting", "installing"
    pub current: u64,
    pub total: u64,
    pub percentage: f64,
    pub message: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ModNotification {
    pub notification_type: String, // "up-to-date", "updates-available", "error"
    pub title: String,
    pub message: String,
    pub count: Option<u32>, // For updates-available, how many updates
}

impl Default for LocalModRegistry {
    fn default() -> Self {
        Self {
            mods: HashMap::new(),
            last_check: chrono::Utc::now()
                .format("%Y-%m-%d %H:%M:%S UTC")
                .to_string(),
        }
    }
}

/// Load the local mod registry from file
fn load_local_mod_registry(registry_path: &Path) -> Result<LocalModRegistry, String> {
    if !registry_path.exists() {
        return Ok(LocalModRegistry::default());
    }

    let content = fs::read_to_string(registry_path)
        .map_err(|e| format!("Failed to read mod registry: {}", e))?;

    let registry: LocalModRegistry = serde_json::from_str(&content)
        .map_err(|e| format!("Failed to parse mod registry: {}", e))?;

    Ok(registry)
}

/// Save the local mod registry to file
fn save_local_mod_registry(
    registry_path: &Path,
    registry: &LocalModRegistry,
) -> Result<(), String> {
    // Create parent directory if it doesn't exist
    if let Some(parent) = registry_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create registry directory: {}", e))?;
    }

    let content = serde_json::to_string_pretty(registry)
        .map_err(|e| format!("Failed to serialize mod registry: {}", e))?;

    fs::write(registry_path, content)
        .map_err(|e| format!("Failed to write mod registry: {}", e))?;

    Ok(())
}

pub(crate) fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

/// Pick the mod downloads out of a release.
fn mods_in_release(release: &GithubRelease) -> Result<HashMap<String, RemoteModVersion>, String> {
    let version = release.tag_name.trim_start_matches('v');
    let mut mods = HashMap::new();

    for mod_name in MOD_NAMES {
        let file_name = format!("@{}-{}.zip", mod_name, version);
        if let Some(asset) = release.assets.iter().find(|a| a.name == file_name) {
            mods.insert(
                mod_name.to_string(),
                RemoteModVersion {
                    name: mod_name.to_string(),
                    version: version.to_string(),
                    download_url: asset.browser_download_url.clone(),
                    checksum: asset
                        .digest
                        .as_deref()
                        .and_then(|d| d.strip_prefix("sha256:"))
                        .map(str::to_lowercase),
                    size: Some(asset.size),
                },
            );
        }
    }

    if mods.is_empty() {
        return Err(format!(
            "Forge release {} has no mod downloads",
            release.tag_name
        ));
    }

    Ok(mods)
}

/// Fetch the mod versions in the latest GitHub release
pub async fn fetch_remote_mod_versions() -> Result<HashMap<String, RemoteModVersion>, String> {
    let response = http_client()?
        .get(LATEST_RELEASE_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Could not reach GitHub: {}", e))?;

    let status = response.status();
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        return Err("GitHub is limiting requests from this connection. Try again later.".into());
    }
    if !status.is_success() {
        return Err(format!("GitHub answered with HTTP {}", status));
    }

    let release: GithubRelease = response
        .json()
        .await
        .map_err(|e| format!("Failed to read the release from GitHub: {}", e))?;

    mods_in_release(&release)
}

/// Check which mods need updates
pub async fn check_mod_updates(
    registry_path: &Path,
    arma3_directory: &str,
) -> Result<Vec<ModUpdateInfo>, String> {
    let local_registry = load_local_mod_registry(registry_path)?;
    let remote_versions = fetch_remote_mod_versions().await?;

    Ok(compare_versions(
        &local_registry,
        &remote_versions,
        Path::new(arma3_directory),
    ))
}

/// Launchers up to 0.1.3 saved the whole version file, `{"version": "0.3.0"}`,
/// in place of the version.
fn saved_version(saved: &str) -> String {
    serde_json::from_str::<serde_json::Value>(saved)
        .ok()
        .and_then(|file| file.get("version")?.as_str().map(str::to_string))
        .unwrap_or_else(|| saved.trim().to_string())
}

fn compare_versions(
    local_registry: &LocalModRegistry,
    remote_versions: &HashMap<String, RemoteModVersion>,
    arma3_directory: &Path,
) -> Vec<ModUpdateInfo> {
    let mut update_info = Vec::new();

    for (mod_name, remote_version) in remote_versions {
        let is_installed = arma3_directory.join(format!("@{}", mod_name)).is_dir();
        if mod_name == SERVER_MOD && !is_installed {
            continue;
        }

        // A mod whose folder is gone has to be installed again, whatever the
        // registry says.
        let current_version = local_registry
            .mods
            .get(mod_name)
            .filter(|_| is_installed)
            .map(|m| saved_version(&m.version));
        let needs_update = current_version.as_ref() != Some(&remote_version.version);

        update_info.push(ModUpdateInfo {
            mod_name: mod_name.clone(),
            current_version,
            remote_version: remote_version.version.clone(),
            needs_update,
            is_new_mod: !is_installed,
            download_url: remote_version.download_url.clone(),
            checksum: remote_version.checksum.clone(),
            size: remote_version.size,
        });
    }

    update_info.sort_by(|a, b| a.mod_name.cmp(&b.mod_name));
    update_info
}

/// Download and extract a mod with progress tracking
pub async fn download_and_install_mod(
    registry_path: &Path,
    arma3_directory: &str,
    mod_info: &ModUpdateInfo,
    app_handle: Option<AppHandle>,
) -> Result<(), String> {
    let client = http_client()?;

    // Emit initial progress
    if let Some(ref handle) = app_handle {
        let _ = handle.emit(
            "mod-update-progress",
            ModUpdateProgress {
                mod_name: mod_info.mod_name.clone(),
                step: "downloading".to_string(),
                current: 0,
                total: 0,
                percentage: 0.0,
                message: format!("Starting download of {}...", mod_info.mod_name),
            },
        );
    }

    // Download the mod ZIP file
    let response = client
        .get(&mod_info.download_url)
        .send()
        .await
        .map_err(|e| format!("Failed to download mod {}: {}", mod_info.mod_name, e))?;

    if !response.status().is_success() {
        return Err(format!(
            "Failed to download mod {}: HTTP {}",
            mod_info.mod_name,
            response.status()
        ));
    }

    let total_size = response.content_length().unwrap_or(0);

    // Download with progress tracking
    let mut downloaded = 0u64;
    let mut reported = 0u64;
    let mut bytes_vec = Vec::new();
    let mut stream = response.bytes_stream();
    let mut hasher = Sha256::new();

    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|e| format!("Download error for {}: {}", mod_info.mod_name, e))?;

        bytes_vec.extend_from_slice(&chunk);
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;

        let percentage = if total_size > 0 {
            (downloaded as f64 / total_size as f64) * 100.0
        } else {
            0.0
        };

        // Emit progress updates
        if let Some(ref handle) = app_handle {
            if downloaded - reported >= 512 * 1024 || downloaded == total_size {
                // Every 512KB
                reported = downloaded;
                let _ = handle.emit(
                    "mod-update-progress",
                    ModUpdateProgress {
                        mod_name: mod_info.mod_name.clone(),
                        step: "downloading".to_string(),
                        current: downloaded,
                        total: total_size,
                        percentage,
                        message: format!(
                            "Downloaded {} / {} MB",
                            downloaded / (1024 * 1024),
                            total_size / (1024 * 1024)
                        ),
                    },
                );
            }
        }
    }

    let bytes = bytes_vec;

    // Calculate checksum of downloaded file (already calculated during download)
    let checksum = format!("{:x}", hasher.finalize());

    // Nothing installed has been touched yet, so a bad download changes nothing.
    verify_download(mod_info, downloaded, &checksum)?;

    // Emit extraction start
    if let Some(ref handle) = app_handle {
        let _ = handle.emit(
            "mod-update-progress",
            ModUpdateProgress {
                mod_name: mod_info.mod_name.clone(),
                step: "extracting".to_string(),
                current: 0,
                total: 100,
                percentage: 0.0,
                message: format!("Extracting {}...", mod_info.mod_name),
            },
        );
    }

    let arma3_path = Path::new(arma3_directory);
    let mod_folder_name = format!("@{}", mod_info.mod_name);
    let mod_path = arma3_path.join(&mod_folder_name);

    // Unpack beside the installed mod, then swap the two folders. If anything
    // fails before the swap, the installed mod is still complete.
    let new_path = arma3_path.join(format!("{}.new", mod_folder_name));
    remove_folder(&new_path)?;
    let installed = extract_zip(
        &bytes,
        &new_path,
        mod_info.mod_name.clone(),
        app_handle.clone(),
    )
    .and_then(|_| replace_mod_folder(&mod_path, &new_path));
    if let Err(e) = installed {
        let _ = remove_folder(&new_path);
        return Err(e);
    }

    // Emit installation progress
    if let Some(ref handle) = app_handle {
        let _ = handle.emit(
            "mod-update-progress",
            ModUpdateProgress {
                mod_name: mod_info.mod_name.clone(),
                step: "installing".to_string(),
                current: 90,
                total: 100,
                percentage: 90.0,
                message: format!("Finalizing installation of {}...", mod_info.mod_name),
            },
        );
    }

    // Update local registry
    let mut registry = load_local_mod_registry(registry_path)?;
    registry.mods.insert(
        mod_info.mod_name.clone(),
        LocalModVersion {
            name: mod_info.mod_name.clone(),
            version: mod_info.remote_version.clone(),
            checksum: Some(checksum),
            installed_path: mod_path.to_string_lossy().to_string(),
            last_updated: chrono::Utc::now()
                .format("%Y-%m-%d %H:%M:%S UTC")
                .to_string(),
        },
    );

    registry.last_check = chrono::Utc::now()
        .format("%Y-%m-%d %H:%M:%S UTC")
        .to_string();

    save_local_mod_registry(registry_path, &registry)?;

    // Emit completion
    if let Some(ref handle) = app_handle {
        let action = if mod_info.is_new_mod {
            "installed"
        } else {
            "updated"
        };
        let _ = handle.emit(
            "mod-update-progress",
            ModUpdateProgress {
                mod_name: mod_info.mod_name.clone(),
                step: "complete".to_string(),
                current: 100,
                total: 100,
                percentage: 100.0,
                message: format!(
                    "Successfully {} {} to version {}",
                    action, mod_info.mod_name, mod_info.remote_version
                ),
            },
        );
    }

    Ok(())
}

/// Compare a finished download with what GitHub says it should be
fn verify_download(mod_info: &ModUpdateInfo, size: u64, checksum: &str) -> Result<(), String> {
    let size_ok = mod_info.size.is_none_or(|expected| expected == size);
    let checksum_ok = mod_info
        .checksum
        .as_deref()
        .is_none_or(|expected| expected.eq_ignore_ascii_case(checksum));

    if size_ok && checksum_ok {
        Ok(())
    } else {
        Err(format!(
            "The download of {} is incomplete or damaged. Try again.",
            mod_info.mod_name
        ))
    }
}

fn remove_folder(path: &Path) -> Result<(), String> {
    if path.exists() {
        fs::remove_dir_all(path)
            .map_err(|e| format!("Failed to remove {}: {}", path.display(), e))?;
    }
    Ok(())
}

/// Put `new_path` in the place of `mod_path`, keeping the player's own files
fn replace_mod_folder(mod_path: &Path, new_path: &Path) -> Result<(), String> {
    if !mod_path.exists() {
        return fs::rename(new_path, mod_path)
            .map_err(|e| format!("Failed to install {}: {}", mod_path.display(), e));
    }

    copy_missing_files(mod_path, new_path, &REPLACED_FOLDERS)
        .map_err(|e| format!("Failed to keep files from {}: {}", mod_path.display(), e))?;

    let old_path = mod_path.with_extension("old");
    remove_folder(&old_path)?;
    fs::rename(mod_path, &old_path).map_err(|e| {
        format!(
            "Failed to replace {}. Close Arma 3 and try again. ({})",
            mod_path.display(),
            e
        )
    })?;

    if let Err(e) = fs::rename(new_path, mod_path) {
        let _ = fs::rename(&old_path, mod_path);
        return Err(format!("Failed to install {}: {}", mod_path.display(), e));
    }

    // The new version is in place, so leftovers are not worth failing over.
    if let Err(e) = remove_folder(&old_path) {
        eprintln!("{}", e);
    }
    Ok(())
}

/// Copy everything in `from` that `to` does not have, except the folders in `skip`
fn copy_missing_files(from: &Path, to: &Path, skip: &[&str]) -> std::io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if skip
            .iter()
            .any(|s| name.to_string_lossy().eq_ignore_ascii_case(s))
        {
            continue;
        }

        let target = to.join(&name);
        if entry.path().is_dir() {
            fs::create_dir_all(&target)?;
            copy_missing_files(&entry.path(), &target, &[])?;
        } else if !target.exists() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Extract a ZIP file to the specified directory with progress tracking
fn extract_zip(
    zip_data: &[u8],
    extract_to: &Path,
    mod_name: String,
    app_handle: Option<AppHandle>,
) -> Result<(), String> {
    let cursor = Cursor::new(zip_data);
    let mut archive =
        zip::ZipArchive::new(cursor).map_err(|e| format!("Failed to read ZIP archive: {}", e))?;

    // Create the destination directory
    fs::create_dir_all(extract_to).map_err(|e| format!("Failed to create mod directory: {}", e))?;

    // First, check if all files are nested under a common root directory
    let mut common_root = None;
    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|e| format!("Failed to read file from ZIP: {}", e))?;
        let file_path = file.mangled_name();

        // Skip empty paths
        if file_path.as_os_str().is_empty() {
            continue;
        }

        // Get the first component of the path
        if let Some(first_component) = file_path.components().next() {
            let root_name = first_component.as_os_str().to_string_lossy().to_string();

            match &common_root {
                None => common_root = Some(root_name),
                Some(existing_root) => {
                    if existing_root != &root_name {
                        // Files are not all under the same root, extract normally
                        common_root = None;
                        break;
                    }
                }
            }
        }
    }

    // Extract files with progress tracking
    let total_files = archive.len();
    for i in 0..archive.len() {
        // Emit progress every 10 files or at completion
        if let Some(ref handle) = app_handle {
            if i % 10 == 0 || i == total_files - 1 {
                let percentage = (i as f64 / total_files as f64) * 100.0;
                let _ = handle.emit(
                    "mod-update-progress",
                    ModUpdateProgress {
                        mod_name: mod_name.clone(),
                        step: "extracting".to_string(),
                        current: i as u64,
                        total: total_files as u64,
                        percentage,
                        message: format!("Extracting file {} of {}...", i + 1, total_files),
                    },
                );
            }
        }
        let mut file = archive
            .by_index(i)
            .map_err(|e| format!("Failed to read file from ZIP: {}", e))?;

        let original_path = file.mangled_name();

        // Skip empty paths
        if original_path.as_os_str().is_empty() {
            continue;
        }

        // Determine the final path
        let final_path = if let Some(ref root) = common_root {
            // Strip the common root directory from the path
            let stripped_path = original_path.strip_prefix(root).unwrap_or(&original_path);
            extract_to.join(stripped_path)
        } else {
            // Extract normally
            extract_to.join(original_path)
        };

        if file.is_dir() {
            // Only create directory if it's not empty after stripping
            if final_path != extract_to {
                fs::create_dir_all(&final_path)
                    .map_err(|e| format!("Failed to create directory: {}", e))?;
            }
        } else {
            // Create parent directories if needed
            if let Some(parent) = final_path.parent() {
                if parent != extract_to {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("Failed to create parent directory: {}", e))?;
                }
            }

            // Extract the file
            let mut outfile = fs::File::create(&final_path)
                .map_err(|e| format!("Failed to create file: {}", e))?;

            std::io::copy(&mut file, &mut outfile)
                .map_err(|e| format!("Failed to extract file: {}", e))?;
        }
    }

    Ok(())
}

/// Check for mod updates and emit appropriate notifications
pub async fn check_mod_updates_with_notifications(
    registry_path: &Path,
    arma3_directory: &str,
    app_handle: Option<AppHandle>,
) -> Result<Vec<ModUpdateInfo>, String> {
    let update_info = check_mod_updates(registry_path, arma3_directory).await?;
    let updates_available: Vec<_> = update_info
        .iter()
        .filter(|info| info.needs_update)
        .collect();

    if let Some(ref handle) = app_handle {
        if updates_available.is_empty() {
            // All mods are up to date - emit notification
            let _ = handle.emit(
                "mod-notification",
                ModNotification {
                    notification_type: "up-to-date".to_string(),
                    title: "All mods are up to date!".to_string(),
                    message: "Your mods are current with the latest versions.".to_string(),
                    count: None,
                },
            );
        } else {
            // Updates available - emit notification
            let count = updates_available.len() as u32;
            let plural = if count > 1 { "s" } else { "" };
            let _ = handle.emit(
                "mod-notification",
                ModNotification {
                    notification_type: "updates-available".to_string(),
                    title: format!("{} mod update{} available!", count, plural),
                    message: "Visit the Mods section to review and apply updates.".to_string(),
                    count: Some(count),
                },
            );
        }
    }

    Ok(update_info)
}

/// Update all mods that need updating
pub async fn update_all_mods(
    registry_path: &Path,
    arma3_directory: &str,
    app_handle: Option<AppHandle>,
) -> Result<Vec<String>, String> {
    let update_info = check_mod_updates(registry_path, arma3_directory).await?;
    let mut updated_mods = Vec::new();

    for mod_info in update_info.iter().filter(|info| info.needs_update) {
        match download_and_install_mod(registry_path, arma3_directory, mod_info, app_handle.clone())
            .await
        {
            Ok(()) => {
                let action = if mod_info.is_new_mod {
                    "installed"
                } else {
                    "updated"
                };
                updated_mods.push(format!(
                    "{} {} to version {}",
                    action, mod_info.mod_name, mod_info.remote_version
                ));
            }
            Err(e) => {
                eprintln!("Failed to update {}: {}", mod_info.mod_name, e);
                updated_mods.push(format!("Failed to update {}: {}", mod_info.mod_name, e));
            }
        }
    }

    Ok(updated_mods)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempFolder(PathBuf);

    impl TempFolder {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("forge-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, file: &str, text: &str) {
            let path = self.0.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn read(&self, file: &str) -> Option<String> {
            fs::read_to_string(self.0.join(file)).ok()
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn release(files: &[&str]) -> GithubRelease {
        GithubRelease {
            tag_name: "v2.0.0".into(),
            assets: files
                .iter()
                .map(|name| GithubAsset {
                    name: name.to_string(),
                    browser_download_url: format!("https://example.test/{}", name),
                    size: 3,
                    digest: Some("sha256:ABC".into()),
                })
                .collect(),
        }
    }

    const ALL_FILES: [&str; 4] = [
        "@forge_client-2.0.0.zip",
        "@forge_mod-2.0.0.zip",
        "@forge_server-2.0.0.zip",
        "forge_server_x64.dll",
    ];

    fn registry(mod_name: &str, version: &str) -> LocalModRegistry {
        let mut registry = LocalModRegistry::default();
        registry.mods.insert(
            mod_name.into(),
            LocalModVersion {
                name: mod_name.into(),
                version: version.into(),
                checksum: None,
                installed_path: String::new(),
                last_updated: String::new(),
            },
        );
        registry
    }

    #[test]
    fn reads_the_mods_from_a_release() {
        let mods = mods_in_release(&release(&ALL_FILES)).unwrap();
        assert_eq!(mods.len(), 3);
        assert_eq!(mods["forge_client"].version, "2.0.0");
        assert_eq!(mods["forge_client"].checksum.as_deref(), Some("abc"));
        assert!(mods_in_release(&release(&["notes.txt"])).is_err());
    }

    #[test]
    fn offers_the_server_mod_only_where_it_is_installed() {
        let arma = TempFolder::new();
        let remote = mods_in_release(&release(&ALL_FILES)).unwrap();
        let names = |arma: &Path| -> Vec<String> {
            compare_versions(&LocalModRegistry::default(), &remote, arma)
                .into_iter()
                .map(|m| m.mod_name)
                .collect()
        };

        assert_eq!(names(&arma.0), ["forge_client", "forge_mod"]);
        fs::create_dir(arma.0.join("@forge_server")).unwrap();
        assert_eq!(
            names(&arma.0),
            ["forge_client", "forge_mod", "forge_server"]
        );
    }

    #[test]
    fn updates_old_and_missing_mods_only() {
        let arma = TempFolder::new();
        let remote = mods_in_release(&release(&ALL_FILES[..1])).unwrap();
        let check =
            |version: &str| compare_versions(&registry("forge_client", version), &remote, &arma.0);

        assert!(check("2.0.0")[0].needs_update, "folder is missing");
        fs::create_dir(arma.0.join("@forge_client")).unwrap();
        assert!(!check("2.0.0")[0].needs_update);
        assert!(check("0.3.0")[0].needs_update);

        let old = &check("{\r\n  \"version\": \"0.3.0\"\r\n}")[0];
        assert!(old.needs_update);
        assert_eq!(old.current_version.as_deref(), Some("0.3.0"));
    }

    #[test]
    fn rejects_a_damaged_download() {
        let remote = mods_in_release(&release(&ALL_FILES[..1])).unwrap();
        let info = &compare_versions(&LocalModRegistry::default(), &remote, Path::new("none"))[0];
        assert!(verify_download(info, 3, "abc").is_ok());
        assert!(verify_download(info, 2, "abc").is_err());
        assert!(verify_download(info, 3, "abd").is_err());
    }

    #[test]
    fn keeps_the_players_files() {
        let arma = TempFolder::new();
        arma.write("@forge_server/config.toml", "mine");
        arma.write("@forge_server/logs/actor.log", "log");
        arma.write("@forge_server/mod.cpp", "old");
        arma.write("@forge_server/addons/removed.pbo", "old");
        arma.write("@forge_server/keys/old.bikey", "old");
        arma.write("@forge_server.new/mod.cpp", "new");
        arma.write("@forge_server.new/addons/main.pbo", "new");

        replace_mod_folder(
            &arma.0.join("@forge_server"),
            &arma.0.join("@forge_server.new"),
        )
        .unwrap();

        let read = |file: &str| arma.read(&format!("@forge_server/{}", file));
        assert_eq!(read("config.toml").as_deref(), Some("mine"));
        assert_eq!(read("logs/actor.log").as_deref(), Some("log"));
        assert_eq!(read("mod.cpp").as_deref(), Some("new"));
        assert_eq!(read("addons/main.pbo").as_deref(), Some("new"));
        assert_eq!(read("addons/removed.pbo"), None);
        assert_eq!(read("keys/old.bikey"), None);
        assert_eq!(fs::read_dir(&arma.0).unwrap().count(), 1);
    }

    /// Downloads the real latest release: `cargo test -- --ignored`
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn installs_the_latest_release() {
        let arma = TempFolder::new();
        arma.write("@forge_server/config.toml", "mine");
        let registry_path = arma.0.join("data/registry.json");
        let arma3 = arma.0.to_str().unwrap();

        let messages = update_all_mods(&registry_path, arma3, None).await.unwrap();
        println!("{:#?}", messages);
        assert_eq!(messages.len(), 3);
        assert!(messages.iter().all(|m| !m.starts_with("Failed")));

        for mod_name in MOD_NAMES {
            assert!(arma.0.join(format!("@{}/mod.cpp", mod_name)).is_file());
            assert!(arma.0.join(format!("@{}/addons", mod_name)).is_dir());
        }
        assert!(arma.0.join("@forge_server/forge_server_x64.dll").is_file());
        assert_eq!(
            arma.read("@forge_server/config.toml").as_deref(),
            Some("mine")
        );

        let updates = check_mod_updates(&registry_path, arma3).await.unwrap();
        assert!(updates.iter().all(|m| !m.needs_update));
    }
}
