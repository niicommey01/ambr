use ambr::{db, live};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    prelude::*,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, Tabs, Wrap},
};
use std::io;
use std::time::{Duration, Instant};

// Networking-style palette: dark base, cyan (in/rx), green (out/tx), amber (total)
mod theme {
    use ratatui::style::Color;
    pub const BG: Color = Color::Rgb(0x0d, 0x11, 0x17);
    pub const BORDER: Color = Color::Rgb(0x30, 0x4d, 0x6d);
    pub const BORDER_FOCUS: Color = Color::Rgb(0x00, 0xbf, 0xd8);
    pub const TITLE: Color = Color::Rgb(0x00, 0xbf, 0xd8);
    pub const RX: Color = Color::Rgb(0x00, 0xbf, 0xd8); // download / in
    pub const TX: Color = Color::Rgb(0x00, 0xe6, 0x76); // upload / out
    pub const TOTAL: Color = Color::Rgb(0xff, 0xb7, 0x2b); // amber
    pub const HEADER: Color = Color::Rgb(0xe6, 0xed, 0xf3);
    pub const ROW_ALT: Color = Color::Rgb(0x16, 0x1b, 0x22);
    pub const HINT: Color = Color::Rgb(0x8b, 0x94, 0x9f);
}

pub struct App {
    pub tab: usize,
    pub hourly: Vec<db::PeriodRow>,
    pub daily: Vec<db::PeriodRow>,
    pub weekly: Vec<db::PeriodRow>,
    pub monthly: Vec<db::PeriodRow>,
    // Live tab: totals since this ambr session started.
    pub live_session: (f64, f64, f64),
    pub live_by_interface: Vec<db::LiveInterfaceRow>,
    // Process History tab: per-process totals for the selected window.
    pub process_history: Vec<db::ProcessPeriodRow>,
    pub process_range: usize,
}

const PROCESS_RANGES: [(&str, &str); 5] = [
    ("1h", "-1 hours"),
    ("24h", "-24 hours"),
    ("7d", "-7 days"),
    ("30d", "-30 days"),
    ("90d", "-90 days"),
];

impl App {
    pub fn new() -> Self {
        Self {
            tab: 0,
            hourly: Vec::new(),
            daily: Vec::new(),
            weekly: Vec::new(),
            monthly: Vec::new(),
            live_session: (0.0, 0.0, 0.0),
            live_by_interface: Vec::new(),
            process_history: Vec::new(),
            process_range: 0,
        }
    }

    pub fn refresh_history(&mut self, pool: &sqlx::SqlitePool, rt: &tokio::runtime::Handle) {
        let p = pool.clone();
        if let Ok(v) = rt.block_on(async move { db::usage_by_hour(&p, 24).await }) {
            self.hourly = v;
        }
        let p = pool.clone();
        if let Ok(v) = rt.block_on(async move { db::usage_by_day(&p, 31).await }) {
            self.daily = v;
        }
        let p = pool.clone();
        if let Ok(v) = rt.block_on(async move { db::usage_by_week(&p, 12).await }) {
            self.weekly = v;
        }
        let p = pool.clone();
        if let Ok(v) = rt.block_on(async move { db::usage_by_month(&p, 12).await }) {
            self.monthly = v;
        }
    }

    pub fn refresh_live(&mut self, live_state: &live::SharedLiveSnapshot) {
        if let Ok(snapshot) = live_state.lock() {
            self.live_session = snapshot.session_total;
            self.live_by_interface = snapshot
                .by_interface
                .iter()
                .map(|s| db::LiveInterfaceRow {
                    interface: s.interface.clone(),
                    rx_mib: s.rx_mib_total,
                    tx_mib: s.tx_mib_total,
                    total_mib: s.total_mib_total,
                })
                .collect();
        }
    }

    pub fn refresh_process_history(
        &mut self,
        pool: &sqlx::SqlitePool,
        rt: &tokio::runtime::Handle,
    ) {
        let since = PROCESS_RANGES[self.process_range].1;
        let p = pool.clone();
        if let Ok(v) = rt.block_on(async move { db::process_usage_since(&p, since).await }) {
            self.process_history = v;
        }
    }
}

pub fn run_tui(
    pool: &sqlx::SqlitePool,
    rt: tokio::runtime::Handle,
    live_state: live::SharedLiveSnapshot,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    enable_raw_mode()?;
    let mut terminal = Terminal::new(ratatui::backend::CrosstermBackend::new(stdout))?;

    const LIVE_TAB_REFRESH: Duration = Duration::from_millis(200); // real-time when on Live tab
    const LIVE_BACKGROUND_REFRESH: Duration = Duration::from_secs(1); // when on other tabs

    let mut app = App::new();
    app.refresh_history(pool, &rt);
    app.refresh_live(&live_state);
    app.refresh_process_history(pool, &rt);
    let mut last_live_refresh = Instant::now();

    loop {
        terminal.draw(|f| ui(f, &app))?;

        // Live section (including by-interface): every 200ms on Live tab, every 1s otherwise
        let live_interval = if app.tab == 0 {
            LIVE_TAB_REFRESH
        } else {
            LIVE_BACKGROUND_REFRESH
        };
        if last_live_refresh.elapsed() >= live_interval {
            app.refresh_live(&live_state);
            last_live_refresh = Instant::now();
        }

        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => break,

                    // Next/previous tab
                    KeyCode::Right | KeyCode::Tab => {
                        app.tab = (app.tab + 1) % 7;
                        match app.tab {
                            0 => app.refresh_live(&live_state),
                            1..=4 => app.refresh_history(pool, &rt),
                            5 => app.refresh_process_history(pool, &rt),
                            6 => {}
                            _ => {}
                        }
                    }
                    KeyCode::Left => {
                        app.tab = app.tab.checked_sub(1).unwrap_or(6);
                        match app.tab {
                            0 => app.refresh_live(&live_state),
                            1..=4 => app.refresh_history(pool, &rt),
                            5 => app.refresh_process_history(pool, &rt),
                            6 => {}
                            _ => {}
                        }
                    }

                    // Direct tab hotkeys
                    KeyCode::Char('l') | KeyCode::Char('L') => {
                        app.tab = 0; // Live
                        app.refresh_live(&live_state);
                    }
                    KeyCode::Char('h') | KeyCode::Char('H') => {
                        app.tab = 1; // Hourly
                        app.refresh_history(pool, &rt);
                    }
                    KeyCode::Char('d') | KeyCode::Char('D') => {
                        app.tab = 2; // Daily
                        app.refresh_history(pool, &rt);
                    }
                    KeyCode::Char('w') | KeyCode::Char('W') => {
                        app.tab = 3; // Weekly
                        app.refresh_history(pool, &rt);
                    }
                    KeyCode::Char('m') | KeyCode::Char('M') => {
                        app.tab = 4; // Monthly
                        app.refresh_history(pool, &rt);
                    }
                    KeyCode::Char('p') | KeyCode::Char('P') => {
                        app.tab = 5; // Process History
                        app.refresh_process_history(pool, &rt);
                    }
                    KeyCode::Char('?') => {
                        app.tab = 6; // Help
                    }

                    // Process History: cycle time range
                    KeyCode::Down if app.tab == 5 => {
                        app.process_range = (app.process_range + 1) % PROCESS_RANGES.len();
                        app.refresh_process_history(pool, &rt);
                    }
                    KeyCode::Up if app.tab == 5 => {
                        app.process_range =
                            (app.process_range + PROCESS_RANGES.len() - 1) % PROCESS_RANGES.len();
                        app.refresh_process_history(pool, &rt);
                    }
                    KeyCode::Down | KeyCode::Up => {}
                    _ => {}
                }
            }
        }
    }

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}

fn ui(frame: &mut Frame, app: &App) {
    // Full area background
    frame.render_widget(
        Paragraph::new("").style(Style::default().bg(theme::BG)),
        frame.area(),
    );

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(frame.area());

    let titles = [
        " Live (l) ",
        " Hourly (h) ",
        " Daily (d) ",
        " Weekly (w) ",
        " Monthly (m) ",
        " Process History (p) ",
        " Help (?) ",
    ];
    let tab_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::BORDER))
        .title(Span::styled(
            " ambr ",
            Style::default()
                .fg(theme::TITLE)
                .add_modifier(Modifier::BOLD),
        ));
    let tabs = Tabs::new(titles)
        .block(tab_block)
        .style(Style::default().fg(theme::HINT))
        .highlight_style(
            Style::default()
                .fg(theme::BORDER_FOCUS)
                .add_modifier(Modifier::BOLD),
        )
        .select(app.tab);
    frame.render_widget(tabs, chunks[0]);

    let inner = chunks[1];
    match app.tab {
        0 => render_live(frame, inner, app),
        1 => render_table(frame, inner, &app.hourly, " Hourly (MiB) "),
        2 => render_table(frame, inner, &app.daily, " Daily (MiB) "),
        3 => render_table(frame, inner, &app.weekly, " Weekly (MiB) "),
        4 => render_table(frame, inner, &app.monthly, " Monthly (MiB) "),
        5 => render_process_history(frame, inner, app),
        6 => render_help_tab(frame, inner),
        _ => {}
    }

    let hint = Paragraph::new(Line::from(Span::styled(
        " ← → Tab  │  l h d w m p ? Tabs  │  ↑↓ range  │  q / Esc Quit",
        Style::default().fg(theme::HINT),
    )));
    frame.render_widget(hint, chunks[2]);
}

fn render_live(frame: &mut Frame, area: Rect, app: &App) {
    let (rxs, txs, totals) = app.live_session;

    let lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled("Since start  ", Style::default().fg(theme::HINT)),
            Span::styled("↓ ", Style::default().fg(theme::RX)),
            Span::styled(format!("{:.2} MiB  ", rxs), Style::default().fg(theme::RX)),
            Span::styled("↑ ", Style::default().fg(theme::TX)),
            Span::styled(format!("{:.2} MiB  ", txs), Style::default().fg(theme::TX)),
            Span::styled("◆ ", Style::default().fg(theme::TOTAL)),
            Span::styled(
                format!("{:.2} MiB", totals),
                Style::default().fg(theme::TOTAL),
            ),
        ]),
        Line::from(""),
    ];

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::BORDER))
        .title(Span::styled(
            " Live traffic ",
            Style::default()
                .fg(theme::TITLE)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut y = inner.y;
    for line in &lines {
        frame.render_widget(
            Paragraph::new(line.clone()).style(Style::default().bg(theme::BG)),
            Rect {
                x: inner.x,
                y,
                width: inner.width,
                height: 1,
            },
        );
        y += 1;
    }

    let table_y = y;
    let table_height = (inner.y + inner.height).saturating_sub(table_y);
    let table_area = Rect {
        x: inner.x,
        y: table_y,
        width: inner.width,
        height: table_height,
    };
    if table_area.height >= 2 {
        let header_style = Style::default()
            .fg(theme::HEADER)
            .add_modifier(Modifier::BOLD);
        let header = Row::new(vec![
            Cell::from(Span::styled("Interface", header_style)),
            Cell::from(Span::styled(
                "↓ Rx (MiB)",
                Style::default().fg(theme::RX).add_modifier(Modifier::BOLD),
            )),
            Cell::from(Span::styled(
                "↑ Tx (MiB)",
                Style::default().fg(theme::TX).add_modifier(Modifier::BOLD),
            )),
            Cell::from(Span::styled(
                "Total (MiB)",
                Style::default()
                    .fg(theme::TOTAL)
                    .add_modifier(Modifier::BOLD),
            )),
        ]);
        let table_rows: Vec<Row> = app
            .live_by_interface
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let bg = if i % 2 == 1 {
                    theme::ROW_ALT
                } else {
                    theme::BG
                };
                Row::new(vec![
                    Cell::from(Span::styled(
                        r.interface.clone(),
                        Style::default().fg(theme::HEADER),
                    ))
                    .style(Style::default().bg(bg)),
                    Cell::from(format!("{:.2}", r.rx_mib))
                        .style(Style::default().fg(theme::RX).bg(bg)),
                    Cell::from(format!("{:.2}", r.tx_mib))
                        .style(Style::default().fg(theme::TX).bg(bg)),
                    Cell::from(format!("{:.2}", r.total_mib))
                        .style(Style::default().fg(theme::TOTAL).bg(bg)),
                ])
            })
            .collect();
        let widths = [
            Constraint::Length(20),
            Constraint::Length(12),
            Constraint::Length(12),
            Constraint::Length(12),
        ];
        let table_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::BORDER))
            .title(Span::styled(
                " By interface (since start) ",
                Style::default().fg(theme::TITLE),
            ));
        let table = Table::new(table_rows, widths)
            .header(header)
            .block(table_block);
        frame.render_widget(table, table_area);
    }
}

fn render_process_history(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::BORDER))
        .title(Span::styled(
            " Process History ",
            Style::default()
                .fg(theme::TITLE)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Time-range selector row.
    let mut y = inner.y;
    let range_spans: Vec<Span> = PROCESS_RANGES
        .iter()
        .enumerate()
        .flat_map(|(i, (label, _))| {
            let style = if i == app.process_range {
                Style::default()
                    .fg(theme::BORDER_FOCUS)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::HINT)
            };
            let mut spans = vec![Span::styled(format!(" {label} "), style)];
            if i + 1 < PROCESS_RANGES.len() {
                spans.push(Span::styled("│", Style::default().fg(theme::BORDER)));
            }
            spans
        })
        .collect();
    frame.render_widget(
        Paragraph::new(Line::from(range_spans)).style(Style::default().bg(theme::BG)),
        Rect {
            x: inner.x,
            y,
            width: inner.width,
            height: 1,
        },
    );
    y += 1;

    let table_area = Rect {
        x: inner.x,
        y,
        width: inner.width,
        height: (inner.y + inner.height).saturating_sub(y),
    };

    if app.process_history.is_empty() {
        let text = if cfg!(all(windows, not(feature = "npcap"))) {
            "This build of ambr does not track individual processes.\n\n\
             On Windows that needs Npcap and a build with the `npcap` feature."
        } else {
            "No per-process network data for this window yet.\n\n\
             ambr attributes traffic to processes by watching sockets and packets;\n\
             you may need to run it with sufficient permissions\n\
             (e.g. as root or with raw socket capabilities)."
        };
        frame.render_widget(
            Paragraph::new(text).style(Style::default().fg(theme::HINT).bg(theme::BG)),
            table_area,
        );
        return;
    }

    let header_style = Style::default()
        .fg(theme::HEADER)
        .add_modifier(Modifier::BOLD);
    let header = Row::new(vec![
        Cell::from(Span::styled("Process", header_style)),
        Cell::from(Span::styled(
            "↓ Rx (MiB)",
            Style::default().fg(theme::RX).add_modifier(Modifier::BOLD),
        )),
        Cell::from(Span::styled(
            "↑ Tx (MiB)",
            Style::default().fg(theme::TX).add_modifier(Modifier::BOLD),
        )),
        Cell::from(Span::styled(
            "Total (MiB)",
            Style::default()
                .fg(theme::TOTAL)
                .add_modifier(Modifier::BOLD),
        )),
    ]);

    let rows: Vec<Row> = app
        .process_history
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let bg = if i % 2 == 1 {
                theme::ROW_ALT
            } else {
                theme::BG
            };
            Row::new(vec![
                Cell::from(Span::styled(
                    p.name.clone(),
                    Style::default().fg(theme::HEADER),
                ))
                .style(Style::default().bg(bg)),
                Cell::from(format!("{:.2}", p.rx_mib)).style(Style::default().fg(theme::RX).bg(bg)),
                Cell::from(format!("{:.2}", p.tx_mib)).style(Style::default().fg(theme::TX).bg(bg)),
                Cell::from(format!("{:.2}", p.total_mib))
                    .style(Style::default().fg(theme::TOTAL).bg(bg)),
            ])
        })
        .collect();

    let widths = [
        Constraint::Length(24),
        Constraint::Length(12),
        Constraint::Length(12),
        Constraint::Length(12),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(Block::default());

    frame.render_widget(table, table_area);
}

fn render_help_tab(frame: &mut Frame, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::BORDER))
        .title(Span::styled(
            " Help ",
            Style::default()
                .fg(theme::TITLE)
                .add_modifier(Modifier::BOLD),
        ));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            "Navigation",
            Style::default()
                .fg(theme::HEADER)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  [Tab] / [←] / [→]         Cycle through tabs in order"),
        Line::from("  [l] [h] [d] [w] [m] [p]  Jump to Live / Hourly / Daily / Weekly / Monthly / Process History"),
        Line::from("  [?]                       Open this Help tab"),
        Line::from(""),
        Line::from(Span::styled(
            "Live data",
            Style::default()
                .fg(theme::HEADER)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  Live tab shows total MiB used since this ambr session started (by interface)."),
        Line::from("  Process History tab shows per-process totals over a selectable window (↑↓)."),
        Line::from(""),
        Line::from(Span::styled(
            "Quit",
            Style::default()
                .fg(theme::HEADER)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  [q] / [Esc]               Quit ambr"),
        Line::from(""),
    ];

    let paragraph = Paragraph::new(lines)
        .wrap(Wrap { trim: true })
        .style(Style::default().fg(theme::HINT).bg(theme::BG));

    frame.render_widget(paragraph, inner);
}

fn render_table(frame: &mut Frame, area: Rect, rows: &[db::PeriodRow], title: &str) {
    let header_style = Style::default()
        .fg(theme::HEADER)
        .add_modifier(Modifier::BOLD);
    let header = Row::new(vec![
        Cell::from(Span::styled("Period", header_style)),
        Cell::from(Span::styled(
            "↓ Rx (MiB)",
            Style::default().fg(theme::RX).add_modifier(Modifier::BOLD),
        )),
        Cell::from(Span::styled(
            "↑ Tx (MiB)",
            Style::default().fg(theme::TX).add_modifier(Modifier::BOLD),
        )),
        Cell::from(Span::styled(
            "Total (MiB)",
            Style::default()
                .fg(theme::TOTAL)
                .add_modifier(Modifier::BOLD),
        )),
    ]);
    let table_rows: Vec<Row> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let bg = if i % 2 == 1 {
                theme::ROW_ALT
            } else {
                theme::BG
            };
            Row::new(vec![
                Cell::from(Span::styled(
                    r.period.clone(),
                    Style::default().fg(theme::HEADER),
                ))
                .style(Style::default().bg(bg)),
                Cell::from(format!("{:.2}", r.rx_mib)).style(Style::default().fg(theme::RX).bg(bg)),
                Cell::from(format!("{:.2}", r.tx_mib)).style(Style::default().fg(theme::TX).bg(bg)),
                Cell::from(format!("{:.2}", r.total_mib))
                    .style(Style::default().fg(theme::TOTAL).bg(bg)),
            ])
        })
        .collect();
    let widths = [
        Constraint::Length(22),
        Constraint::Length(12),
        Constraint::Length(12),
        Constraint::Length(12),
    ];
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::BORDER))
        .title(Span::styled(
            title,
            Style::default()
                .fg(theme::TITLE)
                .add_modifier(Modifier::BOLD),
        ));
    let table = Table::new(table_rows, widths).header(header).block(block);
    frame.render_widget(table, area);
}
