//! Draw every screen from sample data and check what a user would read.

use super::*;
use ambr::budget::{Reset, Status};
use ambr::date::Date;
use ambr::db::{AppUsage, PeriodUsage, Usage};
use ratatui::{backend::TestBackend, Terminal};

const GB: u64 = 1_000_000_000;

fn usage(rx: u64, tx: u64) -> Usage {
    Usage { rx, tx }
}

fn sample() -> App {
    let mut app = App::new(("recording", true));
    let day = |n: u32| PeriodUsage {
        start: format!("2026-12-{n:02}"),
        usage: usage(u64::from(n) * GB / 10, GB / 10),
    };
    app.history.days = (1..=30).rev().map(day).collect();
    app.history.weeks = vec![PeriodUsage {
        start: "2026-12-28".into(),
        usage: usage(9 * GB, GB),
    }];
    let apps: Vec<AppUsage> = [("firefox", 8), ("a-very-long-process-name-here", 1)]
        .map(|(name, gb)| AppUsage {
            name: name.into(),
            usage: usage(gb * GB, 0),
        })
        .into();
    app.apps = (apps.clone(), usage(10 * GB, 0));
    app.budget = Some(Status {
        limit: 50 * GB,
        used: 31 * GB,
        reset: Reset::MonthDay(14),
        starts: Date::parse("2026-12-14").unwrap(),
        ends: Date::parse("2027-01-14").unwrap(),
        seconds_left: 14 * 86_400,
        per_day: Some(2 * GB),
        runs_out: Date::parse("2027-01-09"),
        apps,
    });
    let start = Instant::now();
    for s in 0..4 {
        let counts = [("curl".to_string(), (s * 1_250_000, 0))].into();
        app.live_apps.add(start + Duration::from_secs(s), counts);
    }
    app
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| view::draw(f, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let lines = (0..height).map(|y| {
        let line: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
        line.trim_end().to_string()
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn has(screen: &str, expected: &[&str]) {
    for text in expected {
        assert!(screen.contains(text), "missing {text:?} in:\n{screen}");
    }
}

#[test]
fn everything_fits_in_80_columns() {
    let mut app = sample();
    let s = screen(&mut app, 80, 24);
    has(
        &s,
        &["Now", "Budget", "62% of 50.0 GB", "● recording", "q quit"],
    );
    has(&s, &["curl", "1.25 MB/s", "Interfaces", "since opening"]);

    app.popup = Some(Popup::Help);
    has(&screen(&mut app, 80, 24), &["identified."]);
    app.popup = Some(Popup::Budget(Form::default()));
    let s = screen(&mut app, 80, 24);
    has(
        &s,
        &["removes the budget", "every 30 days", "share the plan"],
    );
    app.popup = None;

    app.tab = Tab::Usage;
    let s = screen(&mut app, 80, 24);
    has(&s, &["Wed 30 Dec", "3.00 GB", "3.10 GB", "more", "per day"]);
    app.period = 2;
    has(&screen(&mut app, 80, 24), &["28 Dec – 3 Jan"]);

    app.tab = Tab::Apps;
    let s = screen(&mut app, 80, 24);
    has(
        &s,
        &[
            "24 hours",
            "firefox",
            " 89%",
            "90% matched to apps",
            "a-very-long-proce…",
        ],
    );

    app.tab = Tab::Budget;
    let s = screen(&mut app, 80, 24);
    has(
        &s,
        &["31.0 GB of 50.0 GB used", "19.0 GB left", "even pace"],
    );
    has(
        &s,
        &[
            "Runs out around Sat 9 Jan at this pace",
            "Thu 14 Jan, in 14 days",
        ],
    );
    has(&s, &["1.36 GB a day", "2.00 GB a day", "firefox"]);
}

#[test]
fn scrolling_stops_at_the_end() {
    let mut app = sample();
    app.tab = Tab::Usage;
    app.scroll = 1000;
    let s = screen(&mut app, 80, 24);
    has(&s, &["Tue  1 Dec", "scroll up"]);
    assert!(app.scroll < 30);
}

#[test]
fn empty_screens_say_what_to_do() {
    let mut app = App::new(("records only while open", false));
    for (tab, text) in [
        (Tab::Usage, "Nothing recorded yet"),
        (Tab::Budget, "Press e to set one"),
    ] {
        app.tab = tab;
        has(&screen(&mut app, 80, 24), &[text]);
    }
    #[cfg(target_os = "linux")]
    for tab in [Tab::Now, Tab::Apps] {
        app.tab = tab;
        has(&screen(&mut app, 80, 24), &["sudo ambr service install"]);
    }
}

#[test]
fn any_size_draws() {
    let mut app = sample();
    for (tab, _) in TABS {
        app.tab = tab;
        for popup in 0..3 {
            for (width, height) in [
                (1, 1),
                (20, 5),
                (30, 8),
                (45, 12),
                (80, 6),
                (133, 9),
                (250, 80),
            ] {
                app.popup = match popup {
                    0 => None,
                    1 => Some(Popup::Help),
                    _ => Some(Popup::Budget(Form::default())),
                };
                screen(&mut app, width, height);
            }
        }
    }
}

#[test]
fn form_starts_from_the_current_budget() {
    let app = sample();
    let mut form = Form::new(app.budget.as_ref());
    let request = form.request().unwrap().unwrap();
    assert_eq!(
        (request.limit, request.reset),
        (50 * GB, Reset::MonthDay(14))
    );
    form.fields[1] = "sometime".into();
    assert!(form.request().is_err());
    form.fields[0].clear();
    assert_eq!(form.request(), Ok(None));
}
