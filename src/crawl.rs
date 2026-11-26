use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use anyhow::{Context, Result};
use chrono::Utc;
use crossbeam_channel::{unbounded, Receiver};

use crate::cache::{cache_path, Cache, CachedUpstream, CACHE_VERSION};
use crate::github::{forks_url, ApiError, Fetched, Github};
use crate::model::{ForkNode, Meta, RawRepo, Report, Row};
use crate::score;

/// How many forks get the expensive ahead/behind call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Budget {
    /// No compare calls at all: free listing fields only.
    None,
    /// Every discovered fork.
    All,
    /// The top N by priority.
    Limit(u64),
}

impl Budget {
    pub fn parse(value: &str) -> Result<Self> {
        let value = value.trim().to_ascii_lowercase();
        match value.as_str() {
            "all" | "unlimited" | "every" => Ok(Budget::All),
            "0" | "none" | "off" => Ok(Budget::None),
            other => {
                let n = other
                    .parse::<u64>()
                    .with_context(|| format!("invalid budget {other:?}: use a number, 0, or all"))?;
                Ok(Budget::Limit(n))
            }
        }
    }

    /// How many of the available candidates to measure.
    pub fn count(self, available: usize) -> usize {
        match self {
            Budget::None => 0,
            Budget::All => available,
            Budget::Limit(n) => (n as usize).min(available),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rank {
    Score,
    Stars,
    Newest,
}

impl Rank {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "score" | "priority" | "interesting" => Rank::Score,
            "stars" => Rank::Stars,
            "newest" | "recent" => Rank::Newest,
            other => anyhow::bail!("unknown rank {other:?}; use score, stars or newest"),
        })
    }
}

pub struct RunOptions {
    pub owner: String,
    pub repo: String,
    pub depth: u32,
    pub budget: Budget,
    pub concurrency: usize,
    pub max_repos: usize,
    pub refresh: bool,
    pub rank: Rank,
    pub cache_dir: PathBuf,
    pub verbose: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Progress {
    pub phase: String,
    pub listed: u64,
    pub discovered: u64,
    pub planned: u64,
    pub enriched: u64,
    pub cache_hits: u64,
    pub api_calls: u64,
    pub budget: u64,
    pub message: String,
}

#[derive(Clone, Default)]
pub struct ProgressHandle(Arc<Mutex<Progress>>);

impl ProgressHandle {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Progress::default())))
    }

    pub fn update(&self, f: impl FnOnce(&mut Progress)) {
        if let Ok(mut guard) = self.0.lock() {
            f(&mut guard);
        }
    }

    pub fn snapshot(&self) -> Progress {
        self.0.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

pub fn run(opts: &RunOptions, gh: &Github, progress: &ProgressHandle) -> Result<Report> {
    let started = Instant::now();
    let target = format!("{}/{}", opts.owner, opts.repo);

    progress.update(|p| {
        p.phase = "upstream".into();
        p.budget = match opts.budget {
            Budget::Limit(n) => n,
            _ => 0,
        };
        p.message = format!("reading {target}");
    });

    let upstream = match gh.repo(&target) {
        Ok(repo) => repo,
        Err(e) => {
            if let Some(note) = gh.rate_limit_note() {
                anyhow::bail!("{note}; nothing was fetched. Add a token or try again later.");
            }
            return Err(e).with_context(|| format!("fetching upstream repo {target}"));
        }
    };
    let base_branch = if upstream.default_branch.is_empty() {
        "main".to_string()
    } else {
        upstream.default_branch.clone()
    };

    let cache_file = cache_path(&opts.cache_dir, &opts.owner, &opts.repo);
    let cache = if opts.refresh {
        Cache::default()
    } else {
        Cache::load(&cache_file)
    };

    progress.update(|p| {
        p.phase = "listing".into();
        p.message = "discovering forks".into();
    });

    let listed = list_network(gh, opts, &cache, &target, progress)?;

    progress.update(|p| {
        p.phase = "enriching".into();
        p.discovered = listed.nodes.len() as u64;
        p.listed = listed.nodes.len() as u64;
        p.message = format!("{} forks discovered", listed.nodes.len());
    });

    let mut nodes = listed.nodes;
    recompute_depths(&mut nodes, &target);
    let stats = enrich(gh, &mut nodes, opts, &target, &base_branch, progress)?;

    let cache = Cache {
        version: CACHE_VERSION,
        target: target.clone(),
        base_branch: base_branch.clone(),
        fetched_at: Some(Utc::now()),
        upstream: Some(CachedUpstream {
            html_url: upstream.html_url.clone(),
            description: upstream.description.clone(),
            stars: upstream.stargazers_count,
            forks_total: upstream.forks_count,
        }),
        nodes: nodes.clone(),
        pages: listed.pages,
        etags: listed.etags,
        warning: gh.rate_limit_note(),
    };
    if let Err(e) = cache.save(&cache_file) {
        eprintln!("warning: could not save cache: {e:#}");
    }

    let now = Utc::now();
    let rows = build_rows(&nodes);

    let enriched = nodes.values().filter(|n| n.is_enriched()).count();
    let duration_ms = started.elapsed().as_millis() as u64;
    let warning = gh.rate_limit_note().map(|note| {
        format!(
            "{note}. Showing partial results: {} forks discovered, {} with ahead/behind.",
            nodes.len(),
            enriched
        )
    });

    progress.update(|p| {
        p.phase = "done".into();
        p.enriched = stats.enriched_now as u64;
        p.planned = stats.planned as u64;
        p.cache_hits = stats.cache_hits as u64;
        p.discovered = nodes.len() as u64;
        p.api_calls = gh.calls();
        p.message = format!(
            "{} forks, {} enriched, {} API calls in {:.1}s",
            nodes.len(),
            enriched,
            gh.calls(),
            duration_ms as f64 / 1000.0
        );
    });

    Ok(Report {
        owner: opts.owner.clone(),
        repo: opts.repo.clone(),
        target,
        html_url: upstream.html_url,
        description: upstream.description,
        stars: upstream.stargazers_count,
        forks_total: upstream.forks_count,
        fetched_at: now,
        meta: Meta {
            budget: match opts.budget {
                Budget::Limit(n) => n,
                _ => 0,
            },
            enriched,
            cache_hits: stats.cache_hits,
            failed: stats.failed,
            listed: nodes.len(),
            depth: opts.depth,
            api_calls: gh.calls(),
            duration_ms,
            rate_remaining: gh.remaining(),
            base_branch,
            from_cache: false,
            warning,
        },
        rows,
    })
}

fn build_rows(nodes: &BTreeMap<String, ForkNode>) -> Vec<Row> {
    let now = Utc::now();
    let mut rows: Vec<Row> = nodes
        .values()
        .map(|node| Row {
            node: node.clone(),
            score: score::score(node, now),
            divergence: node.divergence(),
        })
        .collect();
    rows.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.node.full_name.cmp(&b.node.full_name))
    });
    rows
}

/// Render whatever is already in the cache. No HTTP client, no token, no
/// network: useful for re-sorting, re-rendering and browsing offline.
pub fn from_cache(opts: &RunOptions) -> Result<Report> {
    let target = format!("{}/{}", opts.owner, opts.repo);
    let path = cache_path(&opts.cache_dir, &opts.owner, &opts.repo);
    let cache = Cache::load(&path);

    if cache.nodes.is_empty() {
        anyhow::bail!(
            "no cached forks for {target} in {}\n\
             run `goldenfork {target}` once to populate it, or pass --cache-dir",
            path.display()
        );
    }
    if !cache.target.is_empty() && cache.target != target {
        anyhow::bail!(
            "cache {} belongs to {}, not {}",
            path.display(),
            cache.target,
            target
        );
    }

    let mut nodes = cache.nodes;
    recompute_depths(&mut nodes, &target);
    let rows = build_rows(&nodes);
    let enriched = nodes.values().filter(|n| n.is_enriched()).count();
    let max_depth = nodes.values().map(|n| n.depth).max().unwrap_or(1);
    let upstream = cache.upstream.unwrap_or_default();
    let base_branch = if cache.base_branch.is_empty() {
        "main".to_string()
    } else {
        cache.base_branch
    };
    let fetched_at = cache.fetched_at.unwrap_or_else(Utc::now);
    let forks_total = if upstream.forks_total > 0 {
        upstream.forks_total
    } else {
        nodes.len() as u64
    };
    let html_url = if upstream.html_url.is_empty() {
        format!("https://github.com/{target}")
    } else {
        upstream.html_url
    };

    Ok(Report {
        owner: opts.owner.clone(),
        repo: opts.repo.clone(),
        target,
        html_url,
        description: upstream.description,
        stars: upstream.stars,
        forks_total,
        fetched_at,
        rows,
        meta: Meta {
            budget: 0,
            enriched,
            cache_hits: enriched,
            failed: 0,
            listed: nodes.len(),
            depth: max_depth,
            api_calls: 0,
            duration_ms: 0,
            rate_remaining: None,
            base_branch,
            from_cache: true,
            warning: cache.warning,
        },
    })
}

// ---------------------------------------------------------------------------
// Phase 1: walk the fork network
// ---------------------------------------------------------------------------

struct Listed {
    nodes: BTreeMap<String, ForkNode>,
    pages: BTreeMap<String, u32>,
    etags: BTreeMap<String, String>,
}

#[derive(Clone)]
struct ListJob {
    full: String,
    depth: u32,
}

struct Shared {
    nodes: Mutex<BTreeMap<String, ForkNode>>,
    pages: Mutex<BTreeMap<String, u32>>,
    etags: Mutex<BTreeMap<String, String>>,
    queued: Mutex<HashSet<String>>,
    pending: AtomicUsize,
    fatal: Mutex<Option<String>>,
}

fn list_network(
    gh: &Github,
    opts: &RunOptions,
    cache: &Cache,
    target: &str,
    progress: &ProgressHandle,
) -> Result<Listed> {
    let shared = Arc::new(Shared {
        nodes: Mutex::new(BTreeMap::new()),
        pages: Mutex::new(cache.pages.clone()),
        etags: Mutex::new(cache.etags.clone()),
        queued: Mutex::new(HashSet::new()),
        pending: AtomicUsize::new(0),
        fatal: Mutex::new(None),
    });

    let workers = opts.concurrency.clamp(2, 8);
    let (tx, rx) = unbounded::<Option<ListJob>>();

    shared.queued.lock().unwrap().insert(target.to_string());
    shared.pending.fetch_add(1, AtomicOrdering::SeqCst);
    tx.send(Some(ListJob {
        full: target.to_string(),
        depth: 0,
    }))
    .ok();

    thread::scope(|scope| {
        for _ in 0..workers {
            let rx: Receiver<Option<ListJob>> = rx.clone();
            let tx = tx.clone();
            let shared = Arc::clone(&shared);
            scope.spawn(move || {
                while let Ok(Some(job)) = rx.recv() {
                    if !gh.is_rate_limited() {
                        if let Err(e) = handle_list_job(gh, opts, cache, &shared, &job, &tx) {
                            if job.depth == 0 {
                                *shared.fatal.lock().unwrap() = Some(format!("{e:#}"));
                            } else if opts.verbose {
                                eprintln!("skipping {}: {e}", job.full);
                            }
                        }
                    }
                    progress.update(|p| {
                        p.listed = shared.nodes.lock().map(|n| n.len() as u64).unwrap_or(0);
                        p.discovered = p.listed;
                    });
                    if shared.pending.fetch_sub(1, AtomicOrdering::SeqCst) == 1 {
                        for _ in 0..workers {
                            let _ = tx.send(None);
                        }
                    }
                }
            });
        }
        drop(tx);
    });

    if let Some(err) = shared.fatal.lock().unwrap().take() {
        anyhow::bail!("could not list forks of {target}: {err}");
    }

    let nodes = shared.nodes.lock().unwrap().clone();
    let pages = shared.pages.lock().unwrap().clone();
    let etags = shared.etags.lock().unwrap().clone();

    if nodes.is_empty() {
        if let Some(note) = gh.rate_limit_note() {
            anyhow::bail!("{note}; nothing was fetched. Add a token or try again later.");
        }
        anyhow::bail!("no forks found for {target}");
    }
    Ok(Listed {
        nodes,
        pages,
        etags,
    })
}

fn handle_list_job(
    gh: &Github,
    opts: &RunOptions,
    cache: &Cache,
    shared: &Arc<Shared>,
    job: &ListJob,
    tx: &crossbeam_channel::Sender<Option<ListJob>>,
) -> Result<()> {
    let child_depth = job.depth + 1;
    let mut kids = match list_children(gh, opts, cache, shared, &job.full, child_depth)? {
        Some(kids) => kids,
        None => {
            // 304 on every page: reconstruct the children from the cache.
            cache
                .nodes
                .values()
                .filter(|n| n.parent.as_deref() == Some(job.full.as_str()))
                .cloned()
                .collect()
        }
    };

    let mut new_jobs: Vec<ListJob> = Vec::new();
    {
        let mut nodes = shared.nodes.lock().unwrap();
        for kid in kids.drain(..) {
            if nodes.len() >= opts.max_repos && !nodes.contains_key(&kid.full_name) {
                continue;
            }
            let merged = match nodes.get(&kid.full_name) {
                Some(existing) => merge_node(existing.clone(), kid),
                None => kid,
            };
            nodes.insert(merged.full_name.clone(), merged.clone());

            if merged.depth < opts.depth && merged.children > 0 {
                let mut queued = shared.queued.lock().unwrap();
                if queued.insert(merged.full_name.clone()) {
                    new_jobs.push(ListJob {
                        full: merged.full_name.clone(),
                        depth: merged.depth,
                    });
                }
            }
        }
    }

    if !gh.is_rate_limited() {
        for new_job in new_jobs {
            shared.pending.fetch_add(1, AtomicOrdering::SeqCst);
            if tx.send(Some(new_job)).is_err() {
                shared.pending.fetch_sub(1, AtomicOrdering::SeqCst);
                break;
            }
        }
    }
    Ok(())
}

/// Returns None when every page came back 304 and the caller should reuse the
/// cached children.
fn list_children(
    gh: &Github,
    opts: &RunOptions,
    cache: &Cache,
    shared: &Arc<Shared>,
    full: &str,
    depth: u32,
) -> Result<Option<Vec<ForkNode>>> {
    if !opts.refresh {
        if let Some(&known) = shared.pages.lock().unwrap().get(full) {
            let known = known.clamp(1, 200).min(page_cap(opts.max_repos));
            let pages: Vec<u32> = (1..=known).collect();
            let checks = fetch_pages(gh, full, &pages, true, &shared.etags, opts.concurrency)?;
            if !checks.is_empty() && checks.iter().all(|p| p.not_modified) {
                let cached_kids = cache
                    .nodes
                    .values()
                    .filter(|n| n.parent.as_deref() == Some(full))
                    .count();
                let expected = cache.nodes.get(full).map(|n| n.children).unwrap_or(0);
                if cached_kids > 0 || expected == 0 {
                    return Ok(None);
                }
            }
        }
    }

    // Page 1 tells us the last page via the Link header, then 2..=last fan out
    // in parallel. Walking pagination one page at a time is the difference
    // between ~1s and ~10s on a repo with a thousand forks.
    let cap = page_cap(opts.max_repos);
    let first = fetch_pages(gh, full, &[1], false, &shared.etags, 1)?;
    let first = first.into_iter().next().unwrap_or(PageData {
        page: 1,
        items: Vec::new(),
        last_page: None,
        not_modified: false,
    });
    let total_pages = first.last_page.unwrap_or(1).clamp(1, 200);
    let last = total_pages.min(cap);
    let mut raw: Vec<RawRepo> = first.items;
    if last > 1 && !gh.is_rate_limited() {
        let pages: Vec<u32> = (2..=last).collect();
        for page in fetch_pages(gh, full, &pages, false, &shared.etags, opts.concurrency)? {
            raw.extend(page.items);
        }
    }
    if raw.len() > opts.max_repos {
        raw.truncate(opts.max_repos);
    }
    // Only remember the page count when the list is complete: a cap or a
    // rate limit must not make the next run believe it already has everything.
    if last == total_pages && !gh.is_rate_limited() {
        shared.pages.lock().unwrap().insert(full.to_string(), last);
    }
    Ok(Some(
        raw.into_iter().map(|r| r.into_node(depth, full)).collect(),
    ))
}

fn page_cap(max_repos: usize) -> u32 {
    ((max_repos.max(1) as u64).div_ceil(100)).clamp(1, 200) as u32
}

struct PageData {
    page: u32,
    items: Vec<RawRepo>,
    last_page: Option<u32>,
    not_modified: bool,
}

#[allow(clippy::redundant_locals)]
fn fetch_pages(
    gh: &Github,
    full: &str,
    pages: &[u32],
    conditional: bool,
    etags: &Mutex<BTreeMap<String, String>>,
    threads: usize,
) -> Result<Vec<PageData>> {
    if pages.is_empty() {
        return Ok(Vec::new());
    }
    let cursor = AtomicUsize::new(0);
    let out = Mutex::new(Vec::with_capacity(pages.len()));
    let failure: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let threads = threads.clamp(1, 8).min(pages.len());

    if std::env::var("GOLDENFORK_DEBUG").is_ok() {
        eprintln!(
            "[debug] fetch_pages {full} pages={} threads={threads}",
            pages.len()
        );
    }

    std::thread::scope(|scope| {
        for worker in 0..threads {
            let cursor = &cursor;
            let out = &out;
            let failure = &failure;
            let etags = etags;
            let gh = gh;
            let full = full;
            let pages = pages;
            scope.spawn(move || loop {
                if failure.lock().map(|f| f.is_some()).unwrap_or(true) {
                    break;
                }
                let i = cursor.load(AtomicOrdering::Relaxed);
                if i >= pages.len() {
                    break;
                }
                cursor.fetch_add(1, AtomicOrdering::Relaxed);
                let page = pages[i];
                if std::env::var("GOLDENFORK_DEBUG").is_ok() {
                    eprintln!(
                        "[debug] worker {worker} {:?} page {page}",
                        std::thread::current().id()
                    );
                }
                let url = forks_url(full, page);
                let etag = if conditional {
                    etags.lock().unwrap().get(&url).cloned()
                } else {
                    None
                };
                match gh.forks_page(full, page, etag.as_deref()) {
                    Ok(Fetched::NotModified) => {
                        out.lock().unwrap().push(PageData {
                            page,
                            items: Vec::new(),
                            last_page: None,
                            not_modified: true,
                        });
                    }
                    Ok(Fetched::Fresh(items, meta)) => {
                        if let Some(tag) = meta.etag {
                            etags.lock().unwrap().insert(url, tag);
                        }
                        out.lock().unwrap().push(PageData {
                            page,
                            items,
                            last_page: meta.last_page,
                            not_modified: false,
                        });
                    }
                    Err(e) => {
                        if gh.is_rate_limited() {
                            break; // partial results are better than nothing
                        }
                        *failure.lock().unwrap() = Some(e);
                        break;
                    }
                }
            });
        }
    });

    if let Some(e) = failure.into_inner().unwrap() {
        return Err(e);
    }
    let mut data = out.into_inner().unwrap();
    data.sort_by_key(|p| p.page);
    Ok(data)
}

/// Refresh the cheap fields, but keep the cached ahead/behind unless the fork
/// has actually been pushed to since we measured it.
fn merge_node(mut old: ForkNode, incoming: ForkNode) -> ForkNode {
    let same_push = old.pushed_at == incoming.pushed_at;
    if !same_push {
        old.ahead = None;
        old.behind = None;
        old.enriched_at = None;
        old.enriched_pushed_at = None;
        old.sync_status = None;
        old.note = None;
    }
    old.full_name = incoming.full_name;
    old.owner = incoming.owner;
    old.name = incoming.name;
    old.html_url = incoming.html_url;
    old.description = incoming.description;
    old.stars = incoming.stars;
    old.children = incoming.children;
    old.open_issues = incoming.open_issues;
    old.created_at = incoming.created_at;
    old.pushed_at = incoming.pushed_at;
    old.updated_at = incoming.updated_at;
    old.language = incoming.language;
    old.license = incoming.license;
    old.archived = incoming.archived;
    old.default_branch = incoming.default_branch;
    old.depth = old.depth.min(incoming.depth);
    old.parent = incoming.parent.or(old.parent);
    old
}

/// The fork listing can already contain forks-of-forks, so the listing depth is
/// only a lower bound. Walk the parent chain to get the real hop count from the
/// upstream repo; it feeds the score's depth bonus.
fn recompute_depths(nodes: &mut BTreeMap<String, ForkNode>, upstream: &str) {
    let names: Vec<String> = nodes.keys().cloned().collect();
    for name in names {
        let mut depth = 1u32;
        let mut cursor = nodes.get(&name).and_then(|n| n.parent.clone());
        let mut hops = 0;
        while let Some(parent) = cursor {
            if parent == upstream || hops > 20 {
                break;
            }
            depth += 1;
            hops += 1;
            cursor = nodes.get(&parent).and_then(|n| n.parent.clone());
        }
        if let Some(node) = nodes.get_mut(&name) {
            node.depth = depth;
        }
    }
}

// ---------------------------------------------------------------------------
// Phase 2: priority queue of repos that need ahead/behind
// ---------------------------------------------------------------------------
struct Pending {
    key: f64,
    name: String,
}

impl PartialEq for Pending {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.name == other.name
    }
}
impl Eq for Pending {}
impl PartialOrd for Pending {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Pending {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key
            .partial_cmp(&other.key)
            .unwrap_or(Ordering::Equal)
            .then_with(|| self.name.cmp(&other.name))
    }
}

struct EnrichStats {
    planned: usize,
    cache_hits: usize,
    enriched_now: usize,
    failed: usize,
}

struct Outcome {
    name: String,
    ahead: Option<u64>,
    behind: Option<u64>,
    status: Option<String>,
    note: Option<String>,
}

fn enrich(
    gh: &Github,
    nodes: &mut BTreeMap<String, ForkNode>,
    opts: &RunOptions,
    upstream: &str,
    base_branch: &str,
    progress: &ProgressHandle,
) -> Result<EnrichStats> {
    let now = Utc::now();
    let mut heap: BinaryHeap<Pending> = BinaryHeap::new();

    for node in nodes.values() {
        let key = match opts.rank {
            Rank::Score => score::priority(node, now),
            Rank::Stars => node.stars as f64,
            Rank::Newest => node.pushed_at.map(|d| d.timestamp() as f64).unwrap_or(0.0),
        };
        heap.push(Pending {
            key,
            name: node.full_name.clone(),
        });
    }

    // The budget selects a *set* of repos worth enriching, not a per-run spend.
    // Once the top N are done, later runs cost zero compare calls instead of
    // slowly enriching N more each time.
    let target_count = opts.budget.count(heap.len());
    let mut target = Vec::with_capacity(target_count);
    while target.len() < target_count {
        match heap.pop() {
            Some(p) => target.push(p.name),
            None => break,
        }
    }

    let cache_hits = nodes.values().filter(|n| n.is_fresh()).count();
    let plan: Vec<String> = target
        .into_iter()
        .filter(|name| nodes.get(name).map(|n| !n.is_fresh()).unwrap_or(false))
        .collect();

    progress.update(|p| {
        p.planned = plan.len() as u64;
        p.cache_hits = cache_hits as u64;
        p.message = if cache_hits > 0 {
            format!(
                "{} need enrichment, {} reused from cache",
                plan.len(),
                cache_hits
            )
        } else {
            format!("{} need enrichment", plan.len())
        };
    });

    if plan.is_empty() {
        return Ok(EnrichStats {
            planned: 0,
            cache_hits,
            enriched_now: 0,
            failed: 0,
        });
    }

    let queue: Vec<ForkNode> = plan
        .iter()
        .filter_map(|name| nodes.get(name).cloned())
        .collect();

    let workers = opts.concurrency.clamp(1, 16);
    let (job_tx, job_rx) = unbounded::<Option<ForkNode>>();
    let (res_tx, res_rx) = unbounded::<Outcome>();
    let mut failed = 0usize;
    let mut enriched_now = 0usize;

    thread::scope(|scope| {
        for _ in 0..workers {
            let job_rx = job_rx.clone();
            let res_tx = res_tx.clone();
            scope.spawn(move || {
                while let Ok(Some(node)) = job_rx.recv() {
                    if gh.is_rate_limited() {
                        continue;
                    }
                    let outcome = compare_node(gh, upstream, base_branch, &node);
                    if res_tx.send(outcome).is_err() {
                        break;
                    }
                    progress.update(|p| p.enriched += 1);
                }
            });
        }
        drop(res_tx);

        for node in queue {
            let _ = job_tx.send(Some(node));
        }
        for _ in 0..workers {
            let _ = job_tx.send(None);
        }
        drop(job_tx);

        while let Ok(outcome) = res_rx.recv() {
            enriched_now += 1;
            match nodes.get_mut(&outcome.name) {
                Some(node) => {
                    node.enriched_at = Some(Utc::now());
                    if let (Some(ahead), Some(behind)) = (outcome.ahead, outcome.behind) {
                        node.ahead = Some(ahead);
                        node.behind = Some(behind);
                        node.sync_status = outcome.status;
                        node.enriched_pushed_at = node.pushed_at;
                        node.note = outcome.note;
                    } else {
                        // Leave ahead unset so the next run retries it.
                        failed += 1;
                        node.note = outcome.note;
                    }
                }
                None => failed += 1,
            }
        }
    });

    Ok(EnrichStats {
        planned: plan.len(),
        cache_hits,
        enriched_now,
        failed,
    })
}

fn compare_node(gh: &Github, upstream: &str, base_branch: &str, node: &ForkNode) -> Outcome {
    if gh.is_rate_limited() {
        return Outcome {
            name: node.full_name.clone(),
            ahead: None,
            behind: None,
            status: None,
            note: None,
        };
    }
    let head = if node.default_branch.is_empty() {
        base_branch
    } else {
        node.default_branch.as_str()
    };
    match gh.compare(upstream, base_branch, &node.owner, head) {
        Ok(cmp) => Outcome {
            name: node.full_name.clone(),
            ahead: Some(cmp.ahead_by),
            behind: Some(cmp.behind_by),
            status: cmp.status,
            note: None,
        },
        Err(e) => {
            let status = e.downcast_ref::<ApiError>().map(|a| a.status);
            match status {
                Some(404) | Some(422) => Outcome {
                    name: node.full_name.clone(),
                    ahead: Some(0),
                    behind: Some(0),
                    status: None,
                    note: Some(format!(
                        "GitHub could not compare {} (HTTP {})",
                        head,
                        status.unwrap()
                    )),
                },
                _ => Outcome {
                    name: node.full_name.clone(),
                    ahead: None,
                    behind: None,
                    status: None,
                    note: Some(format!("compare failed: {e}")),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_semantics() {
        assert_eq!(Budget::parse("0").unwrap(), Budget::None);
        assert_eq!(Budget::parse("none").unwrap(), Budget::None);
        assert_eq!(Budget::parse("all").unwrap(), Budget::All);
        assert_eq!(Budget::parse("42").unwrap(), Budget::Limit(42));
        assert!(Budget::parse("plenty").is_err());

        assert_eq!(Budget::None.count(10), 0);
        assert_eq!(Budget::All.count(10), 10);
        assert_eq!(Budget::Limit(5).count(10), 5);
        assert_eq!(Budget::Limit(50).count(10), 10);
    }

    #[test]
    fn page_cap_bounds_pagination() {
        assert_eq!(page_cap(1), 1);
        assert_eq!(page_cap(100), 1);
        assert_eq!(page_cap(150), 2);
        assert_eq!(page_cap(20_000), 200);
    }
}
