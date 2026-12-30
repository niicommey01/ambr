//! The terminal interface: state and key handling. Drawing is in [`view`].

mod draw;
mod view;

use crate::source::Source;
use ambr::live::{LiveApps, LiveInterfaces};
use ambr::{budget, db};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::io;
use std::time::{Duration, Instant};

/// How often speeds and the graph update.
const TICK: Duration = Duration::from_secs(1);
/// How often recorded data is reloaded while it is on screen.
const RELOAD: Duration = Duration::from_secs(5);
/// How often the budget in the corner is reloaded.
const BUDGET_RELOAD: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tab {
    Now,
    Usage,
    Apps,
    Budget,
}

const TABS: [(Tab, &str); 4] = [
    (Tab::Now, "Now"),
    (Tab::Usage, "Usage"),
    (Tab::Apps, "Apps"),
    (Tab::Budget, "Budget"),
];
const PERIODS: [&str; 4] = ["Hours", "Days", "Weeks", "Months"];
const RANGES: [(&str, u32); 5] = [
    ("1 hour", 1),
    ("24 hours", 24),
    ("7 days", 7 * 24),
    ("30 days", 30 * 24),
    ("90 days", 90 * 24),
];

/// The form for setting a budget.
#[derive(Default)]
struct Form {
    /// Limit, reset and used, as typed.
    fields: [String; 3],
    selected: usize,
    error: Option<String>,
}

enum Popup {
    Help,
    Budget(Form),
}

struct App {
    tab: Tab,
    popup: Option<Popup>,
    /// First row shown in a long list. Drawing limits it to the length of the list.
    scroll: usize,
    /// Set when the last request for data failed.
    error: Option<String>,
    /// How data is recorded, and whether that is always on.
    label: (&'static str, bool),
    interfaces: LiveInterfaces,
    live_apps: LiveApps,
    /// Index into [`PERIODS`].
    period: usize,
    history: db::History,
    /// Index into [`RANGES`].
    range: usize,
    apps: (Vec<db::AppUsage>, db::Usage),
    budget: Option<budget::Status>,
}

/// Run the interface until the user quits. Returns the source so it can be shut down.
pub fn run(mut source: Source) -> io::Result<Source> {
    let mut app = App::new(source.label());
    // `ratatui::init` also restores the terminal if we panic.
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, &mut source);
    ratatui::restore();
    result.map(|()| source)
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    source: &mut Source,
) -> io::Result<()> {
    app.load_budget(source);
    app.load(source);
    let mut next_tick = Instant::now() + TICK;
    let mut last_load = Instant::now();
    let mut last_budget = Instant::now();
    loop {
        terminal.draw(|frame| view::draw(frame, app))?;

        // Keys are handled at once, without disturbing the rhythm of the samples.
        if event::poll(next_tick.saturating_duration_since(Instant::now()))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press && !app.on_key(key, source) {
                    return Ok(());
                }
            }
            if Instant::now() < next_tick {
                continue;
            }
        }
        // Skip missed ticks, e.g. after the machine was asleep.
        next_tick = (next_tick + TICK).max(Instant::now());

        app.interfaces.sample();
        if app.tab == Tab::Now || last_load.elapsed() >= RELOAD {
            app.load(source);
            last_load = Instant::now();
        }
        if last_budget.elapsed() >= BUDGET_RELOAD {
            app.load_budget(source);
            last_budget = Instant::now();
        }
    }
}

impl App {
    fn new(label: (&'static str, bool)) -> Self {
        Self {
            tab: Tab::Now,
            popup: None,
            scroll: 0,
            error: None,
            label,
            interfaces: LiveInterfaces::new(),
            live_apps: LiveApps::default(),
            period: 1,
            history: db::History::default(),
            range: 1,
            apps: Default::default(),
            budget: None,
        }
    }

    /// Load the data for the current tab.
    fn load(&mut self, source: &mut Source) {
        let result = match self.tab {
            Tab::Now => source
                .live_apps()
                .map(|counts| self.live_apps.add(Instant::now(), counts)),
            Tab::Usage => source.history().map(|h| self.history = h),
            Tab::Apps => source
                .apps(RANGES[self.range].1)
                .map(|apps| self.apps = apps),
            Tab::Budget => return self.load_budget(source),
        };
        self.error = result.err().map(|e| e.to_string());
    }

    fn load_budget(&mut self, source: &mut Source) {
        match source.budget() {
            Ok(budget) => {
                self.budget = budget;
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn show(&mut self, tab: Tab, source: &mut Source) {
        self.tab = tab;
        self.scroll = 0;
        self.load(source);
    }

    /// Handle a key. Returns false to quit.
    fn on_key(&mut self, key: KeyEvent, source: &mut Source) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return key.code != KeyCode::Char('c');
        }
        match self.popup.take() {
            Some(Popup::Help) => return key.code != KeyCode::Char('q'),
            Some(Popup::Budget(form)) => {
                self.on_form_key(form, key, source);
                return true;
            }
            None => {}
        }

        let index = TABS
            .iter()
            .position(|(tab, _)| *tab == self.tab)
            .unwrap_or(0);
        let code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
            code => code,
        };
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Char('?') => self.popup = Some(Popup::Help),
            KeyCode::Right | KeyCode::Tab => self.show(TABS[(index + 1) % TABS.len()].0, source),
            KeyCode::Left | KeyCode::BackTab => {
                self.show(TABS[(index + TABS.len() - 1) % TABS.len()].0, source)
            }
            KeyCode::Char(c @ '1'..='4') => self.show(TABS[c as usize - '1' as usize].0, source),
            KeyCode::Char('n' | 'l') => self.show(Tab::Now, source),
            KeyCode::Char('u') => self.show(Tab::Usage, source),
            KeyCode::Char('a' | 'p') => self.show(Tab::Apps, source),
            KeyCode::Char('b') => self.show(Tab::Budget, source),
            KeyCode::Char(c @ ('h' | 'd' | 'w' | 'm')) => {
                self.period = "hdwm".find(c).unwrap_or(0);
                self.show(Tab::Usage, source);
            }
            KeyCode::Char(' ') if self.tab == Tab::Usage => {
                self.period = (self.period + 1) % PERIODS.len();
                self.scroll = 0;
            }
            KeyCode::Char(' ') if self.tab == Tab::Apps => {
                self.range = (self.range + 1) % RANGES.len();
                self.show(Tab::Apps, source);
            }
            KeyCode::Char('e') | KeyCode::Enter if self.tab == Tab::Budget => {
                self.popup = Some(Popup::Budget(Form::new(self.budget.as_ref())));
            }
            KeyCode::Down => self.scroll += 1,
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => self.scroll += 10,
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Home => self.scroll = 0,
            _ => {}
        }
        true
    }

    fn on_form_key(&mut self, mut form: Form, key: KeyEvent, source: &mut Source) {
        let count = form.fields.len();
        form.error = None;
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => match form.request() {
                Ok(request) => match source.set_budget(request) {
                    Ok(()) => return self.load_budget(source),
                    Err(e) => form.error = Some(e.to_string()),
                },
                Err(e) => form.error = Some(e),
            },
            KeyCode::Tab | KeyCode::Down => form.selected = (form.selected + 1) % count,
            KeyCode::BackTab | KeyCode::Up => form.selected = (form.selected + count - 1) % count,
            KeyCode::Backspace => {
                form.fields[form.selected].pop();
            }
            KeyCode::Char(c) if form.fields[form.selected].len() < 16 => {
                form.fields[form.selected].push(c)
            }
            _ => {}
        }
        self.popup = Some(Popup::Budget(form));
    }
}

impl Form {
    fn new(budget: Option<&budget::Status>) -> Self {
        let mut form = Self::default();
        if let Some(b) = budget {
            // Exact, unlike `format::bytes`, so that saving unchanged changes nothing.
            form.fields[0] = format!("{} GB", b.limit as f64 / 1e9);
            form.fields[1] = b.reset.to_string();
        }
        form
    }

    /// The budget to set, or `None` to remove it if the limit was cleared.
    fn request(&self) -> Result<Option<budget::Request>, String> {
        let [limit, reset, used] = &self.fields;
        if limit.trim().is_empty() {
            return Ok(None);
        }
        budget::Request::parse(limit, reset, used).map(Some)
    }
}

#[cfg(test)]
mod tests;
