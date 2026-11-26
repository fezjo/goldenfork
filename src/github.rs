use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::Utc;
use reqwest::blocking::Client as HttpClient;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, IF_NONE_MATCH};
use reqwest::StatusCode;
use serde::de::DeserializeOwned;

use crate::model::{RawCompare, RawRepo};

pub const API: &str = "https://api.github.com";

/// Never sit on a long rate-limit reset. Below this we retry inline (secondary
/// limits are usually seconds); above it we stop and let the caller render
/// whatever was already gathered.
const MAX_INLINE_WAIT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct RateLimited {
    pub wait: Duration,
}

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let secs = self.wait.as_secs();
        if secs >= 60 {
            write!(f, "GitHub rate limit hit; retry in ~{} min", secs.div_ceil(60))
        } else {
            write!(f, "GitHub rate limit hit; retry in ~{}s", secs.max(1))
        }
    }
}

impl std::error::Error for RateLimited {}

/// A GitHub API error, kept typed so callers can special-case 404/422 on
/// compare endpoints without string matching.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub url: String,
    pub body: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snippet: String = self.body.chars().take(200).collect();
        write!(f, "GitHub returned {} for {}: {}", self.status, self.url, snippet)
    }
}

impl std::error::Error for ApiError {}

pub struct ResponseMeta {
    pub etag: Option<String>,
    pub last_page: Option<u32>,
}

pub enum Fetched<T> {
    Fresh(T, ResponseMeta),
    NotModified,
}

pub struct Github {
    http: HttpClient,
    pub calls: AtomicU64,
    pub remaining: Mutex<Option<u64>>,
    pause_until: Mutex<Option<Instant>>,
    rate_limited_until: Mutex<Option<Instant>>,
    verbose: bool,
}

impl Github {
    pub fn new(token: Option<&str>, concurrency: usize, verbose: bool) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/vnd.github+json"));
        headers.insert(
            "X-GitHub-Api-Version",
            HeaderValue::from_static("2022-11-28"),
        );
        if let Some(token) = token {
            let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
                .context("token contains characters that cannot go in a header")?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        let http = HttpClient::builder()
            .user_agent(concat!("goldenfork/", env!("CARGO_PKG_VERSION")))
            .default_headers(headers)
            .timeout(Duration::from_secs(45))
            .connect_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(concurrency.max(4) * 2)
            .build()
            .context("building HTTP client")?;
        Ok(Self {
            http,
            calls: AtomicU64::new(0),
            remaining: Mutex::new(None),
            pause_until: Mutex::new(None),
            rate_limited_until: Mutex::new(None),
            verbose,
        })
    }

    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::Relaxed)
    }

    pub fn remaining(&self) -> Option<u64> {
        *self.remaining.lock().unwrap()
    }

    /// True once this process has decided to stop on a long rate-limit reset.
    pub fn is_rate_limited(&self) -> bool {
        self.rate_limited_until
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    /// Human-readable note for a partial report, or None if not limited.
    pub fn rate_limit_note(&self) -> Option<String> {
        let guard = self.rate_limited_until.lock().ok()?;
        let until = (*guard)?;
        Some(RateLimited {
            wait: until.saturating_duration_since(Instant::now()),
        }
        .to_string())
    }

    fn mark_rate_limited(&self, wait: Duration) {
        let until = Instant::now() + wait;
        let mut guard = self.rate_limited_until.lock().unwrap();
        if guard.map(|current| current < until).unwrap_or(true) {
            *guard = Some(until);
        }
    }

    fn stop_on_limit(&self) -> Result<()> {
        let guard = self.rate_limited_until.lock().unwrap();
        if let Some(until) = *guard {
            return Err(anyhow::Error::new(RateLimited {
                wait: until.saturating_duration_since(Instant::now()),
            }));
        }
        Ok(())
    }

    /// GET a JSON resource, optionally conditionally. Retries transient
    /// failures and politely waits out primary rate limits.
    pub fn get<T: DeserializeOwned>(&self, url: &str, etag: Option<&str>) -> Result<Fetched<T>> {
        let mut last_err = None;
        for attempt in 0..5u32 {
            self.stop_on_limit()?;
            self.throttle();
            let started = Instant::now();
            let mut req = self.http.get(url);
            if let Some(etag) = etag {
                req = req.header(IF_NONE_MATCH, etag);
            }
            let resp = match req.send() {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(anyhow::Error::new(e).context(format!("GET {url}")));
                    if attempt < 4 {
                        sleep_backoff(attempt);
                        continue;
                    }
                    break;
                }
            };
            let status = resp.status();
            if self.verbose {
                eprintln!(
                    "  [{:>6.2}s] {:>3} {:>5.2}s {}",
                    uptime(),
                    status.as_u16(),
                    started.elapsed().as_secs_f64(),
                    url
                );
            }
            self.note_limits(&resp);
            self.calls.fetch_add(1, Ordering::Relaxed);

            if status == StatusCode::NOT_MODIFIED {
                return Ok(Fetched::NotModified);
            }
            if status.is_success() {
                let meta = ResponseMeta {
                    etag: header_str(&resp, "etag"),
                    last_page: header_str(&resp, "link").and_then(|l| parse_last_page(&l)),
                };
                let text = resp.text().with_context(|| format!("reading body of {url}"))?;
                let value = serde_json::from_str(&text)
                    .with_context(|| format!("decoding JSON from {url}"))?;
                return Ok(Fetched::Fresh(value, meta));
            }

            if status == StatusCode::FORBIDDEN || status == StatusCode::TOO_MANY_REQUESTS {
                let wait = self.rate_limit_wait(&resp);
                let body = resp.text().unwrap_or_default();
                let says_rate_limit = body.to_ascii_lowercase().contains("rate limit");
                if wait.is_some() || says_rate_limit {
                    let wait = wait.unwrap_or(Duration::from_secs(5));
                    if wait > MAX_INLINE_WAIT {
                        // Don't sit out a 15-60 minute reset. Stop here; the
                        // caller reports what it already has.
                        self.mark_rate_limited(wait);
                        return Err(anyhow::Error::new(RateLimited { wait }));
                    }
                    if self.verbose {
                        eprintln!("rate limited; sleeping {}s", wait.as_secs());
                    }
                    self.pause(wait);
                    last_err = Some(anyhow::Error::new(ApiError {
                        status: status.as_u16(),
                        url: url.to_string(),
                        body,
                    }));
                    continue;
                }
                return Err(anyhow::Error::new(ApiError {
                    status: status.as_u16(),
                    url: url.to_string(),
                    body,
                }));
            }

            if status.is_server_error() && attempt < 4 {
                last_err = Some(anyhow::anyhow!("{status} from {url}"));
                sleep_backoff(attempt);
                continue;
            }

            let body = resp.text().unwrap_or_default();
            let err = ApiError {
                status: status.as_u16(),
                url: url.to_string(),
                body,
            };
            if attempt < 2 && status.as_u16() >= 500 {
                last_err = Some(anyhow::Error::new(err));
                sleep_backoff(attempt);
                continue;
            }
            return Err(anyhow::Error::new(err));
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("GET {url} failed")))
    }

    pub fn repo(&self, full_name: &str) -> Result<RawRepo> {
        let url = format!("{API}/repos/{full_name}");
        match self.get::<RawRepo>(&url, None)? {
            Fetched::Fresh(repo, _) => Ok(repo),
            Fetched::NotModified => unreachable!("no etag sent"),
        }
    }

    pub fn forks_page(
        &self,
        full_name: &str,
        page: u32,
        etag: Option<&str>,
    ) -> Result<Fetched<Vec<RawRepo>>> {
        self.get::<Vec<RawRepo>>(&forks_url(full_name, page), etag)
    }

    /// ahead/behind of `fork_owner:head` relative to `base` in the upstream repo.
    pub fn compare(
        &self,
        upstream: &str,
        base: &str,
        fork_owner: &str,
        head: &str,
    ) -> Result<RawCompare> {
        let url = format!(
            "{API}/repos/{upstream}/compare/{}...{}:{}",
            enc_ref(base),
            enc_ref(fork_owner),
            enc_ref(head)
        );
        match self.get::<RawCompare>(&url, None)? {
            Fetched::Fresh(c, _) => Ok(c),
            Fetched::NotModified => unreachable!("no etag sent"),
        }
    }
    fn note_limits(&self, resp: &reqwest::blocking::Response) {
        if let Some(remaining) = header_str(resp, "x-ratelimit-remaining")
            .and_then(|v| v.parse::<u64>().ok())
        {
            *self.remaining.lock().unwrap() = Some(remaining);
        }
    }

    fn rate_limit_wait(&self, resp: &reqwest::blocking::Response) -> Option<Duration> {
        let remaining = header_str(resp, "x-ratelimit-remaining").and_then(|v| v.parse::<u64>().ok());
        if remaining == Some(0) {
            if let Some(reset) = header_str(resp, "x-ratelimit-reset")
                .and_then(|v| v.parse::<i64>().ok())
            {
                let now = Utc::now().timestamp();
                // Report the real reset: the inline-wait cap decides whether we
                // sleep or stop, so clamping here would only lie in the notice.
                let secs = (reset - now).max(1) as u64;
                return Some(Duration::from_secs(secs));
            }
        }
        if let Some(retry) = header_str(resp, "retry-after").and_then(|v| v.parse::<u64>().ok()) {
            return Some(Duration::from_secs(retry.max(1)));
        }
        None
    }

    fn pause(&self, wait: Duration) {
        let until = Instant::now() + wait;
        let mut guard = self.pause_until.lock().unwrap();
        if guard.map(|current| current < until).unwrap_or(true) {
            *guard = Some(until);
        }
    }

    fn throttle(&self) {
        loop {
            let until = *self.pause_until.lock().unwrap();
            match until {
                Some(t) if t > Instant::now() => {
                    std::thread::sleep(t - Instant::now());
                }
                _ => return,
            }
        }
    }
}

fn uptime() -> f64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Pull `page=N` out of `<...?per_page=100&page=9>; rel="last"`. The
/// `per_page` parameter also contains "page=", so parse the query properly.
fn parse_last_page(link: &str) -> Option<u32> {
    for part in link.split(',') {
        if !part.contains("rel=\"last\"") {
            continue;
        }
        let url = part.split('<').nth(1)?.split('>').next()?;
        let query = url.split_once('?')?.1;
        for pair in query.split('&') {
            if let Some(value) = pair.strip_prefix("page=") {
                return value.parse().ok();
            }
        }
    }
    None
}

fn header_str(resp: &reqwest::blocking::Response, name: &str) -> Option<String> {    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

fn sleep_backoff(attempt: u32) {
    let base = 250u64 << attempt.min(4);
    let jitter = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0))
        % 250;
    std::thread::sleep(Duration::from_millis(base + jitter));
}

/// Owner logins never need encoding, but keep the helper obvious.
pub fn forks_url(full_name: &str, page: u32) -> String {
    format!("{API}/repos/{full_name}/forks?per_page=100&sort=newest&page={page}")
}

/// Percent-encode a git ref for use inside a path segment. Slashes in branch
/// names (`feat/thing`) must become %2F or the URL breaks.
pub fn enc_ref(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_rate_limit_fails_fast() {
        let gh = Github::new(None, 2, false).unwrap();
        assert!(!gh.is_rate_limited());
        gh.mark_rate_limited(Duration::from_secs(900));
        assert!(gh.is_rate_limited());
        let note = gh.rate_limit_note().unwrap();
        assert!(note.contains("min"), "{note}");
        match gh.get::<serde_json::Value>("https://api.github.com/rate_limit", None) {
            Err(e) => assert!(e.downcast_ref::<RateLimited>().is_some()),
            Ok(_) => panic!("should not hit the network once limited"),
        }
    }

    #[test]
    fn encodes_branch_slashes() {
        assert_eq!(enc_ref("main"), "main");
        assert_eq!(enc_ref("feat/x"), "feat%2Fx");
        assert_eq!(enc_ref("a b"), "a%20b");
    }

    #[test]
    fn parses_link_last_page() {
        let link = "<https://api.github.com/repositories/1/forks?per_page=100&sort=newest&page=2>; rel=\"next\", \
                    <https://api.github.com/repositories/1/forks?per_page=100&sort=newest&page=57>; rel=\"last\"";
        assert_eq!(parse_last_page(link), Some(57));
        assert_eq!(parse_last_page("<https://x?page=2>; rel=\"next\""), None);
        assert_eq!(parse_last_page(""), None);
    }
}
