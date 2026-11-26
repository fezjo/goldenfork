use anyhow::Result;
use serde::Serialize;

use crate::model::{Report, Row, ScoreConfig};
use crate::score;

const TEMPLATE: &str = include_str!("../assets/report.html");
const CSS: &str = include_str!("../assets/style.css");
const JS: &str = include_str!("../assets/app.js");

#[derive(Serialize)]
struct Boot<'a> {
    mode: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<&'a Report>,
    score: ScoreConfig,
}

/// Render the report (or the empty live-search shell) as one self-contained
/// HTML file. Everything is inlined so it opens from file:// with no network.
pub fn html(report: Option<&Report>, live: bool) -> String {
    let boot = Boot {
        mode: if live { "live" } else { "static" },
        data: report,
        score: score::config(),
    };
    // Escaping every `<` keeps a fork description from closing the script tag.
    let json = serde_json::to_string(&boot)
        .unwrap_or_else(|_| "{}".into())
        .replace('<', "\\u003c");
    let title = match report {
        Some(r) => format!("Forks of {} — goldenfork", r.target),
        None => "goldenfork — find the interesting forks".to_string(),
    };
    TEMPLATE
        .replace("__TITLE__", &html_escape(&title))
        .replace("__CSS__", CSS)
        .replace("__JS__", JS)
        .replace("__BOOT__", &json)
}

pub fn write_html(report: &Report, path: &std::path::Path, live: bool) -> Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    std::fs::write(path, html(Some(report), live))?;
    Ok(())
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

// ---------------------------------------------------------------------------
// Terminal table
// ---------------------------------------------------------------------------

pub fn print_table(report: &Report, color: bool) -> Result<()> {
    let (bold, dim, green, reset) = if color {
        ("\x1b[1m", "\x1b[2m", "\x1b[32m", "\x1b[0m")
    } else {
        ("", "", "", "")
    };

    let m = &report.meta;
    let mut head = format!("{bold}{}{reset}", report.target);
    if report.stars > 0 {
        head.push_str(&format!("{dim}  ★ {}{reset}", report.stars));
    }
    if report.forks_total > 0 {
        head.push_str(&format!("{dim}  ⑂ {}{reset}", report.forks_total));
    }
    println!("{head}");
    println!(
        "{dim}{} forks · {} enriched{} · {} API calls · {:.1}s · base {}{reset}",
        m.listed,
        m.enriched,
        if m.cache_hits > 0 {
            format!(" ({} from cache)", m.cache_hits)
        } else {
            String::new()
        },
        m.api_calls,
        m.duration_ms as f64 / 1000.0,
        m.base_branch
    );
    println!();

    let headers = [
        "#", "SCORE", "FORK", "STARS", "FORKS", "AHEAD", "BEHIND", "FORKED", "PUSHED", "LANG",
    ];
    let mut body: Vec<Vec<String>> = Vec::with_capacity(report.rows.len());
    for (i, row) in report.rows.iter().enumerate() {
        body.push(vec![
            (i + 1).to_string(),
            format!("{:.1}", row.score),
            truncate(&row.node.full_name, 48),
            row.node.stars.to_string(),
            row.node.children.to_string(),
            row.node.ahead.map(|v| v.to_string()).unwrap_or_else(|| "·".into()),
            row.node.behind.map(|v| v.to_string()).unwrap_or_else(|| "·".into()),
            date(&row.node.created_at),
            date(&row.node.pushed_at),
            row.node.language.clone().unwrap_or_else(|| "·".into()),
        ]);
    }

    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in &body {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }

    let numeric = [true, true, false, true, true, true, true, false, false, false];
    let print_row = |cells: &[String], head: bool| {
        let mut line = String::new();
        for (i, cell) in cells.iter().enumerate() {
            let pad = widths[i].saturating_sub(cell.chars().count());
            if i > 0 {
                line.push_str("  ");
            }
            if numeric[i] && !head {
                line.push_str(&" ".repeat(pad));
                line.push_str(cell);
            } else {
                line.push_str(cell);
                line.push_str(&" ".repeat(pad));
            }
        }
        line
    };

    let head_cells: Vec<String> = headers.iter().map(|h| h.to_string()).collect();
    println!("{bold}{}{reset}", print_row(&head_cells, true));
    println!("{dim}{}{reset}", "─".repeat(widths.iter().sum::<usize>() + 2 * 9));

    for (row, cells) in report.rows.iter().zip(body.iter()) {
        let line = print_row(cells, false);
        if color {
            // Colored numbers without disturbing the alignment: rewrite the
            // numeric cells in place using the same padding.
            println!("{}", colorize_row(row, cells, &widths, green, dim, reset));
        } else {
            println!("{line}");
        }
    }
    Ok(())
}

fn colorize_row(
    row: &Row,
    cells: &[String],
    widths: &[usize],
    green: &str,
    dim: &str,
    reset: &str,
) -> String {
    // Rebuild with ANSI codes only around the values, keeping padding intact.
    let mut out = String::new();
    for (i, cell) in cells.iter().enumerate() {
        if i > 0 {
            out.push_str("  ");
        }
        let pad = widths[i].saturating_sub(cell.chars().count());
        let (pre, post) = if i == 5 && row.node.ahead == Some(0) {
            (dim, reset)
        } else if i == 5 && row.node.ahead.is_some() {
            (green, reset)
        } else if i == 6 && row.node.behind == Some(0) {
            (dim, reset)
        } else {
            ("", "")
        };
        if i == 2 {
            let url = &row.node.html_url;
            out.push_str(&format!(
                "\x1b]8;;{url}\x1b\\{cell}{}\x1b]8;;\x1b\\",
                " ".repeat(pad)
            ));
        } else if matches!(i, 0 | 3 | 4 | 5 | 6) {
            out.push_str(&" ".repeat(pad));
            out.push_str(pre);
            out.push_str(cell);
            out.push_str(post);
        } else {
            out.push_str(pre);
            out.push_str(cell);
            out.push_str(post);
            out.push_str(&" ".repeat(pad));
        }
    }
    out
}

fn date(value: &Option<chrono::DateTime<chrono::Utc>>) -> String {
    value
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "·".into())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn csv(report: &Report) -> String {
    let mut out = String::new();
    out.push_str("full_name,html_url,parent,depth,score,stars,children,ahead,behind,divergence,forked_at,last_push,updated_at,language,license,open_issues,archived,note\n");
    for row in &report.rows {
        let n = &row.node;
        let fields = vec![
            n.full_name.clone(),
            n.html_url.clone(),
            n.parent.clone().unwrap_or_default(),
            n.depth.to_string(),
            format!("{:.3}", row.score),
            n.stars.to_string(),
            n.children.to_string(),
            n.ahead.map(|v| v.to_string()).unwrap_or_default(),
            n.behind.map(|v| v.to_string()).unwrap_or_default(),
            row.divergence.map(|v| format!("{:.3}", v)).unwrap_or_default(),
            n.created_at.map(|d| d.to_rfc3339()).unwrap_or_default(),
            n.pushed_at.map(|d| d.to_rfc3339()).unwrap_or_default(),
            n.updated_at.map(|d| d.to_rfc3339()).unwrap_or_default(),
            n.language.clone().unwrap_or_default(),
            n.license.clone().unwrap_or_default(),
            n.open_issues.to_string(),
            n.archived.to_string(),
            n.note.clone().unwrap_or_default(),
        ];
        out.push_str(&fields.iter().map(|f| csv_cell(f)).collect::<Vec<_>>().join(","));
        out.push('\n');
    }
    out
}

fn csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}
