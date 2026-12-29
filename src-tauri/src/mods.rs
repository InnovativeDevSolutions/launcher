use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::SystemTime;
use walkdir::WalkDir;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ModInfo {
    pub name: String,
    pub path: String,
    pub enabled: bool,
    pub mod_type: String, // "workshop", "local", "dlc"
    pub workshop_id: Option<String>,
    pub size: Option<u64>,
    pub last_modified: Option<String>,
    pub extensions: Vec<String>, // Paths to DLL/SO extension files
}

impl ModInfo {
    /// The Workshop ID of a mod that has no better name than that ID
    pub fn unnamed_workshop_id(&self) -> Option<&str> {
        self.workshop_id.as_deref().filter(|id| *id == self.name)
    }
}

fn is_workshop_id(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_digit())
}

/// Workshop downloads also hold scenarios and compositions. Only mods have an
/// addons folder.
fn has_addons_folder(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name().eq_ignore_ascii_case("addons") && e.path().is_dir())
    })
}

fn parse_mod(mod_path: &Path, mod_type: &str, use_meta_name: bool) -> Option<ModInfo> {
    let name = mod_path.file_name()?.to_str()?.to_string();

    // Determine workshop_id based on mod_type and name pattern
    let workshop_id = if mod_type == "workshop" && is_workshop_id(&name) {
        Some(name.clone())
    } else {
        None
    };

    // Get display name based on mod type
    let display_name = if use_meta_name {
        get_mod_name_from_meta(mod_path).unwrap_or(name.clone())
    } else {
        name.clone()
    };

    let size = None;
    let last_modified = get_last_modified(mod_path);
    let extensions = scan_extensions(mod_path);

    Some(ModInfo {
        name: display_name,
        path: mod_path.to_string_lossy().to_string(),
        enabled: false,
        mod_type: mod_type.to_string(),
        workshop_id,
        size,
        last_modified,
        extensions,
    })
}

pub fn parse_workshop_mod(mod_path: &Path) -> Option<ModInfo> {
    if !has_addons_folder(mod_path) {
        return None;
    }
    parse_mod(mod_path, "workshop", true)
}

pub fn parse_local_mod(mod_path: &Path) -> Option<ModInfo> {
    parse_mod(mod_path, "local", true)
}

pub fn parse_dlc_mod(mod_path: &Path) -> Option<ModInfo> {
    parse_mod(mod_path, "dlc", false)
}

pub fn parse_custom_workshop_mod(mod_path: &Path) -> Option<ModInfo> {
    parse_workshop_mod(mod_path)
}

pub fn parse_custom_local_mod(mod_path: &Path) -> Option<ModInfo> {
    parse_mod(mod_path, "local", true)
}

fn get_mod_name_from_meta(mod_path: &Path) -> Option<String> {
    // meta.cpp has the Workshop title; mod.cpp is the fallback.
    ["meta.cpp", "mod.cpp"].iter().find_map(|file| {
        let content = fs::read(mod_path.join(file)).ok()?;
        // Not every author saves these files as UTF-8.
        name_in_config(&String::from_utf8_lossy(&content))
    })
}

/// The value of `name = "...";`, unless it is empty or a stringtable key that
/// only the game can translate
fn name_in_config(content: &str) -> Option<String> {
    content.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        if !key.trim().eq_ignore_ascii_case("name") {
            return None;
        }
        let start = value.find('"')? + 1;
        let end = value.rfind('"')?;
        let name = value.get(start..end)?.trim();
        (!name.is_empty() && !name.starts_with('$')).then(|| name.to_string())
    })
}

/// Workshop titles by ID, from the links Steam makes in Arma's `!Workshop`
/// folder (`@Title` pointing at the numbered download). A renamed mod can have
/// several links, of which the newest is right.
fn titles_from_steam_links(workshop_path: &Path) -> HashMap<String, String> {
    let mut titles: HashMap<String, (SystemTime, String)> = HashMap::new();

    for entry in fs::read_dir(workshop_path).into_iter().flatten().flatten() {
        let Ok(target) = fs::read_link(entry.path()) else {
            continue;
        };
        let id = target.file_name().unwrap_or_default().to_string_lossy();
        let link = entry.file_name().to_string_lossy().to_string();
        let title = link.trim_start_matches('@').trim();
        if !is_workshop_id(&id) || title.is_empty() {
            continue;
        }

        let made = fs::symlink_metadata(entry.path())
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        match titles.get(id.as_ref()) {
            Some((newest, _)) if *newest >= made => {}
            _ => {
                titles.insert(id.to_string(), (made, title.to_string()));
            }
        }
    }

    titles
        .into_iter()
        .map(|(id, (_, title))| (id, title))
        .collect()
}

fn get_last_modified(path: &Path) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    let datetime = chrono::DateTime::<chrono::Utc>::from(modified);
    Some(datetime.format("%Y-%m-%d %H:%M:%S").to_string())
}

// Scan for 64-bit DLL/SO extensions in mod directories
fn scan_extensions(mod_path: &Path) -> Vec<String> {
    let mut extensions = Vec::new();

    // Common extension directories to scan (expanded list)
    let extension_dirs = [
        "addons",
        "extensions",
        "dll",
        "bin",
        "plugins",
        "lib",
        "libs",
        "Addons",
        "Extensions",
        "DLL",
        "Bin",
    ];

    // Helper function to process extension files
    let process_extension_file = |path: &Path, extensions: &mut Vec<String>| {
        if let Some(extension) = path.extension() {
            let ext_str = extension.to_str().unwrap_or("");
            if ext_str == "dll" {
                // Only include 64-bit DLLs for x64 Arma 3
                if is_64bit_dll(path) {
                    extensions.push(path.to_string_lossy().to_string());
                }
            } else if ext_str == "so" {
                // Include .so files (Linux shared libraries)
                // For .so files, we'll assume they're compatible since ELF parsing is more complex
                extensions.push(path.to_string_lossy().to_string());
            }
        }
    };

    // First check the mod root directory for extension files
    for entry in WalkDir::new(mod_path).max_depth(1).into_iter().flatten() {
        if entry.file_type().is_file() {
            process_extension_file(entry.path(), &mut extensions);
        }
    }

    // Then check common extension directories
    for dir_name in &extension_dirs {
        let dir_path = mod_path.join(dir_name);
        if dir_path.exists() && dir_path.is_dir() {
            // Recursively scan for .dll and .so files
            for entry in WalkDir::new(&dir_path).into_iter().flatten() {
                if entry.file_type().is_file() {
                    process_extension_file(entry.path(), &mut extensions);
                }
            }
        }
    }

    extensions
}

// Check if a DLL is 64-bit by examining its PE header
fn is_64bit_dll(dll_path: &Path) -> bool {
    if let Ok(file_data) = fs::read(dll_path) {
        // Basic PE header check for 64-bit
        if file_data.len() > 64 {
            // Check DOS header signature "MZ"
            if file_data[0] == 0x4D && file_data[1] == 0x5A {
                // Get PE header offset from DOS header
                if let Some(pe_offset) = file_data.get(60..64) {
                    let pe_offset = u32::from_le_bytes([
                        pe_offset[0],
                        pe_offset[1],
                        pe_offset[2],
                        pe_offset[3],
                    ]) as usize;

                    // Check if we have enough data for PE header
                    if file_data.len() > pe_offset + 24 {
                        // Check PE signature "PE\0\0"
                        if file_data[pe_offset] == 0x50
                            && file_data[pe_offset + 1] == 0x45
                            && file_data[pe_offset + 2] == 0x00
                            && file_data[pe_offset + 3] == 0x00
                        {
                            // Check machine type (offset 4 from PE signature)
                            if let Some(machine_type) = file_data.get(pe_offset + 4..pe_offset + 6)
                            {
                                let machine =
                                    u16::from_le_bytes([machine_type[0], machine_type[1]]);
                                // 0x8664 = IMAGE_FILE_MACHINE_AMD64 (64-bit)
                                // 0x014c = IMAGE_FILE_MACHINE_I386 (32-bit)
                                return machine == 0x8664;
                            }
                        }
                    }
                }
            }
        }
    }

    // Default to false if we can't determine (safer for compatibility)
    false
}

pub fn scan_mods(
    arma3_directory: String,
    steam_library_path: Option<String>,
    custom_mods_directory: Option<String>,
) -> Result<Vec<ModInfo>, String> {
    if arma3_directory.is_empty() {
        return Err("Arma 3 directory not set".to_string());
    }

    let arma3_path = Path::new(&arma3_directory);
    if !arma3_path.exists() {
        return Err("Arma 3 directory does not exist".to_string());
    }

    let mut mods = Vec::new();

    // Scan Workshop mods
    // First try the !Workshop directory (if it exists in Arma 3 folder)
    let workshop_path = arma3_path.join("!Workshop");
    if workshop_path.exists() {
        for entry in WalkDir::new(&workshop_path)
            .max_depth(1)
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_dir() && entry.path() != workshop_path {
                // Filter out Steam metadata folder
                if let Some(name) = entry.file_name().to_str() {
                    if name == "!DO_NOT_CHANGE_FILES_IN_THESE_FOLDERS" {
                        continue;
                    }
                }
                if let Some(mod_info) = parse_workshop_mod(entry.path()) {
                    mods.push(mod_info);
                }
            }
        }
    }

    // Scan Steam Workshop directory - use provided Steam library path if available
    if let Some(steam_workshop_mods) = scan_steam_workshop_mods_with_path(steam_library_path) {
        mods.extend(steam_workshop_mods);
    }

    // Scan local mods (directories starting with @)
    for entry in WalkDir::new(arma3_path).max_depth(1).into_iter().flatten() {
        if entry.file_type().is_dir() {
            if let Some(name) = entry.file_name().to_str() {
                if name.starts_with('@') && entry.path() != arma3_path {
                    if let Some(mod_info) = parse_local_mod(entry.path()) {
                        mods.push(mod_info);
                    }
                }
            }
        }
    }

    // Scan DLCs (individual DLC directories in Arma 3 root that contain addons folder)
    // Exclude default/free DLCs that are automatically loaded by Arma 3
    let default_dlcs = [
        "Argo",      // Argo and Malden DLC
        "Mark",      // Marksmen DLC
        "Heli",      // Helicopters DLC
        "Kart",      // Karts DLC
        "Curator",   // Zeus DLC
        "Expansion", // Apex DLC (actually paid, but often comes bundled)
        "Orange",    // Laws of War DLC
        "AoW",       // Art of War DLC
        "Tank",      // Tanks DLC
        "Jets",      // Jets DLC
        "Tacops",    // Tac-Ops Mission Pack
        "Enoch",     // Enoch DLC (dependency for Contact, don't show separately)
    ];

    for entry in WalkDir::new(arma3_path).max_depth(1).into_iter().flatten() {
        if entry.file_type().is_dir() && entry.path() != arma3_path {
            if let Some(name) = entry.file_name().to_str() {
                // Skip mod directories (starting with @) and common non-DLC folders
                if !name.starts_with('@')
                    && !name.starts_with('!')
                    && name != "Addons"
                    && name != "Dta"
                    && name != "DirectX"
                    && name != "BattlEye"
                    && !default_dlcs.contains(&name)
                {
                    // Skip default DLCs
                    // Check if this directory contains an addons folder (DLC indicator)
                    let addons_path = entry.path().join("addons");
                    if addons_path.exists() && addons_path.is_dir() {
                        if let Some(mut mod_info) = parse_dlc_mod(entry.path()) {
                            // Map DLC directory names to full names
                            mod_info.name = match name {
                                "Contact" => "Contact".to_string(),
                                "CSLA" => "CSLA Iron Curtain".to_string(),
                                "vn" => "S.O.G. Prairie Fire".to_string(),
                                "GM" => "Global Mobilization".to_string(),
                                "WS" => "Western Sahara".to_string(),
                                "EF" => "Expeditionary Forces".to_string(),
                                "RF" => "Reaction Forces".to_string(),
                                "SPE" => "Spearhead 1944".to_string(),
                                _ => name.to_string(),
                            };
                            mods.push(mod_info);
                        }
                    }
                }
            }
        }
    }

    // Scan custom mods directory (if provided)
    if let Some(custom_dir) = custom_mods_directory {
        if !custom_dir.is_empty() {
            let custom_path = Path::new(&custom_dir);
            if custom_path.exists() {
                for entry in WalkDir::new(custom_path).max_depth(1).into_iter().flatten() {
                    if entry.file_type().is_dir() && entry.path() != custom_path {
                        if let Some(name) = entry.file_name().to_str() {
                            // Check if it's a mod directory (starts with @ or is a numeric workshop ID)
                            if name.starts_with('@') || is_workshop_id(name) {
                                // Determine if it's a workshop mod or local mod based on name
                                let mod_info = if is_workshop_id(name) {
                                    parse_custom_workshop_mod(entry.path())
                                } else {
                                    parse_custom_local_mod(entry.path())
                                };

                                if let Some(mod_info) = mod_info {
                                    mods.push(mod_info);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let titles = titles_from_steam_links(&workshop_path);
    for info in &mut mods {
        if let Some(title) = info.unnamed_workshop_id().and_then(|id| titles.get(id)) {
            info.name = title.clone();
        }
    }

    Ok(mods)
}

fn scan_steam_workshop_mods_with_path(steam_library_path: Option<String>) -> Option<Vec<ModInfo>> {
    let mut possible_steam_paths = Vec::new();

    // If user provided a Steam library path, prioritize it
    if let Some(user_path) = steam_library_path {
        if !user_path.is_empty() {
            possible_steam_paths.push(user_path);
        }
    }

    // Add common Steam installation paths as fallbacks
    possible_steam_paths.extend([
        "C:\\Program Files (x86)\\Steam".to_string(),
        "C:\\Program Files\\Steam".to_string(),
    ]);

    for steam_path in possible_steam_paths {
        let workshop_path = Path::new(&steam_path)
            .join("steamapps")
            .join("workshop")
            .join("content")
            .join("107410"); // Arma 3's Steam app ID

        if workshop_path.exists() {
            let mut mods = Vec::new();

            for entry in WalkDir::new(&workshop_path)
                .max_depth(1)
                .into_iter()
                .flatten()
            {
                if entry.file_type().is_dir() && entry.path() != workshop_path {
                    // Filter out Steam metadata folder
                    if let Some(name) = entry.file_name().to_str() {
                        if name == "!DO_NOT_CHANGE_FILES_IN_THESE_FOLDERS" {
                            continue;
                        }
                    }
                    if let Some(mod_info) = parse_workshop_mod(entry.path()) {
                        mods.push(mod_info);
                    }
                }
            }

            if !mods.is_empty() {
                return Some(mods);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_names_the_game_can_show() {
        let name = |text: &str| name_in_config(text);
        assert_eq!(
            name("protocol = 1;\nname = \"CBA_A3\";").as_deref(),
            Some("CBA_A3")
        );
        assert_eq!(name("  Name=\"Some Mod\";").as_deref(), Some("Some Mod"));
        assert_eq!(name("nameShort = \"SM\";"), None);
        assert_eq!(name("name = $STR_MOD_NAME;"), None);
        assert_eq!(name("name = \"$STR_MOD_NAME\";"), None);
        assert_eq!(name("name = \"\";"), None);
    }

    #[test]
    fn lists_only_workshop_items_that_are_mods() {
        let root = std::env::temp_dir().join(format!("forge-{}", uuid::Uuid::new_v4()));
        let scenario = root.join("111");
        let addon = root.join("222");
        fs::create_dir_all(&scenario).unwrap();
        fs::write(scenario.join("1_legacy.bin"), "").unwrap();
        fs::create_dir_all(addon.join("Addons")).unwrap();
        fs::write(addon.join("meta.cpp"), b"name = \"Caf\xe9\";").unwrap();

        let (scenario, addon) = (parse_workshop_mod(&scenario), parse_workshop_mod(&addon));
        let _ = fs::remove_dir_all(&root);
        assert!(scenario.is_none());
        assert!(addon.unwrap().name.starts_with("Caf"));
    }

    /// Lists this PC's mods: set FORGE_ARMA3 and FORGE_STEAM_LIBRARY, then
    /// `cargo test -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "needs Arma 3 and Workshop mods"]
    async fn names_every_installed_mod() {
        let (Ok(arma3), Ok(library)) = (
            std::env::var("FORGE_ARMA3"),
            std::env::var("FORGE_STEAM_LIBRARY"),
        ) else {
            return;
        };
        let cache = std::env::temp_dir().join(format!("forge-{}.json", uuid::Uuid::new_v4()));

        let mut mods = scan_mods(arma3, Some(library), None).unwrap();
        let count = |mods: &[ModInfo]| {
            mods.iter()
                .filter(|m| m.unnamed_workshop_id().is_some())
                .count()
        };
        println!("{} mods, {} without a name", mods.len(), count(&mods));
        crate::workshop_names::fill_missing_names(&mut mods, &cache).await;
        let _ = fs::remove_file(&cache);

        for info in mods.iter().filter(|m| m.workshop_id.is_some()) {
            println!("{} {}", info.workshop_id.as_deref().unwrap(), info.name);
        }
        assert_eq!(count(&mods), 0);
    }
}
