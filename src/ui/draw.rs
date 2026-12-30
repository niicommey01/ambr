//! Colours and small drawing helpers.

use ratatui::prelude::*;

pub const BG: Color = Color::Rgb(0x0d, 0x11, 0x17);
pub const RAISED: Color = Color::Rgb(0x16, 0x1b, 0x22);
pub const TRACK: Color = Color::Rgb(0x21, 0x28, 0x31);
pub const TEXT: Color = Color::Rgb(0xe6, 0xed, 0xf3);
pub const MUTED: Color = Color::Rgb(0x8b, 0x94, 0x9f);
pub const DOWN: Color = Color::Rgb(0x00, 0xbf, 0xd8);
pub const UP: Color = Color::Rgb(0x00, 0xe6, 0x76);
pub const WARN: Color = Color::Rgb(0xff, 0xb7, 0x2b);
pub const BAD: Color = Color::Rgb(0xff, 0x6b, 0x6b);

const EIGHTHS_UP: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
const EIGHTHS_RIGHT: [&str; 8] = ["▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];

/// Row `y` of `area`, or an empty area if there is no such row.
pub fn row(area: Rect, y: u16) -> Rect {
    if y < area.height {
        Rect::new(area.x, area.y + y, area.width, 1)
    } else {
        Rect::new(area.x, area.bottom(), 0, 0)
    }
}

/// `area` without its first `rows` rows.
pub fn below(area: Rect, rows: u16) -> Rect {
    let rows = rows.min(area.height);
    Rect::new(area.x, area.y + rows, area.width, area.height - rows)
}

pub fn text<'a>(buf: &mut Buffer, area: Rect, line: impl Into<Line<'a>>) {
    line.into().render(area, buf);
}

pub fn text_right<'a>(buf: &mut Buffer, area: Rect, line: impl Into<Line<'a>>) {
    line.into().right_aligned().render(area, buf);
}

/// Shorten to `width` characters, marking that something is missing.
pub fn shorten(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let mut short: String = text.chars().take(width.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// Solid bar for a single value, as a fraction of the full width.
pub fn gauge(buf: &mut Buffer, area: Rect, fraction: f64, color: Color) {
    let filled = (fraction.clamp(0.0, 1.0) * f64::from(area.width) * 8.0).ceil() as usize;
    for x in 0..area.width {
        let part = filled.saturating_sub(usize::from(x) * 8).min(8);
        if part > 0 {
            buf[(area.x + x, area.y)]
                .set_symbol(EIGHTHS_RIGHT[part - 1])
                .set_fg(color);
        }
    }
}

/// Thin bar made of coloured parts, each a fraction of the full width. Thin so that bars
/// on neighbouring rows stay apart.
pub fn bar(buf: &mut Buffer, area: Rect, parts: &[(f64, Color)]) {
    // Positions are in half cells.
    let width = usize::from(area.width) * 2;
    let mut sum = 0.0;
    let mut start = 0;
    for &(fraction, color) in parts {
        sum += fraction.max(0.0);
        let mut end = ((sum * width as f64).round() as usize).min(width);
        // Something tiny is still something.
        if start == 0 && fraction > 0.0 {
            end = end.max(1).min(width);
        }
        for half in start..end {
            let cell = &mut buf[(area.x + (half / 2) as u16, area.y)];
            if half % 2 == 0 {
                cell.set_symbol("╸").set_fg(color);
            } else {
                // A cell shared by two parts keeps the colour of the first.
                cell.set_symbol("━");
            }
        }
        start = end;
    }
}

/// Graph with one column per value, newest at the right. Grows down from the top of
/// `area` if `inverted`, and otherwise up from the bottom.
pub fn graph(
    buf: &mut Buffer,
    area: Rect,
    newest_first: impl Iterator<Item = f64>,
    max: f64,
    color: Color,
    inverted: bool,
) {
    let levels = i64::from(area.height) * 8;
    for (i, value) in newest_first.take(area.width.into()).enumerate() {
        if value <= 0.0 || max <= 0.0 {
            continue;
        }
        let x = area.right() - 1 - i as u16;
        let level = ((value / max * levels as f64).round() as i64).clamp(1, levels);
        for y in 0..area.height {
            let filled = (level - i64::from(y) * 8).min(8);
            if filled <= 0 {
                break;
            }
            if inverted {
                let cell = &mut buf[(x, area.y + y)];
                if filled == 8 {
                    cell.set_symbol("█").set_fg(color);
                } else {
                    // There are no blocks that hang from the top, so draw the gap.
                    cell.set_symbol(EIGHTHS_UP[7 - filled as usize])
                        .set_fg(BG)
                        .set_bg(color);
                }
            } else {
                buf[(x, area.bottom() - 1 - y)]
                    .set_symbol(EIGHTHS_UP[filled as usize - 1])
                    .set_fg(color);
            }
        }
    }
}
