use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::model::ForkNode;

pub const CACHE_VERSION: u32 = 2;

/// Everything we need to make a re-run nearly free: the fork graph, the
/// enrichment results (with the `pushed_at` they were valid for), the page
/// count per repo so conditional requests know how far to look, and the ETags.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CachedUpstream {
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub stars: u64,
    #[serde(default)]
    pub forks_total: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cache {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub base_branch: String,
    #[serde(default)]
    pub fetched_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub upstream: Option<CachedUpstream>,
    #[serde(default)]
    pub nodes: BTreeMap<String, ForkNode>,
    #[serde(default)]
    pub pages: BTreeMap<String, u32>,
    #[serde(default)]
    pub etags: BTreeMap<String, String>,
    /// True when the cached data came from an interrupted (rate-limited) run.
    #[serde(default)]
    pub warning: Option<String>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            version: CACHE_VERSION,
            target: String::new(),
            base_branch: String::new(),
            fetched_at: None,
            upstream: None,
            nodes: BTreeMap::new(),
            pages: BTreeMap::new(),
            etags: BTreeMap::new(),
            warning: None,
        }
    }
}

impl Cache {
    pub fn load(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Cache>(&text) {
                Ok(cache) if cache.version == CACHE_VERSION => cache,
                Ok(_) => {
                    eprintln!("cache format changed; rebuilding");
                    Cache::default()
                }
                Err(e) => {
                    eprintln!("ignoring unreadable cache {}: {e}", path.display());
                    Cache::default()
                }
            },
            Err(_) => Cache::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)
                .with_context(|| format!("creating cache dir {}", dir.display()))?;
        }
        let tmp = tmp_path(path);
        let text = serde_json::to_string(self).context("serializing cache")?;
        fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
        Ok(())
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut tmp = path.to_path_buf();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "cache".into());
    tmp.set_file_name(format!("{name}.tmp"));
    tmp
}

pub fn cache_path(dir: &Path, owner: &str, repo: &str) -> PathBuf {
    dir.join(format!("{owner}__{repo}.json"))
}

/// `$XDG_CACHE_HOME/goldenfork`, falling back to `~/.cache/goldenfork`.
/// macOS and Windows get their conventional locations when XDG is unset.
pub fn default_cache_dir() -> PathBuf {
    if let Some(xdg) = env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("goldenfork");
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join("Library/Caches/goldenfork");
    }
    #[cfg(target_os = "windows")]
    if let Some(local) = env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(local).join("goldenfork");
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(".cache/goldenfork");
    }
    PathBuf::from(".cache/goldenfork")
}

/// Older builds kept the cache in `./.cache/goldenfork`. Move it into the XDG
/// location once, so upgrading doesn't throw away accumulated compare results.
pub fn migrate_legacy(target: &Path) {
    if target.exists() {
        return;
    }
    let legacy = PathBuf::from(".cache/goldenfork");
    if !legacy.is_dir() || !fs::create_dir_all(target).is_ok() {
        return;
    }
    let mut moved = 0;
    if let Ok(entries) = fs::read_dir(&legacy) {
        for entry in entries.flatten() {
            let from = entry.path();
            if from.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let to = target.join(entry.file_name());
            let moved_ok = fs::rename(&from, &to).is_ok()
                || (fs::copy(&from, &to).is_ok() && fs::remove_file(&from).is_ok());
            if moved_ok {
                moved += 1;
            }
        }
    }
    if moved > 0 {
        eprintln!(
            "moved {moved} cache file(s) from .cache/goldenfork to {}",
            target.display()
        );
        let _ = fs::remove_dir(&legacy);
        if let Some(parent) = legacy.parent() {
            let _ = fs::remove_dir(parent);
        }
    }
}
