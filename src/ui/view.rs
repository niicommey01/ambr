//! Drawing the interface. Designed for 80x24 and up, and degrades below that.

use super::draw::*;
use super::{App, Form, Popup, Tab, PERIODS, RANGES, TABS};
use ambr::date::Date;
use ambr::db::{PeriodUsage, Usage};
use ambr::format::{bytes, rate};
use ambr::live::{Activity, Speed};
use ratatui::{
    prelude::*,
    widgets::{Block, BorderType, Clear, Paragraph, Wrap},
};

/// Width of a size or speed column: `1.25 MB/s` and a gap.
const NUMBER: u16 = 11;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    buf.set_style(area, Style::new().bg(BG).fg(TEXT));
    if area.height < 5 || area.width < 20 {
        return;
    }
    let inside = Rect::new(area.x + 1, area.y, area.width - 2, area.height);
    header(buf, row(inside, 0), app);
    let body = Rect {
        y: area.y + 2,
        height: area.height - 4,
        ..inside
    };
    match app.tab {
        Tab::Now => now(buf, body, app),
        Tab::Usage => usage(buf, body, app),
        Tab::Apps => apps(buf, body, app),
        Tab::Budget => budget(buf, body, app),
    }
    footer(buf, row(inside, area.height - 1), app);
    match &app.popup {
        Some(Popup::Help) => help(buf, area),
        Some(Popup::Budget(form)) => budget_form(buf, area, form),
        None => {}
    }
}

fn header(buf: &mut Buffer, area: Rect, app: &App) {
    let mut spans = vec!["ambr  ".fg(DOWN).bold()];
    for (tab, name) in TABS {
        let label = format!(" {name} ");
        spans.push(if tab == app.tab {
            label.fg(BG).bg(DOWN).bold()
        } else {
            label.fg(MUTED)
        });
        spans.push(" ".into());
    }
    let used: u16 = spans.iter().map(|s| s.width() as u16).sum();
    text(buf, area, spans);

    let mut status = Vec::new();
    if let Some(b) = &app.budget {
        let percent = format!("{:.0}% of {}", b.fraction() * 100.0, bytes(b.limit));
        status.push(percent.fg(budget_color(b)));
        status.push("   ".into());
    }
    let (label, always) = app.label;
    status.push("● ".fg(if always { UP } else { WARN }));
    status.push(label.fg(MUTED));
    text_right(buf, right_of(area, used), status);
}

fn footer(buf: &mut Buffer, area: Rect, app: &App) {
    if let Some(error) = &app.error {
        text(buf, area, format!("⚠ {error}").fg(WARN));
        return;
    }
    let mut keys = vec![("←→", "tabs")];
    match app.tab {
        Tab::Now => {}
        Tab::Usage => keys.extend([("space", "period"), ("↑↓", "scroll")]),
        Tab::Apps => keys.extend([("space", "range"), ("↑↓", "scroll")]),
        Tab::Budget if app.budget.is_some() => keys.push(("e", "change budget")),
        Tab::Budget => keys.push(("e", "set a budget")),
    }
    keys.extend([("?", "help"), ("q", "quit")]);
    text(buf, area, key_hints(&keys));
}

fn key_hints(keys: &[(&'static str, &'static str)]) -> Vec<Span<'static>> {
    keys.iter()
        .flat_map(|(key, action)| [key.fg(TEXT), format!(" {action}   ").fg(MUTED)])
        .collect()
}

fn right_of(area: Rect, used: u16) -> Rect {
    let used = used.min(area.width);
    Rect {
        x: area.x + used,
        width: area.width - used,
        ..area
    }
}

/// Right-aligned columns at the end of a row. Returns what remains on the left.
fn columns(buf: &mut Buffer, area: Rect, cells: &[(String, Color)]) -> Rect {
    let mut rest = area;
    for (cell, color) in cells.iter().rev() {
        let width = NUMBER.min(rest.width);
        rest.width -= width;
        let area = Rect {
            x: rest.right(),
            width,
            ..rest
        };
        text_right(buf, area, cell.as_str().fg(*color));
    }
    rest
}

fn usage_cells(usage: Usage) -> [(String, Color); 3] {
    [
        (bytes(usage.rx), DOWN),
        (bytes(usage.tx), UP),
        (bytes(usage.total()), TEXT),
    ]
}

// ---- Now ----

fn now(buf: &mut Buffer, area: Rect, app: &App) {
    let live = &app.interfaces;
    let speed = live.speed();
    let total = live.total();
    text(
        buf,
        row(area, 0),
        vec![
            "↓ ".fg(DOWN),
            format!("{:<12}", rate(speed.rx)).fg(DOWN).bold(),
            "↑ ".fg(UP),
            rate(speed.tx).fg(UP).bold(),
        ],
    );
    text_right(
        buf,
        right_of(row(area, 0), 32),
        vec![
            "since opening  ".fg(MUTED),
            format!("↓ {}  ", bytes(total.rx)).fg(DOWN),
            format!("↑ {}", bytes(total.tx)).fg(UP),
        ],
    );

    // Download grows up and upload down from a shared line, each on its own scale.
    let height = (area.height / 3).clamp(3, 14);
    let up_height = (height / 3).max(1);
    let graphs = below(area, 2);
    if graphs.height > height {
        let down = Rect {
            height: height - up_height,
            ..graphs
        };
        let up = Rect {
            y: down.bottom(),
            height: up_height,
            ..graphs
        };
        speed_graph(buf, down, live.history(), |s| s.rx, DOWN, false);
        speed_graph(buf, up, live.history(), |s| s.tx, UP, true);
    }

    let lists = below(area, height + 3);
    let interfaces = live.interfaces();
    let apps = app.live_apps.apps();
    if area.width >= 130 {
        let [left, _, right] = Layout::horizontal([
            Constraint::Fill(3),
            Constraint::Length(4),
            Constraint::Fill(2),
        ])
        .areas(lists);
        activity(buf, left, "Apps", &apps, no_live_apps(app));
        activity(buf, right, "Interfaces", &interfaces, "");
    } else {
        let wanted = interfaces.len() as u16 + 1;
        let bottom = wanted.min(lists.height / 3);
        let [top, _, bottom] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(bottom),
        ])
        .areas(lists);
        activity(buf, top, "Apps", &apps, no_live_apps(app));
        activity(buf, bottom, "Interfaces", &interfaces, "");
    }
}

fn no_live_apps(app: &App) -> &'static str {
    if app.label.1 {
        "No app traffic in the last few seconds."
    } else {
        no_apps_help()
    }
}

fn no_apps_help() -> &'static str {
    if cfg!(all(windows, not(feature = "npcap"))) {
        "This build does not track apps. On Windows that needs Npcap and a build with \
         the `npcap` feature."
    } else if cfg!(target_os = "linux") {
        "To see which apps use the network, install the background service once:\n\
         \u{20}   sudo ambr service install"
    } else {
        "To see which apps use the network, run ambr with sudo."
    }
}

fn speed_graph(
    buf: &mut Buffer,
    area: Rect,
    history: &std::collections::VecDeque<Speed>,
    pick: impl Fn(&Speed) -> f64 + Copy,
    color: Color,
    inverted: bool,
) {
    let visible = || history.iter().rev().take(area.width.into()).map(pick);
    let peak = visible().fold(0.0, f64::max);
    // Without a floor, background chatter would look like a full-speed download.
    let max = peak.max(10_000.0);
    graph(buf, area, visible(), max, color, inverted);
    let y = if inverted { area.height - 1 } else { 0 };
    text(buf, row(area, y), format!("peak {} ", rate(peak)).fg(MUTED));
}

fn activity(buf: &mut Buffer, area: Rect, title: &str, rows: &[Activity], empty: &str) {
    let cells = ["↓ now", "↑ now", "total"].map(|t| (t.to_string(), MUTED));
    let rest = columns(buf, row(area, 0), &cells);
    text(buf, rest, title.fg(TEXT).bold());
    let list = below(area, 1);
    if rows.is_empty() {
        message(buf, list, empty);
        return;
    }
    for (i, item) in rows.iter().take(list.height.into()).enumerate() {
        let line = row(list, i as u16);
        let shade = |color, on: bool| if on && item.counted { color } else { MUTED };
        let cells = [
            (rate(item.speed.rx), shade(DOWN, item.speed.rx >= 1.0)),
            (rate(item.speed.tx), shade(UP, item.speed.tx >= 1.0)),
            (bytes(item.total.total()), shade(TEXT, true)),
        ];
        let rest = columns(buf, line, &cells);
        let mut name = vec![Span::from(shorten(&item.name, rest.width.into())).fg(shade(
            TEXT,
            item.speed.total() >= 1.0 || title == "Interfaces",
        ))];
        if !item.counted {
            name.push("  not in total".fg(MUTED).italic());
        }
        text(buf, rest, name);
    }
}

fn message(buf: &mut Buffer, area: Rect, message: &str) {
    Paragraph::new(message)
        .wrap(Wrap { trim: false })
        .fg(MUTED)
        .render(area, buf);
}

// ---- Usage ----

fn choices<'a>(options: impl Iterator<Item = &'a str>, selected: usize) -> Vec<Span<'a>> {
    options
        .enumerate()
        .flat_map(|(i, name)| {
            let name = if i == selected {
                name.fg(DOWN).bold().underlined()
            } else {
                name.fg(MUTED)
            };
            [name, "   ".into()]
        })
        .collect()
}

fn usage(buf: &mut Buffer, area: Rect, app: &mut App) {
    text(buf, row(area, 0), choices(PERIODS.into_iter(), app.period));
    let h = &app.history;
    let rows = [&h.hours, &h.days, &h.weeks, &h.months][app.period];
    let list = below(area, 2);
    if rows.is_empty() {
        message(
            buf,
            list,
            "Nothing recorded yet. Usage appears here within a minute.",
        );
        return;
    }

    let sum = rows.iter().fold(Usage::default(), |sum, r| Usage {
        rx: sum.rx + r.usage.rx,
        tx: sum.tx + r.usage.tx,
    });
    let unit = ["hour", "day", "week", "month"][app.period];
    let average = bytes(sum.total() / rows.len() as u64);
    text_right(
        buf,
        row(area, 0),
        vec!["average ".fg(MUTED), format!("{average} per {unit}").into()],
    );

    let headings = [
        ("↓ down".to_string(), MUTED),
        ("↑ up".to_string(), MUTED),
        ("total".to_string(), MUTED),
    ];
    columns(buf, row(list, 0), &headings);
    let max = rows
        .iter()
        .map(|r| r.usage.total())
        .max()
        .unwrap_or(1)
        .max(1) as f64;
    let labels: Vec<String> = rows.iter().map(|r| period_label(r, app.period)).collect();
    let label_width = labels.iter().map(|l| l.chars().count()).max().unwrap_or(0) as u16 + 2;
    let list = below(list, 1);
    for (y, i) in visible_rows(buf, list, rows.len(), &mut app.scroll) {
        let line = row(list, y);
        let usage = rows[i].usage;
        let rest = columns(buf, line, &usage_cells(usage));
        text(buf, rest, labels[i].as_str());
        let parts = [(usage.rx as f64 / max, DOWN), (usage.tx as f64 / max, UP)];
        bar(buf, right_of(rest, label_width), &parts);
    }
}

fn period_label(row: &PeriodUsage, period: usize) -> String {
    let (day, time) = row.start.split_once(' ').unwrap_or((&row.start, ""));
    let Some(date) = Date::parse(day) else {
        return row.start.clone();
    };
    match period {
        0 => format!("{} {time}", date.with_weekday()),
        1 => date.with_weekday(),
        2 => format!("{} – {}", date.short(), date.plus_days(6).short()),
        _ => format!("{} {}", date.month_name(), date.year),
    }
}

/// Which rows of a list to draw where, as `(screen row, index)`. Limits `scroll`, and
/// notes on the last line if there is more.
fn visible_rows(
    buf: &mut Buffer,
    area: Rect,
    count: usize,
    scroll: &mut usize,
) -> impl Iterator<Item = (u16, usize)> {
    let height = usize::from(area.height);
    let shown = if count > height {
        height.saturating_sub(1)
    } else {
        count
    };
    *scroll = (*scroll).min(count - shown);
    let more = count - shown - *scroll;
    if count > shown {
        let note = if more > 0 {
            format!("↓ {more} more")
        } else {
            "↑ scroll up for more".into()
        };
        text(
            buf,
            row(area, area.height.saturating_sub(1)),
            note.fg(MUTED),
        );
    }
    let first = *scroll;
    (0..shown).map(move |y| (y as u16, first + y))
}

// ---- Apps ----

fn apps(buf: &mut Buffer, area: Rect, app: &mut App) {
    text(
        buf,
        row(area, 0),
        choices(RANGES.iter().map(|r| r.0), app.range),
    );
    let (rows, total) = &app.apps;
    let list = below(area, 2);
    if rows.is_empty() {
        let help = if app.label.1 {
            "No app has used the network in this time."
        } else {
            no_apps_help()
        };
        message(buf, list, help);
        return;
    }
    let sum: u64 = rows.iter().map(|r| r.usage.total()).sum();
    // Say how complete this is: usage may predate app tracking, or be unattributable.
    if total.total() > 0 {
        let matched: u64 = rows
            .iter()
            .filter(|r| r.name != ambr::processes::UNATTRIBUTED)
            .map(|r| r.usage.total())
            .sum();
        let known = (matched as f64 / total.total() as f64).min(1.0) * 100.0;
        text_right(
            buf,
            right_of(row(area, 0), 55),
            vec![
                format!("{known:.0}%").fg(if known >= 90.0 { UP } else { WARN }),
                " matched to apps".fg(MUTED),
            ],
        );
    }
    app_list(buf, list, rows, sum, &mut app.scroll);
}

fn app_list(
    buf: &mut Buffer,
    area: Rect,
    rows: &[ambr::db::AppUsage],
    sum: u64,
    scroll: &mut usize,
) {
    let headings = ["↓ down", "↑ up", "total"].map(|t| (t.to_string(), MUTED));
    let rest = columns(buf, row(area, 0), &headings);
    text(buf, rest, "App".fg(TEXT).bold());
    let list = below(area, 1);
    let max = rows.first().map_or(1, |r| r.usage.total()).max(1) as f64;
    let name_width = 18.min(area.width / 3);
    for (y, i) in visible_rows(buf, list, rows.len(), scroll) {
        let usage = rows[i].usage;
        let rest = columns(buf, row(list, y), &usage_cells(usage));
        text(buf, rest, shorten(&rows[i].name, name_width.into()));
        let share = usage.total() as f64 / sum.max(1) as f64 * 100.0;
        let bars = right_of(rest, name_width + 1);
        text(buf, bars, format!("{share:>3.0}%").fg(MUTED));
        let parts = [(usage.rx as f64 / max, DOWN), (usage.tx as f64 / max, UP)];
        bar(buf, right_of(bars, 5), &parts);
    }
}

// ---- Budget ----

fn budget_color(b: &ambr::budget::Status) -> Color {
    if b.used >= b.limit {
        BAD
    } else if b.runs_out.is_some() || b.fraction() >= 0.9 {
        WARN
    } else {
        UP
    }
}

fn budget(buf: &mut Buffer, area: Rect, app: &mut App) {
    let Some(b) = &app.budget else {
        text(buf, row(area, 0), "No budget yet".bold());
        message(
            buf,
            below(area, 2),
            "Set how much data your plan includes and when it resets. ambr then shows \
             what is left, how much you can use each day, and when you would run out.\n\n\
             Press e to set one.",
        );
        return;
    };
    let color = budget_color(b);
    text(
        buf,
        row(area, 0),
        vec![
            bytes(b.used).fg(color).bold(),
            format!(" of {} used", bytes(b.limit)).into(),
        ],
    );
    text_right(
        buf,
        right_of(row(area, 0), 32),
        vec![
            format!("{} left", bytes(b.left())).bold(),
            format!("   {:.0}%", b.fraction() * 100.0).fg(color),
        ],
    );

    let line = row(area, 2);
    buf.set_style(line, Style::new().bg(TRACK));
    gauge(buf, line, b.fraction(), color);
    // Where usage would be now if spread evenly over the cycle.
    let days = (b.ends.day_number() - b.starts.day_number()).max(1) as f64;
    let elapsed = (1.0 - b.seconds_left as f64 / 86_400.0 / days).clamp(0.0, 1.0);
    let marker = (elapsed * f64::from(line.width.saturating_sub(1))) as u16;
    if !line.is_empty() {
        text(buf, right_of(row(area, 3), marker), "▲".fg(MUTED));
        let label = "even pace";
        let at = if marker + 12 < line.width {
            marker + 2
        } else {
            marker.saturating_sub(label.len() as u16 + 1)
        };
        text(buf, right_of(row(area, 3), at), label.fg(MUTED));
    }

    text(buf, row(area, 5), b.outlook().fg(color).bold());
    let days_left = b.seconds_left as f64 / 86_400.0;
    let left = match days_left {
        d if d < 1.0 => format!("in {} hours", (d * 24.0).ceil()),
        d if d.ceil() == 1.0 => "in 1 day".into(),
        d => format!("in {} days", d.ceil()),
    };
    let facts = [
        ("Resets", format!("{}, {left}", b.ends.with_weekday())),
        ("You can use", format!("{} a day", bytes(b.allowance()))),
        (
            "You are using",
            b.per_day
                .map_or("not known yet".into(), |d| format!("{} a day", bytes(d))),
        ),
    ];
    for (i, (name, value)) in facts.into_iter().enumerate() {
        let line = vec![format!("{name:<15}").fg(MUTED), value.into()];
        text(buf, row(area, 7 + i as u16), line);
    }

    let list = below(area, 11);
    if list.height >= 3 && !b.apps.is_empty() {
        let sum = b.apps.iter().map(|a| a.usage.total()).sum();
        app_list(buf, list, &b.apps, sum, &mut app.scroll);
    }
}

// ---- Popups ----

/// Clear a box in the middle of the screen and return the space inside it.
fn popup(buf: &mut Buffer, screen: Rect, width: u16, height: u16, title: &str) -> Rect {
    let area = screen.centered(
        Constraint::Length(width.min(screen.width)),
        Constraint::Length(height.min(screen.height)),
    );
    Clear.render(area, buf);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(DOWN)
        .title(format!(" {title} ").fg(TEXT).bold())
        .style(Style::new().bg(RAISED).fg(TEXT));
    let inside = block.inner(area).inner(Margin::new(2, 1));
    block.render(area, buf);
    inside
}

fn budget_form(buf: &mut Buffer, screen: Rect, form: &Form) {
    let area = popup(buf, screen, 74, 13, "Data budget");
    let fields = [
        ("Limit", "50 GB", "empty removes the budget"),
        ("Resets", "14 or 30d", "day of month, or every 30 days"),
        (
            "Used so far",
            "as measured",
            "if other devices share the plan",
        ),
    ];
    for (i, (name, example, help)) in fields.into_iter().enumerate() {
        let line = row(area, i as u16 * 2);
        let selected = form.selected == i;
        text(buf, line, name.fg(if selected { DOWN } else { TEXT }));
        let input = Rect {
            width: 18.min(line.width.saturating_sub(13)),
            ..right_of(line, 13)
        };
        buf.set_style(input, Style::new().bg(TRACK));
        let value = &form.fields[i];
        let cursor = if selected { "▏" } else { "" };
        let content = if value.is_empty() {
            vec![cursor.fg(DOWN), example.fg(MUTED).italic()]
        } else {
            vec![value.as_str().fg(TEXT), cursor.fg(DOWN)]
        };
        text(buf, input, content);
        text(buf, right_of(line, 32), help.fg(MUTED));
    }
    match &form.error {
        Some(error) => text(buf, row(area, 6), error.as_str().fg(WARN)),
        None => text(
            buf,
            row(area, 6),
            "ambr only measures this computer.".fg(MUTED),
        ),
    }
    text(
        buf,
        row(area, 8),
        key_hints(&[("enter", "save"), ("tab", "next field"), ("esc", "cancel")]),
    );
}

fn help(buf: &mut Buffer, screen: Rect) {
    let area = popup(buf, screen, 76, 21, "Help");
    let keys = [
        ("← →  1-4", "switch tabs"),
        ("h d w m", "usage by hour, day, week or month"),
        ("space", "next period or range"),
        ("↑ ↓", "scroll"),
        ("e", "set or change the budget"),
        ("q", "quit"),
    ];
    for (i, (key, action)) in keys.into_iter().enumerate() {
        let line = vec![format!("{key:<12}").fg(DOWN), action.into()];
        text(buf, row(area, i as u16), line);
    }
    message(
        buf,
        below(area, 7),
        "Now updates every second. Other tabs update every 5 seconds.\n\n\
         Sizes are decimal, like your provider's: 1 GB is 1000 MB.\n\n\
         Totals count real links only. Loopback traffic never leaves this computer, and \
         VPN or container traffic is already counted on the link that carries it.\n\n\
         (unattributed) is traffic whose app exited before it could be identified.",
    );
}
