use chrono::{DateTime, Utc};

use crate::model::{ForkNode, ScoreConfig};

pub const HALF_LIFE_DAYS: f64 = 90.0;
pub const W_AHEAD: f64 = 4.0;
pub const W_STARS: f64 = 3.0;
pub const W_CHILDREN: f64 = 2.0;
pub const W_RECENCY: f64 = 2.0;
pub const W_DESCRIPTION: f64 = 0.5;
pub const W_LICENSE: f64 = 0.3;
pub const W_BEHIND: f64 = 0.5;
pub const P_ARCHIVED: f64 = 3.0;
pub const P_SYNC_COPY: f64 = 2.0;

pub fn config() -> ScoreConfig {
    ScoreConfig {
        half_life_days: HALF_LIFE_DAYS,
        w_ahead: W_AHEAD,
        w_stars: W_STARS,
        w_children: W_CHILDREN,
        w_recency: W_RECENCY,
        w_description: W_DESCRIPTION,
        w_license: W_LICENSE,
        w_behind: W_BEHIND,
        p_archived: P_ARCHIVED,
        p_sync_copy: P_SYNC_COPY,
    }
}

pub fn days_since(now: DateTime<Utc>, then: Option<DateTime<Utc>>) -> f64 {
    match then {
        Some(t) => ((now - t).num_seconds() as f64 / 86_400.0).max(0.0),
        None => f64::INFINITY,
    }
}

/// Exponential decay with a 90 day half-life: 1.0 today, 0.5 after 90 days.
pub fn recency(now: DateTime<Utc>, then: Option<DateTime<Utc>>) -> f64 {
    let d = days_since(now, then);
    if d.is_finite() {
        0.5f64.powf(d / HALF_LIFE_DAYS)
    } else {
        0.0
    }
}

fn has_description(node: &ForkNode) -> bool {
    node.description
        .as_deref()
        .map(|d| !d.trim().is_empty())
        .unwrap_or(false)
}

/// The "is this fork interesting" score, also used for the default table sort.
pub fn score(node: &ForkNode, now: DateTime<Utc>) -> f64 {
    let ahead = node.ahead.unwrap_or(0) as f64;
    let behind = node.behind.unwrap_or(0) as f64;
    let mut s = W_AHEAD * (1.0 + ahead).ln()
        + W_STARS * (1.0 + node.stars as f64).ln()
        + W_CHILDREN * (1.0 + node.children as f64).ln()
        + W_RECENCY * recency(now, node.pushed_at);
    if has_description(node) {
        s += W_DESCRIPTION;
    }
    if node.license.is_some() {
        s += W_LICENSE;
    }
    s -= W_BEHIND * (1.0 + behind).ln();
    if node.archived {
        s -= P_ARCHIVED;
    }
    if node.is_sync_copy() {
        s -= P_SYNC_COPY;
    }
    s
}

/// Priority used to decide who gets the expensive ahead/behind call *before*
/// ahead is known. Same shape, minus the terms that need enrichment.
pub fn priority(node: &ForkNode, now: DateTime<Utc>) -> f64 {
    let mut s = W_STARS * (1.0 + node.stars as f64).ln()
        + W_CHILDREN * (1.0 + node.children as f64).ln()
        + W_RECENCY * recency(now, node.pushed_at);
    if has_description(node) {
        s += W_DESCRIPTION;
    }
    if node.license.is_some() {
        s += W_LICENSE;
    }
    // It was actually worked on, not just clicked into existence.
    if let (Some(pushed), Some(created)) = (node.pushed_at, node.created_at) {
        if (pushed - created).num_hours() >= 24 {
            s += 1.5;
        }
    }
    // Deep forks are rarer and usually more deliberate.
    if node.depth >= 2 {
        s += 0.5;
    }
    if node.archived {
        s -= 5.0;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(days_ago: i64) -> Option<DateTime<Utc>> {
        Some(Utc::now() - chrono::Duration::days(days_ago))
    }

    #[test]
    fn recency_halves_at_half_life() {
        let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let then = Some(now - chrono::Duration::days(90));
        assert!((recency(now, then) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn ahead_beats_stars() {
        let mut a = ForkNode {
            ahead: Some(500),
            behind: Some(0),
            ..Default::default()
        };
        let mut b = ForkNode {
            ahead: Some(0),
            behind: Some(0),
            stars: 500,
            ..Default::default()
        };
        a.pushed_at = at(1);
        b.pushed_at = at(1);
        let now = Utc::now();
        assert!(score(&a, now) > score(&b, now));
    }

    #[test]
    fn sync_copy_sinks() {
        let now = Utc::now();
        let mut copy = ForkNode {
            ahead: Some(0),
            behind: Some(10),
            pushed_at: at(1),
            ..Default::default()
        };
        let mut live = ForkNode {
            ahead: Some(1),
            behind: Some(10),
            pushed_at: at(1),
            ..Default::default()
        };
        copy.stars = 1;
        live.stars = 1;
        assert!(score(&live, now) > score(&copy, now));
    }
}
