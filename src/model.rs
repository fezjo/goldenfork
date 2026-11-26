use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One repo in the fork network, with the cheap fields GitHub gives us for
/// free from the fork listing plus the expensive ahead/behind enrichment.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ForkNode {
    pub full_name: String,
    pub owner: String,
    pub name: String,
    pub html_url: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub stars: u64,
    /// Direct forks of this fork (GitHub `forks_count`).
    #[serde(default)]
    pub children: u64,
    #[serde(default)]
    pub open_issues: u64,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub pushed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub default_branch: String,
    #[serde(default)]
    pub depth: u32,
    #[serde(default)]
    pub parent: Option<String>,

    // --- enrichment (1 API call per repo) ---
    #[serde(default)]
    pub ahead: Option<u64>,
    #[serde(default)]
    pub behind: Option<u64>,
    #[serde(default)]
    pub enriched_at: Option<DateTime<Utc>>,
    /// The `pushed_at` value we saw when we ran the compare call. Used to tell
    /// whether the cached ahead/behind is still valid.
    #[serde(default)]
    pub enriched_pushed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub sync_status: Option<String>,
    /// Human readable explanation for missing/failed enrichment.
    #[serde(default)]
    pub note: Option<String>,
}

impl ForkNode {
    pub fn is_enriched(&self) -> bool {
        self.ahead.is_some()
    }

    /// True when the cached compare result still matches the fork's last push,
    /// so a re-run needs no API call at all.
    pub fn is_fresh(&self) -> bool {
        self.is_enriched() && self.enriched_at.is_some() && self.enriched_pushed_at == self.pushed_at
    }

    /// A fork that has not diverged in any way: identical or purely behind, no
    /// stars, no children. These are the noisy "Sync fork" clicks.
    pub fn is_sync_copy(&self) -> bool {
        self.ahead == Some(0) && self.stars == 0 && self.children == 0
    }

    pub fn divergence(&self) -> Option<f64> {
        let (a, b) = (self.ahead?, self.behind?);
        let total = a + b;
        if total == 0 {
            None
        } else {
            Some(a as f64 / total as f64)
        }
    }
}

/// Subset of the GitHub repo object we care about. Used both for
/// `GET /repos/{owner}/{repo}` and for entries in `GET /repos/{owner}/{repo}/forks`.
#[derive(Debug, Clone, Deserialize)]
pub struct RawRepo {
    pub full_name: String,
    pub name: String,
    pub html_url: String,
    #[serde(default)]
    pub owner: Option<RawOwner>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub stargazers_count: u64,
    #[serde(default)]
    pub forks_count: u64,
    #[serde(default)]
    pub open_issues_count: u64,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub pushed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub license: Option<RawLicense>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub default_branch: String,
    /// Present on fork listings: the direct parent of this fork.
    #[serde(default)]
    pub parent: Option<Box<RawParent>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawOwner {
    pub login: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawLicense {
    #[serde(default)]
    pub spdx_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawParent {
    pub full_name: String,
}

impl RawRepo {
    pub fn into_node(self, depth: u32, fallback_parent: &str) -> ForkNode {
        let owner = self
            .owner
            .map(|o| o.login)
            .unwrap_or_else(|| self.full_name.split('/').next().unwrap_or("").to_string());
        let license = self.license.and_then(|l| {
            let spdx = l.spdx_id.filter(|s| s != "NOASSERTION");
            spdx.or(l.name)
        });
        let parent = self
            .parent
            .map(|p| p.full_name)
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| fallback_parent.to_string());
        ForkNode {
            full_name: self.full_name,
            owner,
            name: self.name,
            html_url: self.html_url,
            description: self.description,
            stars: self.stargazers_count,
            children: self.forks_count,
            open_issues: self.open_issues_count,
            created_at: self.created_at,
            pushed_at: self.pushed_at,
            updated_at: self.updated_at,
            language: self.language,
            license,
            archived: self.archived || self.disabled,
            default_branch: if self.default_branch.is_empty() {
                "main".to_string()
            } else {
                self.default_branch
            },
            depth,
            parent: Some(parent),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawCompare {
    #[serde(default)]
    pub ahead_by: u64,
    #[serde(default)]
    pub behind_by: u64,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    #[serde(flatten)]
    pub node: ForkNode,
    pub score: f64,
    pub divergence: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Meta {
    pub budget: u64,
    pub enriched: usize,
    pub cache_hits: usize,
    pub failed: usize,
    pub listed: usize,
    pub depth: u32,
    pub api_calls: u64,
    pub duration_ms: u64,
    pub rate_remaining: Option<u64>,
    pub base_branch: String,
    /// True when this report was rendered from disk without any API calls.
    pub from_cache: bool,
    /// Set when the crawl stopped early (rate limit) or reused a partial cache.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub owner: String,
    pub repo: String,
    pub target: String,
    pub html_url: String,
    pub description: Option<String>,
    pub stars: u64,
    pub forks_total: u64,
    pub fetched_at: DateTime<Utc>,
    pub rows: Vec<Row>,
    pub meta: Meta,
}

/// Serialized next to the report so the browser can show the same score
/// breakdown without duplicating the weight constants by hand.
#[derive(Debug, Clone, Serialize)]
pub struct ScoreConfig {
    pub half_life_days: f64,
    pub w_ahead: f64,
    pub w_stars: f64,
    pub w_children: f64,
    pub w_recency: f64,
    pub w_description: f64,
    pub w_license: f64,
    pub w_behind: f64,
    pub p_archived: f64,
    pub p_sync_copy: f64,
}
