use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{Receiver, TryRecvError};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Clear, Paragraph, Row as TRow, Table, TableState, Wrap};
use ratatui::Frame;

use crate::crawl::{Progress, ProgressHandle};
use crate::model::{ForkNode, Report, Row};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Score,
    Ahead,
    Stars,
    Children,
    Behind,
    Pushed,
    Forked,
    Divergence,
    Name,
}

impl SortKey {
    fn label(self) -> &'static str {
        match self {
            SortKey::Score => "score",
            SortKey::Ahead => "ahead",
            SortKey::Stars => "stars",
            SortKey::Children => "forks",
            SortKey::Behind => "behind",
            SortKey::Pushed => "pushed",
            SortKey::Forked => "forked",
            SortKey::Divergence => "diverged",
            SortKey::Name => "name",
        }
    }

    fn next(self) -> Self {
        match self {
            SortKey::Score => SortKey::Ahead,
            SortKey::Ahead => SortKey::Stars,
            SortKey::Stars => SortKey::Children,
            SortKey::Children => SortKey::Pushed,
            SortKey::Pushed => SortKey::Forked,
            SortKey::Forked => SortKey::Divergence,
            SortKey::Divergence => SortKey::Behind,
            SortKey::Behind => SortKey::Name,
            SortKey::Name => SortKey::Score,
        }
    }
}

struct Col {
    key: SortKey,
    title: &'static str,
    width: Constraint,
}

fn columns(wide: bool) -> Vec<Col> {
    let mut cols = vec![
        Col {
            key: SortKey::Name,
            title: "fork",
            width: Constraint::Min(24),
        },
        Col {
            key: SortKey::Score,
            title: "score",
            width: Constraint::Length(7),
        },
        Col {
            key: SortKey::Ahead,
            title: "ahead",
            width: Constraint::Length(7),
        },
        Col {
            key: SortKey::Behind,
            title: "behind",
            width: Constraint::Length(7),
        },
        Col {
            key: SortKey::Stars,
            title: "★",
            width: Constraint::Length(7),
        },
        Col {
            key: SortKey::Children,
            title: "forks",
            width: Constraint::Length(7),
        },
        Col {
            key: SortKey::Pushed,
            title: "last push",
            width: Constraint::Length(12),
        },
    ];
    if wide {
        cols.push(Col {
            key: SortKey::Forked,
            title: "forked",
            width: Constraint::Length(12),
        });
        cols.push(Col {
            key: SortKey::Divergence,
            title: "diverged",
            width: Constraint::Length(9),
        });
        cols.push(Col {
            key: SortKey::Name,
            title: "lang",
            width: Constraint::Length(14),
        });
        cols.push(Col {
            key: SortKey::Name,
            title: "depth",
            width: Constraint::Length(6),
        });
    }
    cols
}

struct App {
    target: String,
    report: Option<Report>,
    progress: ProgressHandle,
    started: Instant,
    state: TableState,
    sort: SortKey,
    desc: bool,
    filter: String,
    editing: bool,
    wide: bool,
    help: bool,
    status: String,
    summary: String,
    rows: Vec<Row>,
}

impl App {
    fn new(target: String, progress: ProgressHandle) -> Self {
        Self {
            target,
            report: None,
            progress,
            started: Instant::now(),
            state: TableState::default(),
            sort: SortKey::Score,
            desc: true,
            filter: String::new(),
            editing: false,
            wide: false,
            help: false,
            status: "crawling…".into(),
            summary: String::new(),
            rows: Vec::new(),
        }
    }

    fn set_report(&mut self, report: Report) {
        let stats = format!(
            "{} forks · {} enriched · {} API calls · {:.1}s",
            report.meta.listed,
            report.meta.enriched,
            report.meta.api_calls,
            report.meta.duration_ms as f64 / 1000.0
        );
        self.summary = match &report.meta.warning {
            Some(warning) => format!("⚠ {warning}  ·  {stats}"),
            None => stats,
        };
        self.status = self.summary.clone();
        self.target = report.target.clone();
        self.report = Some(report);
        self.rebuild();
    }

    fn rebuild(&mut self) {
        let Some(report) = &self.report else {
            self.rows.clear();
            self.state.select(None);
            return;
        };
        let q = self.filter.to_lowercase();
        let mut rows: Vec<Row> = report
            .rows
            .iter()
            .filter(|r| {
                if q.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {}",
                    r.node.full_name,
                    r.node.description.as_deref().unwrap_or(""),
                    r.node.language.as_deref().unwrap_or("")
                )
                .to_lowercase();
                hay.contains(&q)
            })
            .cloned()
            .collect();

        rows.sort_by(|a, b| {
            let ord = compare(a, b, self.sort);
            if self.desc {
                ord.reverse()
            } else {
                ord
            }
            .then_with(|| a.node.full_name.cmp(&b.node.full_name))
        });

        let selected = self.state.selected().unwrap_or(0);
        self.rows = rows;
        if !self.rows.is_empty() {
            self.state
                .select(Some(selected.min(self.rows.len().saturating_sub(1))));
        } else {
            self.state.select(None);
        }
    }

    fn selected_row(&self) -> Option<&Row> {
        self.state.selected().and_then(|i| self.rows.get(i))
    }

    fn move_by(&mut self, delta: i64) {
        if self.rows.is_empty() {
            return;
        }
        let current = self.state.selected().unwrap_or(0) as i64;
        let max = self.rows.len() as i64 - 1;
        let next = (current + delta).clamp(0, max) as usize;
        self.state.select(Some(next));
    }

    fn open_selected(&mut self, compare: bool) {
        let Some(row) = self.selected_row() else {
            return;
        };
        let url = if compare {
            match &self.report {
                Some(report) => compare_url(report, &row.node),
                None => row.node.html_url.clone(),
            }
        } else {
            row.node.html_url.clone()
        };
        let program = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let _ = std::process::Command::new(program)
            .arg(&url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        self.status = format!("opened {url}");
    }

    fn export(&mut self) {
        let Some(report) = &self.report else { return };
        let name = format!("goldenfork-{}-{}.json", report.owner, report.repo);
        match serde_json::to_string_pretty(report) {
            Ok(json) => match std::fs::write(&name, json) {
                Ok(()) => self.status = format!("wrote {name}"),
                Err(e) => self.status = format!("export failed: {e}"),
            },
            Err(e) => self.status = format!("export failed: {e}"),
        }
    }
}

fn compare(a: &Row, b: &Row, key: SortKey) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let num = |x: Option<f64>, y: Option<f64>| -> Ordering {
        match (x, y) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        }
    };
    let n = &a.node;
    let m = &b.node;
    match key {
        SortKey::Score => num(Some(a.score), Some(b.score)),
        SortKey::Ahead => num(n.ahead.map(|v| v as f64), m.ahead.map(|v| v as f64)),
        SortKey::Behind => num(n.behind.map(|v| v as f64), m.behind.map(|v| v as f64)),
        SortKey::Stars => num(Some(n.stars as f64), Some(m.stars as f64)),
        SortKey::Children => num(Some(n.children as f64), Some(m.children as f64)),
        SortKey::Pushed => num(
            n.pushed_at.map(|d| d.timestamp() as f64),
            m.pushed_at.map(|d| d.timestamp() as f64),
        ),
        SortKey::Forked => num(
            n.created_at.map(|d| d.timestamp() as f64),
            m.created_at.map(|d| d.timestamp() as f64),
        ),
        SortKey::Divergence => num(a.divergence, b.divergence),
        SortKey::Name => n.full_name.cmp(&m.full_name),
    }
}

pub fn run(target: String, progress: ProgressHandle, rx: Receiver<Result<Report>>) -> Result<()> {
    let mut app = App::new(target, progress);

    // Kitty keyboard protocol: without it most terminals send a plain Enter for
    // shift+enter, so the two are indistinguishable. `O` always works.
    let enhanced = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    if enhanced {
        use crossterm::event::{KeyboardEnhancementFlags, PushKeyboardEnhancementFlags};
        let _ = crossterm::execute!(
            std::io::stdout(),
            PushKeyboardEnhancementFlags(
                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                    | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
            )
        );
    }

    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, rx);
    ratatui::restore();

    if enhanced {
        use crossterm::event::PopKeyboardEnhancementFlags;
        let _ = crossterm::execute!(std::io::stdout(), PopKeyboardEnhancementFlags);
    }
    result
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    rx: Receiver<Result<Report>>,
) -> Result<()> {
    loop {
        match rx.try_recv() {
            Ok(Ok(report)) => app.set_report(report),
            Ok(Err(e)) => app.status = format!("crawl failed: {e:#}"),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {}
        }

        terminal.draw(|frame| draw(frame, app))?;

        if event::poll(Duration::from_millis(120))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if app.editing {
                    match key.code {
                        KeyCode::Enter => {
                            app.editing = false;
                            app.status = app.summary.clone();
                            app.rebuild();
                        }
                        KeyCode::Esc => {
                            app.editing = false;
                            app.filter.clear();
                            app.status = app.summary.clone();
                            app.rebuild();
                        }
                        KeyCode::Backspace => {
                            app.filter.pop();
                            app.rebuild();
                        }
                        KeyCode::Char(c) => {
                            app.filter.push(c);
                            app.rebuild();
                        }
                        _ => {}
                    }
                    continue;
                }
                if app.help {
                    app.help = false;
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') => return Ok(()),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(())
                    }
                    KeyCode::Char('?') => app.help = true,
                    KeyCode::Char('/') => {
                        app.editing = true;
                        app.status = "filter: type and press enter".into();
                    }
                    KeyCode::Char('s') => {
                        app.sort = app.sort.next();
                        app.desc = true;
                        app.rebuild();
                    }
                    KeyCode::Char('r') => {
                        app.desc = !app.desc;
                        app.rebuild();
                    }
                    KeyCode::Char('w') => {
                        app.wide = !app.wide;
                    }
                    KeyCode::Char('e') => app.export(),
                    KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                        app.open_selected(true)
                    }
                    KeyCode::Char('O') => app.open_selected(true),
                    KeyCode::Char('o') | KeyCode::Enter => app.open_selected(false),
                    KeyCode::Down | KeyCode::Char('j') => app.move_by(1),
                    KeyCode::Up | KeyCode::Char('k') => app.move_by(-1),
                    KeyCode::PageDown => app.move_by(15),
                    KeyCode::PageUp => app.move_by(-15),
                    KeyCode::Home | KeyCode::Char('g') => {
                        if !app.rows.is_empty() {
                            app.state.select(Some(0));
                        }
                    }
                    KeyCode::End | KeyCode::Char('G') => {
                        if !app.rows.is_empty() {
                            app.state.select(Some(app.rows.len() - 1));
                        }
                    }
                    KeyCode::Esc => {
                        app.filter.clear();
                        app.status = app.summary.clone();
                        app.rebuild();
                    }
                    _ => {}
                }
            }
        }
    }
}

fn draw(frame: &mut Frame, app: &mut App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(frame.area());

    draw_header(frame, app, chunks[0]);
    draw_table(frame, app, chunks[1]);
    draw_footer(frame, app, chunks[2]);

    if app.help {
        draw_help(frame);
    }
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let progress = app.progress.snapshot();
    let title = Line::from(vec![
        Span::styled("goldenfork  ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(app.target.clone(), Style::default().fg(Color::Cyan)),
        Span::styled(
            format!("   {}", app.status),
            Style::default().fg(Color::DarkGray),
        ),
    ]);

    let sub = if app.report.is_some() {
        Line::from(vec![
            Span::styled("sort ", Style::default().fg(Color::DarkGray)),
            Span::styled(app.sort.label(), Style::default().fg(Color::Yellow)),
            Span::styled(
                if app.desc { " ↓  " } else { " ↑  " },
                Style::default().fg(Color::Yellow),
            ),
            Span::styled("filter ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                if app.filter.is_empty() {
                    "—".to_string()
                } else {
                    app.filter.clone()
                },
                Style::default().fg(Color::White),
            ),
            Span::styled(
                format!("  {} shown", app.rows.len()),
                Style::default().fg(Color::DarkGray),
            ),
        ])
    } else {
        Line::from(Span::styled(
            progress_line(&progress, app.started),
            Style::default().fg(Color::Yellow),
        ))
    };

    let block = Block::default()
        .borders(ratatui::widgets::Borders::BOTTOM)
        .border_style(Style::default().fg(Color::DarkGray));
    frame.render_widget(Paragraph::new(vec![title, sub]).block(block), area);
}

fn progress_line(p: &Progress, started: Instant) -> String {
    let elapsed = started.elapsed().as_secs_f64();
    match p.phase.as_str() {
        "upstream" => "reading upstream repo…".into(),
        "listing" => format!("listing forks · {} found · {elapsed:.0}s", p.discovered),
        "enriching" => format!(
            "enriching {}/{} · {} forks · {} cached · {elapsed:.0}s",
            p.enriched, p.planned, p.discovered, p.cache_hits
        ),
        "done" => p.message.clone(),
        other => format!("{other} · {elapsed:.0}s"),
    }
}

fn draw_table(frame: &mut Frame, app: &mut App, area: Rect) {
    let cols = columns(app.wide);
    let header_cells = cols.iter().map(|c| {
        let active = app.sort == c.key;
        let mut style = Style::default().fg(Color::DarkGray);
        if active {
            style = style.fg(Color::Yellow).add_modifier(Modifier::BOLD);
        }
        let arrow = if active {
            if app.desc {
                " ↓"
            } else {
                " ↑"
            }
        } else {
            ""
        };
        Cell::from(format!("{}{}", c.title, arrow)).style(style)
    });
    let header = TRow::new(header_cells);

    let rows: Vec<TRow> = app
        .rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let cells = cols
                .iter()
                .enumerate()
                .map(|(ci, c)| cell_for(r, c, i, ci))
                .collect::<Vec<_>>();
            TRow::new(cells)
        })
        .collect();

    let widths: Vec<Constraint> = cols.iter().map(|c| c.width).collect();
    let table = Table::new(rows, widths)
        .header(header)
        .column_spacing(1)
        .row_highlight_style(
            Style::default()
                .bg(Color::Indexed(236))
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("› ");

    frame.render_stateful_widget(table, area, &mut app.state);
}

fn cell_for(row: &Row, col: &Col, index: usize, col_index: usize) -> Cell<'static> {
    let n = &row.node;
    let dim = Style::default().fg(Color::DarkGray);
    let fmt = |v: Option<u64>| v.map(|x| x.to_string()).unwrap_or_else(|| "·".into());
    let (text, style) = match (col_index, col.key) {
        (0, _) => {
            let depth = if n.depth >= 2 {
                format!("d{} ", n.depth)
            } else {
                String::new()
            };
            (
                format!("{depth}{}", n.full_name),
                if n.archived {
                    Style::default().fg(Color::DarkGray)
                } else {
                    Style::default()
                },
            )
        }
        (1, _) => (format!("{:.1}", row.score), Style::default()),
        (2, _) => {
            let s = fmt(n.ahead);
            let style = match n.ahead {
                Some(0) => dim,
                Some(_) => Style::default().fg(Color::Green),
                None => dim,
            };
            (s, style)
        }
        (3, _) => (fmt(n.behind), dim),
        (4, _) => (n.stars.to_string(), Style::default().fg(Color::Yellow)),
        (5, _) => (n.children.to_string(), Style::default()),
        (6, _) => (
            n.pushed_at
                .map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_else(|| "·".into()),
            dim,
        ),
        (7, _) => (
            n.created_at
                .map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_else(|| "·".into()),
            dim,
        ),
        (8, _) => (
            row.divergence
                .map(|v| format!("{:.0}%", v * 100.0))
                .unwrap_or_else(|| "·".into()),
            dim,
        ),
        (9, _) => (
            n.language.clone().unwrap_or_else(|| "·".into()),
            Style::default().fg(Color::Cyan),
        ),
        (10, _) => (format!("d{}", n.depth), dim),
        _ => (String::new(), Style::default()),
    };
    let _ = (index, n);
    Cell::from(text).style(style)
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let hint = if app.editing {
        Line::from(vec![
            Span::styled("filter › ", Style::default().fg(Color::Yellow)),
            Span::raw(app.filter.clone()),
            Span::styled("█", Style::default().fg(Color::Yellow)),
            Span::styled("   enter apply · esc clear", Style::default().fg(Color::DarkGray)),
        ])
    } else {
        Line::from(Span::styled(
            "s sort · r reverse · / filter · w wide · enter open · O compare · e export · ? help · q quit",
            Style::default().fg(Color::DarkGray),
        ))
    };
    frame.render_widget(Paragraph::new(hint), area);
}

fn draw_help(frame: &mut Frame) {
    let area = centered(frame.area(), 58, 60);
    frame.render_widget(Clear, area);
    let text = vec![
        Line::from(Span::styled(
            "goldenfork",
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from("↑↓ / j k     move           enter / o   open fork"),
        Line::from("pgup/pgdn    jump           O / S-enter open compare"),
        Line::from("                             e           export JSON"),
        Line::from("s            next sort key  r           reverse sort"),
        Line::from("/            filter         esc         clear filter"),
        Line::from("w            wide columns   ?           close help"),
        Line::from("q            quit"),
        Line::from(""),
        Line::from(Span::styled(
            "The auto sort is a score: ahead commits weigh most, then stars, child forks and recency; archived and sync-only copies sink.",
            Style::default().fg(Color::DarkGray),
        )),
    ];
    let block = Block::default()
        .title(" help ")
        .borders(ratatui::widgets::Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));
    frame.render_widget(
        Paragraph::new(text)
            .block(block)
            .wrap(Wrap { trim: false })
            .style(Style::default().bg(Color::Reset)),
        area,
    );
}

fn centered(area: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

fn compare_url(report: &Report, node: &ForkNode) -> String {
    let base = if report.meta.base_branch.is_empty() {
        "main"
    } else {
        report.meta.base_branch.as_str()
    };
    let head = if node.default_branch.is_empty() {
        base
    } else {
        node.default_branch.as_str()
    };
    format!(
        "https://github.com/{}/compare/{}...{}:{}",
        report.target,
        crate::github::enc_ref(base),
        crate::github::enc_ref(&node.owner),
        crate::github::enc_ref(head)
    )
}

// Unused here but handy for the CLI/JSON path.
#[allow(dead_code)]
fn node_label(node: &ForkNode) -> String {
    node.full_name.clone()
}
