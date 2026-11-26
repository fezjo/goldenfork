mod cache;
mod crawl;
mod github;
mod model;
mod query;
mod render;
mod score;
mod tui;
mod web;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Parser;
use crossbeam_channel::unbounded;

use crate::crawl::{Budget, ProgressHandle, Rank, RunOptions};
use crate::github::Github;
use crate::model::Report;
use crate::query::Target;

#[derive(Parser, Debug)]
#[command(
    name = "goldenfork",
    version,
    about = "Find the interesting forks of a GitHub repo",
    long_about = "Crawl a GitHub fork network, measure how far each fork has diverged, \
                  rank them by an interest score, and show the result as a table, \
                  a sortable HTML report, a TUI, or a live local web page."
)]
struct Cli {
    /// Repo to crawl: owner/repo, "owner repo", or any GitHub URL
    #[arg(value_name = "TARGET", num_args = 0..=2)]
    target: Vec<String>,

    /// How many levels to descend: 2 with a token, 1 without
    #[arg(long, value_name = "N")]
    depth: Option<u32>,

    /// Repos to enrich with ahead/behind: N, 0 (none), or "all"
    #[arg(long, value_name = "N|all")]
    budget: Option<String>,

    /// Parallel GitHub requests
    #[arg(long, default_value_t = 8)]
    concurrency: usize,

    /// Cap discovery and pagination at this many repos
    #[arg(long, default_value_t = 20000)]
    max_repos: usize,

    /// Ignore the cache; refetch and re-enrich everything
    #[arg(long)]
    refresh: bool,

    /// Which forks get the ahead/behind budget: score, stars, newest
    #[arg(long, default_value = "score")]
    rank: String,

    /// Cache directory [default: $XDG_CACHE_HOME/goldenfork]
    #[arg(long, value_name = "DIR")]
    cache_dir: Option<PathBuf>,

    /// GitHub token [default: GITHUB_TOKEN, GH_TOKEN, or `gh auth token`]
    #[arg(long)]
    token: Option<String>,

    /// Owner used for bare repo names [default: the `gh` login]
    #[arg(long)]
    owner: Option<String>,

    /// Write a self-contained HTML report
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,

    /// Also write the raw report JSON
    #[arg(long, value_name = "FILE")]
    json: Option<PathBuf>,

    /// stdout format: table, csv, json, none
    #[arg(long, default_value = "table", value_parser = ["table", "csv", "json", "none"])]
    format: String,

    /// Browse the result in the terminal
    #[arg(long)]
    tui: bool,

    /// Serve the live crawl page on 127.0.0.1
    #[arg(long)]
    serve: bool,

    /// Port for --serve
    #[arg(long, default_value_t = 8787)]
    port: u16,

    /// Open the HTML report when done (implies --out report.html)
    #[arg(long)]
    open: bool,

    /// Render the cache only: no network, no token, no API calls
    #[arg(long)]
    cached: bool,

    /// List the repos in the cache and exit
    #[arg(long = "list-cache")]
    list_cache: bool,

    /// Log every skipped repo and HTTP hiccup
    #[arg(short, long)]
    verbose: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unauthenticated_defaults_are_cheap() {
        let (depth, budget) = resolve_settings(false, None, None).unwrap();
        assert_eq!(depth, 1);
        assert_eq!(budget, Budget::None);
    }

    #[test]
    fn authenticated_defaults_are_full() {
        let (depth, budget) = resolve_settings(true, None, None).unwrap();
        assert_eq!(depth, 2);
        assert_eq!(budget, Budget::Limit(300));
    }

    #[test]
    fn explicit_flags_win() {
        let (depth, budget) = resolve_settings(false, Some(3), Some("all")).unwrap();
        assert_eq!(depth, 3);
        assert_eq!(budget, Budget::All);
        let (_, budget) = resolve_settings(true, None, Some("0")).unwrap();
        assert_eq!(budget, Budget::None);
        assert!(resolve_settings(true, None, Some("nope")).is_err());
    }
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("goldenfork: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    let cache_dir = match &cli.cache_dir {
        Some(dir) => dir.clone(),
        None => {
            let dir = cache::default_cache_dir();
            cache::migrate_legacy(&dir);
            dir
        }
    };

    if cli.list_cache {
        return print_cache_list(&cache_dir);
    }
    if cli.cached && cli.serve {
        bail!("use either --cached or --serve, not both");
    }

    let rank = Rank::parse(&cli.rank)?;
    let out = cli.out.clone().or_else(|| {
        if cli.open {
            Some(PathBuf::from("report.html"))
        } else {
            None
        }
    });

    let token = resolve_token(cli.token.clone());
    let (depth, budget) = resolve_settings(token.is_some(), cli.depth, cli.budget.as_deref())?;

    // Serve needs no target: the page has its own search box.
    if cli.serve {
        let port = cli.port;
        let cfg = web::ServeConfig {
            port,
            cache_dir,
            token,
            concurrency: cli.concurrency,
            depth,
            budget,
            max_repos: cli.max_repos,
            rank,
            default_owner: cli.owner.clone().or_else(gh_login),
            verbose: cli.verbose,
            open: cli.open,
        };
        return web::serve(cfg);
    }

    if cli.target.is_empty() {
        bail!("give me a repo, e.g. `goldenfork sharkdp/fd` (or try --serve)");
    }
    let raw_target = cli.target.join(" ");

    // Offline path: only touches the cache directory.
    if cli.cached {
        let target = query::parse(&raw_target, cli.owner.as_deref())?;
        let opts = RunOptions {
            owner: target.owner.clone(),
            repo: target.repo.clone(),
            depth: cli.depth.unwrap_or(1).max(1),
            budget: Budget::None,
            concurrency: 1,
            max_repos: 0,
            refresh: false,
            rank,
            cache_dir,
            verbose: cli.verbose,
        };
        let report = crawl::from_cache(&opts)?;
        if cli.tui {
            let (tx, rx) = unbounded();
            let _ = tx.send(Ok(report));
            return tui::run(target.full_name(), ProgressHandle::new(), rx);
        }
        return emit(&cli, &report, out.as_deref());
    }

    let default_owner = cli.owner.clone().or_else(gh_login);
    let target = parse_target(&raw_target, default_owner.as_deref())?;

    if token.is_none() && !cli.verbose {
        eprintln!(
            "warning: no GitHub token; 60 calls/hour, depth {depth}{}",
            if matches!(budget, Budget::None) {
                ", ahead/behind off (pass --budget N to enable)"
            } else {
                ""
            }
        );
    }

    let opts = RunOptions {
        owner: target.owner.clone(),
        repo: target.repo.clone(),
        depth,
        budget,
        concurrency: cli.concurrency,
        max_repos: cli.max_repos,
        refresh: cli.refresh,
        rank,
        cache_dir,
        verbose: cli.verbose,
    };

    if cli.tui {
        return run_tui(&target, opts, token);
    }

    let progress = ProgressHandle::new();
    let spinner = if std::io::stderr().is_terminal() && !cli.verbose {
        Some(spawn_spinner(progress.clone()))
    } else {
        None
    };

    let gh = Github::new(token.as_deref(), cli.concurrency, cli.verbose)?;
    let result = crawl::run(&opts, &gh, &progress);

    if let Some((stop, handle)) = spinner {
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
    }

    emit(&cli, &result?, out.as_deref())
}

fn emit(cli: &Cli, report: &Report, out: Option<&std::path::Path>) -> Result<()> {
    if let Some(warning) = &report.meta.warning {
        eprintln!("warning: {warning}");
    }
    if let Some(path) = out {
        render::write_html(report, path, false)?;
        eprintln!("wrote {}", path.display());
    }
    if let Some(path) = &cli.json {
        let json = serde_json::to_string_pretty(report)?;
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir).ok();
            }
        }
        std::fs::write(path, json).with_context(|| format!("writing {}", path.display()))?;
        eprintln!("wrote {}", path.display());
    }

    match cli.format.as_str() {
        "table" => render::print_table(report, std::io::stdout().is_terminal())?,
        "csv" => print!("{}", render::csv(report)),
        "json" => println!("{}", serde_json::to_string_pretty(report)?),
        _ => {}
    }

    if cli.open {
        if let Some(path) = out {
            open_path(path);
        }
    }
    Ok(())
}

fn print_cache_list(dir: &std::path::Path) -> Result<()> {
    use crate::cache::Cache;

    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => {
            println!("no cache at {} yet", dir.display());
            return Ok(());
        }
    };

    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let cache = Cache::load(&path);
        if cache.nodes.is_empty() {
            continue;
        }
        let name = if cache.target.is_empty() {
            path.file_stem()
                .and_then(|n| n.to_str())
                .unwrap_or("?")
                .replace("__", "/")
        } else {
            cache.target.clone()
        };
        let enriched = cache.nodes.values().filter(|n| n.is_enriched()).count();
        let found = cache.fetched_at.map(|d| d.format("%Y-%m-%d %H:%M").to_string());
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        rows.push((name, cache.nodes.len(), enriched, found, size));
    }

    if rows.is_empty() {
        println!("no cached repos in {}", dir.display());
        return Ok(());
    }
    rows.sort_by(|a, b| b.3.cmp(&a.3));

    println!(
        "{:<42} {:>7} {:>9}  {:<16} {:>8}",
        "TARGET", "FORKS", "ENRICHED", "FETCHED", "SIZE"
    );
    for (name, forks, enriched, found, size) in rows {
        println!(
            "{:<42} {:>7} {:>9}  {:<16} {:>8}",
            name,
            forks,
            enriched,
            found.unwrap_or_else(|| "?".into()),
            human_size(size)
        );
    }
    println!();
    println!("view one with: goldenfork --cached <target> --out report.html");
    Ok(())
}

fn human_size(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    }
}

fn run_tui(target: &Target, opts: RunOptions, token: Option<String>) -> Result<()> {
    let progress = ProgressHandle::new();
    let crawl_progress = progress.clone();
    let (tx, rx) = unbounded();
    let name = target.full_name();
    let gh = Github::new(token.as_deref(), opts.concurrency, opts.verbose)?;
    thread::spawn(move || {
        let result = crawl::run(&opts, &gh, &crawl_progress);
        let _ = tx.send(result);
    });
    tui::run(name, progress, rx)
}

/// Unauthenticated GitHub allows 60 calls/hour, so the defaults are the cheap
/// ones: direct forks only, no per-fork compare calls. Explicit flags win.
fn resolve_settings(
    authenticated: bool,
    depth: Option<u32>,
    budget: Option<&str>,
) -> Result<(u32, Budget)> {
    let depth = depth.unwrap_or(if authenticated { 2 } else { 1 }).max(1);
    let budget = match budget {
        Some(value) => Budget::parse(value)?,
        None if authenticated => Budget::Limit(300),
        None => Budget::None,
    };
    Ok((depth, budget))
}

fn parse_target(raw: &str, owner: Option<&str>) -> Result<Target> {
    match query::parse(raw, owner) {
        Ok(target) => Ok(target),
        Err(first) => {
            if owner.is_none() {
                if let Some(login) = gh_login() {
                    if let Ok(target) = query::parse(raw, Some(&login)) {
                        return Ok(target);
                    }
                }
            }
            Err(first)
        }
    }
}

fn resolve_token(explicit: Option<String>) -> Option<String> {
    if let Some(t) = explicit {
        if !t.trim().is_empty() {
            return Some(t.trim().to_string());
        }
    }
    for var in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(value) = std::env::var(var) {
            if !value.trim().is_empty() {
                return Some(value.trim().to_string());
            }
        }
    }
    let output = std::process::Command::new("gh")
        .args(["auth", "token"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!token.is_empty()).then_some(token)
}

fn gh_login() -> Option<String> {
    static LOGIN: OnceLock<Option<String>> = OnceLock::new();
    LOGIN
        .get_or_init(|| {
            let output = std::process::Command::new("gh")
                .args(["api", "user", "--jq", ".login"])
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let login = String::from_utf8_lossy(&output.stdout).trim().to_string();
            (!login.is_empty()).then_some(login)
        })
        .clone()
}

fn spawn_spinner(progress: ProgressHandle) -> (std::sync::Arc<AtomicBool>, thread::JoinHandle<()>) {
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&stop);
    let handle = thread::spawn(move || {
        let mut last = String::new();
        while !flag.load(Ordering::Relaxed) {
            let line = progress_line(&progress.snapshot());
            if line != last {
                eprint!("\r\x1b[2K{line}");
                last = line;
            }
            thread::sleep(Duration::from_millis(120));
        }
        eprintln!("\r\x1b[2K{}", progress_line(&progress.snapshot()));
    });
    (stop, handle)
}

fn progress_line(p: &crawl::Progress) -> String {
    match p.phase.as_str() {
        "upstream" => "reading upstream repo…".into(),
        "listing" => format!("listing forks · {} found", p.discovered),
        "enriching" => format!(
            "enriching {}/{} · {} forks · {} reused · {} cached calls",
            p.enriched, p.planned, p.discovered, p.cache_hits, p.api_calls
        ),
        "done" => p.message.clone(),
        other if other.is_empty() => "working…".into(),
        other => other.to_string(),
    }
}

fn open_path(path: &std::path::Path) {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    open_url(&target.to_string_lossy());
}

pub(crate) fn open_url(url: &str) {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}
