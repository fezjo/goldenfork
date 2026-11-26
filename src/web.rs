use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::Serialize;
use tiny_http::{Header, Method, Request, Response, Server};

use crate::crawl::{self, Budget, ProgressHandle, Rank, RunOptions};
use crate::github::Github;
use crate::model::Report;
use crate::query;
use crate::render;

pub struct ServeConfig {
    pub port: u16,
    pub cache_dir: PathBuf,
    pub token: Option<String>,
    pub concurrency: usize,
    pub depth: u32,
    pub budget: Budget,
    pub max_repos: usize,
    pub rank: Rank,
    pub default_owner: Option<String>,
    pub verbose: bool,
    pub open: bool,
}

struct Job {
    state: &'static str, // running | done | error
    progress: ProgressHandle,
    report: Option<Report>,
    error: Option<String>,
}

type Jobs = Arc<Mutex<HashMap<String, Arc<Mutex<Job>>>>>;

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn serve(cfg: ServeConfig) -> Result<()> {
    let server = Server::http(("127.0.0.1", cfg.port))
        .map_err(|e| anyhow::anyhow!("cannot listen on 127.0.0.1:{}: {e}", cfg.port))?;
    let url = format!("http://127.0.0.1:{}", cfg.port);
    println!("goldenfork live at {url}");
    if cfg.open {
        crate::open_url(&url);
    }
    if cfg.token.is_none() {
        eprintln!(
            "warning: no GitHub token; 60 calls/hour, depth {}{}",
            cfg.depth,
            if cfg.budget == Budget::None {
                ", ahead/behind off"
            } else {
                ""
            }
        );
    }

    let cfg = Arc::new(cfg);
    let jobs: Jobs = Arc::new(Mutex::new(HashMap::new()));

    for request in server.incoming_requests() {
        let cfg = Arc::clone(&cfg);
        let jobs = Arc::clone(&jobs);
        thread::spawn(move || {
            if let Err(e) = handle(request, &cfg, &jobs) {
                eprintln!("request failed: {e:#}");
            }
        });
    }
    Ok(())
}

fn handle(request: Request, cfg: &ServeConfig, jobs: &Jobs) -> Result<()> {
    let url = request.url().to_string();
    let (path, query) = match url.split_once('?') {
        Some((p, q)) => (p, q),
        None => (url.as_str(), ""),
    };

    match (request.method(), path) {
        (&Method::Get, "/") => respond(request, 200, "text/html; charset=utf-8", render::html(None, true)),
        (&Method::Get, "/favicon.ico") => respond(request, 204, "text/plain", String::new()),
        (&Method::Get, "/api/crawl") => {
            let q = match param(query, "q") {
                Some(q) if !q.trim().is_empty() => q,
                _ => return respond(request, 400, "text/plain", "missing q".into()),
            };
            start_job(request, cfg, jobs, &q)
        }
        (&Method::Get, "/api/status") => {
            let Some(id) = param(query, "id") else {
                return respond(request, 400, "text/plain", "missing id".into());
            };
            let Some(job) = jobs.lock().unwrap().get(&id).cloned() else {
                return respond(request, 404, "text/plain", "unknown job".into());
            };
            let job = job.lock().unwrap();
            let body = serde_json::to_string(&Status {
                state: job.state,
                error: job.error.clone(),
                progress: job.progress.snapshot(),
            })?;
            respond(request, 200, "application/json", body)
        }
        (&Method::Get, "/api/data") => {
            let Some(id) = param(query, "id") else {
                return respond(request, 400, "text/plain", "missing id".into());
            };
            let Some(job) = jobs.lock().unwrap().get(&id).cloned() else {
                return respond(request, 404, "text/plain", "unknown job".into());
            };
            let job = job.lock().unwrap();
            match &job.report {
                Some(report) => respond(request, 200, "application/json", serde_json::to_string(report)?),
                None => respond(request, 409, "text/plain", "job not finished".into()),
            }
        }
        _ => respond(request, 404, "text/plain", "not found".into()),
    }
}

#[derive(Serialize)]
struct Status {
    state: &'static str,
    error: Option<String>,
    progress: crate::crawl::Progress,
}

fn start_job(request: Request, cfg: &ServeConfig, jobs: &Jobs, q: &str) -> Result<()> {
    // `param` already percent-decoded the query exactly once.
    let q = q.to_string();
    let id = format!(
        "{:x}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );

    let progress = ProgressHandle::new();
    let job = Arc::new(Mutex::new(Job {
        state: "running",
        progress: progress.clone(),
        report: None,
        error: None,
    }));
    jobs.lock().unwrap().insert(id.clone(), Arc::clone(&job));
    prune(jobs);

    let cfg2 = ServeConfig {
        port: cfg.port,
        cache_dir: cfg.cache_dir.clone(),
        token: cfg.token.clone(),
        concurrency: cfg.concurrency,
        depth: cfg.depth,
        budget: cfg.budget,
        max_repos: cfg.max_repos,
        rank: cfg.rank,
        default_owner: cfg.default_owner.clone(),
        verbose: cfg.verbose,
        open: cfg.open,
    };
    thread::spawn(move || {
        let result = run_job(&cfg2, &q, &progress);
        let mut job = job.lock().unwrap();
        match result {
            Ok(report) => {
                job.report = Some(report);
                job.state = "done";
            }
            Err(e) => {
                job.error = Some(format!("{e:#}"));
                job.state = "error";
            }
        }
    });

    respond(
        request,
        200,
        "application/json",
        format!("{{\"id\":\"{id}\"}}"),
    )
}

fn run_job(cfg: &ServeConfig, q: &str, progress: &ProgressHandle) -> Result<Report> {
    let target = query::parse(q, cfg.default_owner.as_deref())
        .with_context(|| format!("unrecognised repo {q:?}"))?;
    let gh = Github::new(cfg.token.as_deref(), cfg.concurrency, cfg.verbose)?;
    let opts = RunOptions {
        owner: target.owner,
        repo: target.repo,
        depth: cfg.depth,
        budget: cfg.budget,
        concurrency: cfg.concurrency,
        max_repos: cfg.max_repos,
        refresh: false,
        rank: cfg.rank,
        cache_dir: cfg.cache_dir.clone(),
        verbose: cfg.verbose,
    };
    crawl::run(&opts, &gh, progress)
}

fn prune(jobs: &Jobs) {
    let mut map = jobs.lock().unwrap();
    if map.len() <= 24 {
        return;
    }
    let finished: Vec<String> = map
        .iter()
        .filter(|(_, j)| j.lock().map(|g| g.state != "running").unwrap_or(false))
        .map(|(id, _)| id.clone())
        .collect();
    for id in finished.into_iter().take(map.len().saturating_sub(12)) {
        map.remove(&id);
    }
}

fn param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == key {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn respond(request: Request, status: u16, mime: &str, body: String) -> Result<()> {
    let header = Header::from_bytes("Content-Type", mime).expect("static header");
    request
        .respond(Response::from_string(body).with_status_code(status).with_header(header))
        .context("writing response")?;
    Ok(())
}
