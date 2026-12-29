//! Titles for Workshop mods whose own files have no usable name.
//!
//! They come from Steam's public Workshop API, which needs no account or key,
//! and are remembered so each mod is only looked up once.

use crate::mod_updater::http_client;
use crate::mods::ModInfo;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

const DETAILS_URL: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";

#[derive(Deserialize)]
struct DetailsReply {
    response: Details,
}

#[derive(Deserialize)]
struct Details {
    #[serde(default)]
    publishedfiledetails: Vec<PublishedFile>,
}

#[derive(Deserialize)]
struct PublishedFile {
    publishedfileid: String,
    /// Missing when the item was removed or is hidden.
    title: Option<String>,
}

/// Name the mods that still show only their Workshop ID. Without a connection
/// they keep the ID and are tried again on the next scan.
pub async fn fill_missing_names(mods: &mut [ModInfo], cache_path: &Path) {
    let mut names: HashMap<String, String> = fs::read_to_string(cache_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();

    let mut unknown: Vec<String> = mods
        .iter()
        .filter_map(ModInfo::unnamed_workshop_id)
        .filter(|id| !names.contains_key(*id))
        .map(str::to_string)
        .collect();
    unknown.sort();
    unknown.dedup();

    if !unknown.is_empty() {
        match fetch_titles(&unknown).await {
            Ok(titles) => {
                names.extend(titles);
                match serde_json::to_string_pretty(&names) {
                    Ok(text) => {
                        if let Err(e) = fs::write(cache_path, text) {
                            eprintln!("Failed to save Workshop names: {}", e);
                        }
                    }
                    Err(e) => eprintln!("Failed to save Workshop names: {}", e),
                }
            }
            Err(e) => eprintln!("Failed to look up Workshop names: {}", e),
        }
    }

    for info in mods {
        if let Some(name) = info.unnamed_workshop_id().and_then(|id| names.get(id)) {
            info.name = name.clone();
        }
    }
}

async fn fetch_titles(ids: &[String]) -> Result<HashMap<String, String>, String> {
    let mut form = vec![("itemcount".to_string(), ids.len().to_string())];
    for (index, id) in ids.iter().enumerate() {
        form.push((format!("publishedfileids[{}]", index), id.clone()));
    }

    let reply: DetailsReply = http_client()?
        .post(DETAILS_URL)
        .timeout(Duration::from_secs(5))
        .form(&form)
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;

    Ok(reply
        .response
        .publishedfiledetails
        .into_iter()
        .filter_map(|file| {
            let title = file.title?.trim().to_string();
            (!title.is_empty()).then_some((file.publishedfileid, title))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unnamed(id: &str) -> ModInfo {
        ModInfo {
            name: id.into(),
            path: String::new(),
            enabled: false,
            mod_type: "workshop".into(),
            workshop_id: Some(id.into()),
            size: None,
            last_modified: None,
            extensions: Vec::new(),
        }
    }

    #[tokio::test]
    async fn uses_remembered_names() {
        let cache = std::env::temp_dir().join(format!("forge-{}.json", uuid::Uuid::new_v4()));
        fs::write(&cache, r#"{"123": "Some Mod"}"#).unwrap();
        let mut mods = [unnamed("123")];
        fill_missing_names(&mut mods, &cache).await;
        let _ = fs::remove_file(&cache);
        assert_eq!(mods[0].name, "Some Mod");
    }

    /// Asks Steam for a real title: `cargo test -- --ignored`
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn looks_up_names_on_steam() {
        let cache = std::env::temp_dir().join(format!("forge-{}.json", uuid::Uuid::new_v4()));
        let mut mods = [unnamed("3123207499")];
        fill_missing_names(&mut mods, &cache).await;
        let saved = fs::read_to_string(&cache).unwrap_or_default();
        let _ = fs::remove_file(&cache);
        assert_eq!(mods[0].name, "Advanced Grappling");
        assert!(saved.contains("Advanced Grappling"));
    }
}
