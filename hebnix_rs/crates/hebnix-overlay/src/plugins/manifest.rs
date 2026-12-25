//! plugin discovery + manifests.
//!
//! a plugin is a folder in plugins/ with a plugin.toml and the lua file it
//! names. identity is the slug (the folder name), not the display name.
//! broken folders come back with an error set instead of getting dropped.

use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct PluginManifest {
    pub name: String,
    pub author: String,
    pub version: String,
    pub entry: String,
    pub plugin_id: Option<String>,
    /// capabilities the plugin declares it needs, enforced by the host.
    pub permissions: PluginPermissions,
    /// `extended = true`: the plugin needs the Extended Plugin API (see `needs_extended`).
    pub extended: bool,
}

/// per-plugin capability grants, declared under [permissions] in plugin.toml.
/// Absent keys default to no access, so a plugin only gets what it asks for.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PluginPermissions {
    /// directory roots this plugin may read via hebnix.read_file. Entries may
    /// contain %VAR% environment placeholders (e.g. "%LOCALAPPDATA%/Spotify").
    /// A read is allowed only if the target canonicalizes under one of these.
    pub read_roots: Vec<String>,
}

impl Default for PluginManifest {
    fn default() -> Self {
        Self {
            name: String::new(),
            author: "Unknown".to_string(),
            version: "1.0".to_string(),
            entry: String::new(),
            plugin_id: None,
            permissions: PluginPermissions::default(),
            extended: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DiscoveredPlugin {
    pub slug: String,
    pub entry_path: PathBuf,
    pub manifest: PluginManifest,
    pub error: Option<String>,
}

impl DiscoveredPlugin {
    pub fn filename(&self) -> String {
        format!("{}/{}", self.slug, self.manifest.entry)
    }
}

const RESERVED_DIRS: [&str; 3] = ["config", "cache", "runtime"];

pub fn discover_plugins(plugin_dir: &Path) -> Vec<DiscoveredPlugin> {
    let mut found: Vec<DiscoveredPlugin> = Vec::new();
    let Ok(entries) = std::fs::read_dir(plugin_dir) else {
        return found;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if name.starts_with("__") || name.starts_with('.') {
            continue;
        }

        if !path.is_dir() {
            if name.ends_with(".lua") {
                let slug = name.trim_end_matches(".lua").to_string();
                found.push(broken(
                    &slug,
                    &path,
                    format!("loose .lua files aren't plugins, move it to {slug}/main.lua and add a plugin.toml"),
                ));
            }
            continue;
        }
        if RESERVED_DIRS.contains(&name.as_str()) {
            continue;
        }

        match read_manifest(&path.join("plugin.toml")) {
            Err(e) => {
                let error = match nested_plugin(&path) {
                    Some(inner) => format!("plugin.toml is one folder too deep, move {name}/{inner} up into plugins"),
                    None => e,
                };
                found.push(broken(&name, &path, error));
            }
            Ok(manifest) => {
                let entry_path = path.join(&manifest.entry);
                if entry_path.is_file() {
                    // Lite has no game patches, so a plugin needing them can't be turned on
                    let error = (crate::edition::is_lite() && needs_extended(&manifest, &path))
                        .then(|| EXTENDED_IN_LITE.to_string());
                    found.push(DiscoveredPlugin {
                        slug: name,
                        entry_path,
                        manifest,
                        error,
                    });
                } else {
                    let missing = manifest.entry.clone();
                    let mut plugin = broken(
                        &name,
                        &path,
                        format!("plugin.toml points at {missing}, which isn't there"),
                    );
                    plugin.manifest.name = manifest.name;
                    found.push(plugin);
                }
            }
        }
    }

    found.sort_by(|a, b| a.slug.cmp(&b.slug));
    found
}

fn broken(slug: &str, dir: &Path, error: String) -> DiscoveredPlugin {
    DiscoveredPlugin {
        slug: slug.to_string(),
        entry_path: dir.to_path_buf(),
        manifest: PluginManifest {
            name: slug.to_string(),
            ..Default::default()
        },
        error: Some(error),
    }
}

/// the only direct subfolder with a plugin.toml, if `dir` has no plugin.toml itself
fn nested_plugin(dir: &Path) -> Option<String> {
    if dir.join("plugin.toml").exists() {
        return None;
    }
    let mut inner = std::fs::read_dir(dir).ok()?.flatten().filter(|e| e.path().join("plugin.toml").is_file());
    let only = inner.next()?;
    inner.next().is_none().then(|| only.file_name().to_string_lossy().into_owned())
}

fn read_manifest(path: &Path) -> Result<PluginManifest, String> {
    let text = std::fs::read_to_string(path).map_err(|_| "no plugin.toml".to_string())?;
    let manifest: PluginManifest =
        toml::from_str(&text).map_err(|e| format!("plugin.toml won't parse: {e}"))?;
    if manifest.name.trim().is_empty() {
        return Err("plugin.toml has no name".to_string());
    }
    if manifest.entry.trim().is_empty() {
        return Err("plugin.toml has no entry".to_string());
    }
    Ok(manifest)
}

/// Why Hebnix Lite won't turn on a plugin that `needs_extended`.
pub const EXTENDED_IN_LITE: &str =
    "Extended Plugin API is not available in Hebnix Lite. Use the full Hebnix to run this plugin.";

/// The Extended Plugin API: the calls only the full Hebnix has, because they
/// drive Rocket League through its patches (lua_api.rs, not available in Hebnix Lite).
const EXTENDED_CALLS: [&str; 11] = [
    "hebnix.queue", "hebnix.party", "hebnix.settings", "hebnix.game",
    "hebnix.chat.msg", "hebnix.chat.say", "hebnix.chat.history",
    "hebnix.map", "hebnix.workshop", "hebnix.training", "hebnix.ball",
];

/// Whether a plugin uses the Extended Plugin API: it says `extended = true` in
/// plugin.toml, or one of its Lua files calls an `EXTENDED_CALLS` table.
/// shortcut: a text search, so a comment naming a call counts and `hebnix["queue"]` doesn't; set `extended` in plugin.toml to be sure
pub fn needs_extended(manifest: &PluginManifest, dir: &Path) -> bool {
    manifest.extended || lua_mentions(dir, 0, &EXTENDED_CALLS)
}

/// What a plugin has to say for Hebnix to turn on the game's `InputChange` events:
/// they reach every plugin that listens, so only ones that read them get them.
/// shortcut: the same text search as `needs_extended`
const INPUT_CALLS: [&str; 3] = ["hebnix.car_input", "InputChange", "CameraChange"];

/// Whether a plugin reads the car input: `hebnix.car_input()` or the `InputChange` event.
pub fn wants_inputs(dir: &Path) -> bool {
    lua_mentions(dir, 0, &INPUT_CALLS)
}

fn lua_mentions(dir: &Path, depth: u8, needles: &[&str]) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return depth < 4 && lua_mentions(&path, depth + 1, needles);
        }
        if path.extension().is_none_or(|ext| !ext.eq_ignore_ascii_case("lua"))
            || entry.metadata().is_ok_and(|m| m.len() > 4 * 1024 * 1024)
        {
            return false;
        }
        // `hebnix . queue` is still a call
        let text: String = std::fs::read_to_string(&path).unwrap_or_default().split_whitespace().collect();
        needles.iter().any(|call| text.contains(call))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// puts a working plugin in each of `plugins`, then returns what discovery says about "outer"
    fn outer_error(test: &str, plugins: &[&str]) -> Option<String> {
        let dir = std::env::temp_dir().join(format!("hebnix-manifest-{test}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("outer/empty")).unwrap();
        for plugin in plugins {
            let plugin = dir.join(plugin);
            std::fs::create_dir_all(&plugin).unwrap();
            std::fs::write(plugin.join("plugin.toml"), "name = \"Test\"\nentry = \"main.lua\"").unwrap();
            std::fs::write(plugin.join("main.lua"), "").unwrap();
        }
        let found = discover_plugins(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].slug, "outer");
        found[0].error.clone()
    }

    #[test]
    fn plugin_nested_once_says_which_folder_to_move() {
        assert_eq!(
            outer_error("nested", &["outer/inner"]).as_deref(),
            Some("plugin.toml is one folder too deep, move outer/inner up into plugins")
        );
    }

    #[test]
    fn folder_without_a_plugin_has_no_plugin_toml() {
        assert_eq!(outer_error("none", &[]).as_deref(), Some("no plugin.toml"));
    }

    #[test]
    fn folder_with_several_plugins_has_no_plugin_toml() {
        assert_eq!(outer_error("several", &["outer/a", "outer/b"]).as_deref(), Some("no plugin.toml"));
    }

    #[test]
    fn normal_plugin_has_no_error() {
        assert_eq!(outer_error("normal", &["outer"]), None);
    }
}
