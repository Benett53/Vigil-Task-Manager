//! Games started from Steam.
//!
//! Steam runs each game in its own systemd scope, `app-steam-app<APPID>-<PID>.scope`.
//! There is no desktop entry for it, so the name comes from the game's
//! `appmanifest_<APPID>.acf` and the icon from Steam's library cache.

use super::desktop;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The Steam app ID of an application ID taken from the cgroup (`steam-app4000`).
pub fn app_id(cgroup_app: &str) -> Option<u32> {
    let digits = cgroup_app.strip_prefix("steam-app")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Name of the game from its manifest (looked up once per game).
pub fn game_name(id: u32) -> Option<String> {
    static NAMES: OnceLock<Mutex<HashMap<u32, Option<String>>>> = OnceLock::new();
    let names = NAMES.get_or_init(Default::default);
    if let Some(name) = names.lock().ok()?.get(&id) {
        return name.clone();
    }
    let file = format!("appmanifest_{id}.acf");
    let name = roots()
        .iter()
        .flat_map(|root| libraries(root))
        .find_map(|lib| std::fs::read_to_string(lib.join("steamapps").join(&file)).ok())
        .and_then(|text| vdf_value(&text, "name"))
        .filter(|n| !n.is_empty());
    names.lock().ok()?.insert(id, name.clone());
    name
}

/// The small game icon Steam keeps in its library cache (32×32 JPEG).
pub fn icon_file(id: u32) -> Option<PathBuf> {
    for root in roots() {
        let cache = root.join("appcache/librarycache");
        // Current layout: `<id>/<sha1 of the icon>.jpg`.
        if let Ok(dir) = std::fs::read_dir(cache.join(id.to_string())) {
            for entry in dir.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if let Some(stem) = name.strip_suffix(".jpg")
                    && stem.len() == 40
                    && stem.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Some(entry.path());
                }
            }
        }
        // Older layout.
        let old = cache.join(format!("{id}_icon.jpg"));
        if old.is_file() {
            return Some(old);
        }
    }
    None
}

/// Steam installations of this user (native, `~/.steam` link, Flatpak).
fn roots() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(data) = desktop::data_home() {
        candidates.push(data.join("Steam"));
    }
    if let Some(home) = desktop::home_dir() {
        candidates.push(home.join(".steam/steam"));
        candidates.push(home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for c in candidates {
        if let Ok(real) = std::fs::canonicalize(&c)
            && real.join("steamapps").is_dir()
            && !roots.contains(&real)
        {
            roots.push(real);
        }
    }
    roots
}

/// Library folders of a Steam installation, the installation itself first.
fn libraries(root: &Path) -> Vec<PathBuf> {
    let mut libs = vec![root.to_path_buf()];
    if let Ok(text) = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) {
        for line in text.lines() {
            if let Some(path) = vdf_pair(line).filter(|(k, _)| *k == "path").map(|(_, v)| v) {
                let path = PathBuf::from(path);
                if !libs.contains(&path) {
                    libs.push(path);
                }
            }
        }
    }
    libs
}

/// First value of `key` in a Valve KeyValues text.
fn vdf_value(text: &str, key: &str) -> Option<String> {
    text.lines()
        .filter_map(vdf_pair)
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}

/// A `"key"  "value"` line.
fn vdf_pair(line: &str) -> Option<(&str, String)> {
    let rest = line.trim().strip_prefix('"')?;
    let (key, rest) = rest.split_once('"')?;
    let rest = rest.trim_start().strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some((key, value)),
            '\\' => match chars.next() {
                Some('n') => value.push('\n'),
                Some('t') => value.push('\t'),
                Some(other) => value.push(other),
                None => return None,
            },
            _ => value.push(c),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_from_cgroups() {
        assert_eq!(app_id("steam-app4000"), Some(4000));
        assert_eq!(app_id("steam-app"), None);
        assert_eq!(app_id("steam"), None);
        assert_eq!(app_id("steam-app12x"), None);
    }

    #[test]
    fn manifest_values() {
        let acf = "\"AppState\"\n{\n\t\"appid\"\t\t\"4000\"\n\t\"name\"\t\t\"Garry's Mod\"\n\t\"installdir\"\t\t\"GarrysMod\"\n}\n";
        assert_eq!(vdf_value(acf, "name").as_deref(), Some("Garry's Mod"));
        assert_eq!(vdf_value(acf, "missing"), None);
        let lib = "\t\t\"path\"\t\t\"/home/u/Games\\\\Steam \\\"Lib\\\"\"";
        assert_eq!(
            vdf_pair(lib),
            Some(("path", "/home/u/Games\\Steam \"Lib\"".to_owned()))
        );
        // Section headers have no value.
        assert_eq!(vdf_pair("\"AppState\""), None);
    }
}
