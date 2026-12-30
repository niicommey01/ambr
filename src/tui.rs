use crate::source::Source;
use ambr::{db, live::LiveCounter};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::{
    prelude::*,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, Tabs, Wrap},
};
use std::io;
use std::time::Duration;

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

struct App {
    tab: usize,
    source: Source,
    /// Set when the last request for data failed.
    error: Option<String>,
    history: db::History,
    // Live tab: totals since this ambr session started.
    live: LiveCounter,
    // Process History tab: per-process totals for the selected window.
    process_history: Vec<db::ProcessRow>,
    process_range: usize,
}

const PROCESS_RANGES: [(&str, u32); 5] = [
    ("1h", 1),
    ("24h", 24),
    ("7d", 7 * 24),
    ("30d", 30 * 24),
    ("90d", 90 * 24),
];

const LIVE_TAB: usize = 0;
const PROCESS_TAB: usize = 5;
const HELP_TAB: usize = 6;
const TAB_COUNT: usize = 7;

impl App {
    fn show_tab(&mut self, tab: usize) {
        self.tab = tab;
        self.refresh();
    }

    /// Reload the data behind the current tab.
    fn refresh(&mut self) {
        let result = match self.tab {
            LIVE_TAB => {
                self.live.refresh();
                return;
            }
            PROCESS_TAB => self
                .source
                .processes(PROCESS_RANGES[self.process_range].1)
                .map(|rows| self.process_history = rows),
            HELP_TAB => return,
            _ => self.source.history().map(|h| self.history = h),
        };
        self.error = result.err().map(|e| e.to_string());
    }
}

/// Run the interface until the user quits. Returns the source so it can be shut down.
pub fn run_tui(source: Source) -> io::Result<Source> {
    let mut app = App {
        tab: LIVE_TAB,
        source,
        error: None,
        history: db::History::default(),
        live: LiveCounter::new(),
        process_history: Vec::new(),
        process_range: 0,
    };
    // `ratatui::init` also restores the terminal if we panic.
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    result.map(|()| app.source)
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> io::Result<()> {
    loop {
        terminal.draw(|f| ui(f, app))?;

        // Only the Live tab changes quickly. Elsewhere, sleep until a key is pressed.
        let refresh_after = if app.tab == LIVE_TAB {
            Duration::from_millis(200)
        } else {
            Duration::from_secs(60)
        };
        if !event::poll(refresh_after)? {
            app.refresh();
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Right | KeyCode::Tab => app.show_tab((app.tab + 1) % TAB_COUNT),
            KeyCode::Left => app.show_tab((app.tab + TAB_COUNT - 1) % TAB_COUNT),

            // Direct tab hotkeys
            KeyCode::Char('l' | 'L') => app.show_tab(LIVE_TAB),
            KeyCode::Char('h' | 'H') => app.show_tab(1),
            KeyCode::Char('d' | 'D') => app.show_tab(2),
            KeyCode::Char('w' | 'W') => app.show_tab(3),
            KeyCode::Char('m' | 'M') => app.show_tab(4),
            KeyCode::Char('p' | 'P') => app.show_tab(PROCESS_TAB),
            KeyCode::Char('?') => app.show_tab(HELP_TAB),

            // Process History: cycle time range
            KeyCode::Down if app.tab == PROCESS_TAB => {
                app.process_range = (app.process_range + 1) % PROCESS_RANGES.len();
                app.refresh();
            }
            KeyCode::Up if app.tab == PROCESS_TAB => {
                app.process_range =
                    (app.process_range + PROCESS_RANGES.len() - 1) % PROCESS_RANGES.len();
                app.refresh();
            }
            _ => {}
        }
    }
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
        1 => render_table(frame, inner, &app.history.hourly, " Hourly (MiB) "),
        2 => render_table(frame, inner, &app.history.daily, " Daily (MiB) "),
        3 => render_table(frame, inner, &app.history.weekly, " Weekly (MiB) "),
        4 => render_table(frame, inner, &app.history.monthly, " Monthly (MiB) "),
        5 => render_process_history(frame, inner, app),
        6 => render_help_tab(frame, inner),
        _ => {}
    }

    let hint = Paragraph::new(Line::from(Span::styled(
        " ← → Tab  │  l h d w m p ? Tabs  │  ↑↓ range  │  q / Esc Quit",
        Style::default().fg(theme::HINT),
    )));
    frame.render_widget(hint, chunks[2]);

    let (status, color) = match &app.error {
        Some(e) => (format!("{e} "), theme::TOTAL),
        None => (format!("{} ", app.source.label()), theme::HINT),
    };
    let width = (status.chars().count() as u16).min(chunks[2].width);
    let corner = Rect {
        x: chunks[2].right() - width,
        width,
        ..chunks[2]
    };
    frame.render_widget(
        Paragraph::new(status).style(Style::default().fg(color)),
        corner,
    );
}

fn render_live(frame: &mut Frame, area: Rect, app: &App) {
    let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
    let (rx, tx) = app.live.total();
    let (rxs, txs, totals) = (mib(rx), mib(tx), mib(rx + tx));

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
            .live
            .by_interface()
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                let bg = if i % 2 == 1 {
                    theme::ROW_ALT
                } else {
                    theme::BG
                };
                // Fade interfaces whose traffic is not in the total.
                let style = |color| {
                    let color = if r.counted { color } else { theme::HINT };
                    Style::default().fg(color).bg(bg)
                };
                let name = if r.counted {
                    r.name.clone()
                } else {
                    format!("{} *", r.name)
                };
                Row::new(vec![
                    Cell::from(name).style(style(theme::HEADER)),
                    Cell::from(format!("{:.2}", mib(r.rx))).style(style(theme::RX)),
                    Cell::from(format!("{:.2}", mib(r.tx))).style(style(theme::TX)),
                    Cell::from(format!("{:.2}", mib(r.rx + r.tx))).style(style(theme::TOTAL)),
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
                " By interface (since start)   * not in total, see Help ",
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
             Tracking processes needs elevated permissions. On Linux, install the\n\
             background service once, then run ambr as your normal user:\n\n\
             \u{20}   sudo ambr service install\n\n\
             Elsewhere, run ambr with sudo."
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
        Line::from("  Totals leave out interfaces marked *: loopback stays on this machine, and VPN or"),
        Line::from("  container traffic is already counted on the real link that carries it."),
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
