//! Terminal UI: login screen with SMS OTP, then profile sidebar + Courses / Weekly / Exams tabs.
//! Network calls are blocking; a loading status is drawn before each one.

use std::collections::HashMap;
use std::io;

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph, Row, Table, TableState, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::client::{AuthStep, ClientError, Profile, SrsBackend, StarsClient, TableData, View, ViewKind};
use crate::presentation::{
    compute_column_widths, is_occupied_slot, prepare_table, short_day_label, truncate_ellipsis,
    weekly_tables, wrap_cell,
};

const ACCENT: Color = Color::Cyan;
const OCCUPIED_BG: Color = Color::Rgb(44, 52, 62);
const SELECTED_BG: Color = Color::Rgb(64, 80, 97);
const BORDER_DIM: Color = Color::DarkGray;

struct MouseGuard;

impl MouseGuard {
    fn enable() -> io::Result<Self> {
        execute!(io::stdout(), EnableMouseCapture)?;
        Ok(Self)
    }
}

impl Drop for MouseGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableMouseCapture);
    }
}

// ── Login ───────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LoginField {
    Username,
    Password,
    Otp,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LoginAction {
    Continue,
    Submit,
    Restart,
    Quit,
}

struct LoginState {
    username: String,
    password: String,
    otp: String,
    otp_length: Option<usize>,
    focus: LoginField,
    status: String,
    error: Option<String>,
    needs_restart: bool,
    busy: bool,
}

impl LoginState {
    fn new() -> Self {
        Self {
            username: String::new(),
            password: String::new(),
            otp: String::new(),
            otp_length: None,
            focus: LoginField::Username,
            status: "Credentials and session stay in memory only.".into(),
            error: None,
            needs_restart: false,
            busy: false,
        }
    }

    fn reset(&mut self) {
        self.password.clear();
        self.otp.clear();
        self.otp_length = None;
        self.focus = LoginField::Username;
        self.status = "Credentials and session stay in memory only.".into();
        self.error = None;
        self.needs_restart = false;
        self.busy = false;
    }

    fn draw(&self, f: &mut ratatui::Frame) {
        let height = if self.otp_length.is_some() { 15 } else { 13 };
        let area = centered(f.area(), 60, height);
        f.render_widget(Clear, area);
        let block = Block::bordered()
            .title(Line::from(" STARS ").bold().centered())
            .border_style(Style::new().fg(ACCENT));
        let inner = block.inner(area);
        f.render_widget(block, area);

        let mut constraints = vec![
            Constraint::Length(1), // subtitle
            Constraint::Length(1), // spacer
            Constraint::Length(1), // bilkent id
            Constraint::Length(1), // password
        ];
        if self.otp_length.is_some() {
            constraints.push(Constraint::Length(1)); // spacer
            constraints.push(Constraint::Length(1)); // otp
        }
        constraints.push(Constraint::Length(1)); // spacer
        constraints.push(Constraint::Length(2)); // status / error
        constraints.push(Constraint::Min(0));
        constraints.push(Constraint::Length(1)); // help

        let rows = Layout::vertical(constraints).horizontal_margin(2).split(inner);

        f.render_widget(Paragraph::new("Your academic workspace").dark_gray(), rows[0]);

        let field = |label: &str, value: String, focused: bool, placeholder: &str| {
            let label = Span::styled(format!("{label:<12}"), Style::new().bold());
            let val = if value.is_empty() && !focused {
                Span::styled(placeholder.to_string(), Style::new().dark_gray())
            } else {
                Span::raw(format!("{value}{}", if focused && !self.busy { "█" } else { "" }))
            };
            let line = Line::from(vec![label, val]);
            if focused { line.style(Style::new().fg(ACCENT)) } else { line }
        };

        f.render_widget(
            field("Bilkent ID", self.username.clone(), self.focus == LoginField::Username, "Student ID"),
            rows[2],
        );
        f.render_widget(
            field(
                "Password",
                "•".repeat(self.password.chars().count()),
                self.focus == LoginField::Password,
                "",
            ),
            rows[3],
        );

        let status_idx;
        if let Some(len) = self.otp_length {
            let placeholder = format!("{len}-digit SMS code");
            f.render_widget(
                field(
                    "SMS code",
                    "•".repeat(self.otp.chars().count()),
                    self.focus == LoginField::Otp,
                    &placeholder,
                ),
                rows[5],
            );
            status_idx = 7;
        } else {
            status_idx = 5;
        }

        let status_widget = if self.busy {
            Paragraph::new(self.status.as_str()).fg(ACCENT)
        } else if let Some(err) = &self.error {
            Paragraph::new(err.as_str()).red().wrap(Wrap { trim: true })
        } else {
            Paragraph::new(self.status.as_str()).dark_gray().wrap(Wrap { trim: true })
        };
        f.render_widget(status_widget, rows[status_idx]);

        let help = if self.needs_restart {
            "Enter/R fresh login · Esc quit"
        } else if self.otp_length.is_some() {
            "Enter verify · Ctrl+R fresh login · Esc quit"
        } else {
            "Tab/↑↓ move · Enter sign in · Esc quit"
        };
        f.render_widget(Paragraph::new(help).dark_gray(), rows[rows.len() - 1]);
    }

    fn handle_key(&mut self, k: KeyEvent) -> LoginAction {
        if is_quit_key(&k) {
            return LoginAction::Quit;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('r') {
            return LoginAction::Restart;
        }
        if self.needs_restart {
            return match k.code {
                KeyCode::Esc => LoginAction::Quit,
                KeyCode::Enter | KeyCode::Char('r' | 'R') => LoginAction::Restart,
                _ => LoginAction::Continue,
            };
        }
        if self.otp_length.is_some() {
            match k.code {
                KeyCode::Esc => return LoginAction::Quit,
                KeyCode::Enter => return LoginAction::Submit,
                KeyCode::Char(c) if c.is_ascii_digit() && self.otp.len() < 8 => self.otp.push(c),
                KeyCode::Backspace => {
                    self.otp.pop();
                }
                _ => {}
            }
            return LoginAction::Continue;
        }

        match k.code {
            KeyCode::Esc => return LoginAction::Quit,
            KeyCode::Enter => {
                if self.focus == LoginField::Username && self.password.is_empty() {
                    self.focus = LoginField::Password;
                    return LoginAction::Continue;
                }
                return LoginAction::Submit;
            }
            KeyCode::Tab | KeyCode::Down | KeyCode::BackTab | KeyCode::Up => {
                self.focus = match self.focus {
                    LoginField::Username => LoginField::Password,
                    _ => LoginField::Username,
                };
            }
            KeyCode::Char(c) => match self.focus {
                LoginField::Username => self.username.push(c),
                LoginField::Password => self.password.push(c),
                LoginField::Otp => {}
            },
            KeyCode::Backspace => match self.focus {
                LoginField::Username => {
                    self.username.pop();
                }
                LoginField::Password => {
                    self.password.pop();
                }
                LoginField::Otp => {}
            },
            _ => {}
        }
        LoginAction::Continue
    }
}

fn login_step<B: SrsBackend>(
    login: &mut LoginState,
    backend: &mut B,
    mut draw: impl FnMut(&LoginState) -> Result<()>,
) -> Result<Option<Profile>> {
    if let Some(expected_len) = login.otp_length {
        let code = login.otp.trim().to_string();
        if code.len() != expected_len || !code.bytes().all(|b| b.is_ascii_digit()) {
            login.error = Some(format!("Enter the {expected_len}-digit SMS code."));
            return Ok(None);
        }
        login.otp.clear();
        login.busy = true;
        login.error = None;
        login.status = "Verifying SMS code…".into();
        draw(login)?;
        login.busy = false;
        match backend.verify(&code) {
            Ok(AuthStep::Ready(profile)) => return Ok(Some(profile)),
            Ok(AuthStep::Otp { length }) => {
                login.otp_length = Some(length);
                login.focus = LoginField::Otp;
                login.status = format!("Enter the {length}-digit SMS code sent to your phone.");
            }
            Err(e) => {
                login.error = Some(e.to_string());
                login.needs_restart = true;
            }
        }
        return Ok(None);
    }

    let username = login.username.trim().to_string();
    let mut password = std::mem::take(&mut login.password);
    if username.is_empty() || password.is_empty() {
        login.error = Some("Enter your Bilkent ID and password.".into());
        return Ok(None);
    }
    login.busy = true;
    login.error = None;
    login.status = "Signing in…".into();
    draw(login)?;
    let res = backend.start(&username, &password);
    password.clear();
    login.busy = false;

    match res {
        Ok(AuthStep::Ready(profile)) => Ok(Some(profile)),
        Ok(AuthStep::Otp { length }) => {
            login.otp_length = Some(length);
            login.focus = LoginField::Otp;
            login.status = format!("Enter the {length}-digit SMS code sent to your phone.");
            Ok(None)
        }
        Err(e) => {
            login.error = Some(e.to_string());
            login.needs_restart = true;
            Ok(None)
        }
    }
}

fn run_login<B: SrsBackend>(term: &mut DefaultTerminal, backend: &mut B) -> Result<Option<Profile>> {
    let mut login = LoginState::new();
    loop {
        term.draw(|f| login.draw(f))?;
        let Some(ev) = read_event()? else { continue };
        let Event::Key(k) = ev else { continue };
        match login.handle_key(k) {
            LoginAction::Quit => return Ok(None),
            LoginAction::Restart => {
                let _ = backend.reset();
                login.reset();
            }
            LoginAction::Submit => {
                if let Some(profile) = login_step(&mut login, backend, |l| {
                    term.draw(|f| l.draw(f))?;
                    Ok(())
                })? {
                    return Ok(Some(profile));
                }
            }
            LoginAction::Continue => {}
        }
    }
}

// ── Dashboard ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FocusPane {
    Main,
    Sidebar,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SidebarAction {
    Refresh,
    Logout,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DashAction {
    Continue,
    LoadTab(ViewKind, bool),
    Relogin,
    Quit,
}

struct ViewState {
    title: String,
    tables: Vec<TableData>,
    message: String,
    error: Option<String>,
    table_state: TableState,
    weekly_row: usize,
    weekly_col: usize,
}

impl ViewState {
    fn from_view(view: View, kind: ViewKind) -> Self {
        let raw_tables = if kind == ViewKind::Weekly {
            weekly_tables(&view.tables)
        } else {
            view.tables
        };
        let tables: Vec<TableData> = raw_tables
            .iter()
            .map(|t| prepare_table(t, kind))
            .collect();
        let mut table_state = TableState::default();
        if tables.first().is_some_and(|t| !t.rows.is_empty()) {
            table_state.select(Some(0));
        }
        Self {
            title: view.title,
            tables,
            message: view.message,
            error: None,
            table_state,
            weekly_row: 0,
            weekly_col: 1,
        }
    }

    fn from_error(kind: ViewKind, err: String) -> Self {
        Self {
            title: kind.title().into(),
            tables: Vec::new(),
            message: String::new(),
            error: Some(err),
            table_state: TableState::default(),
            weekly_row: 0,
            weekly_col: 0,
        }
    }
}

#[derive(Default, Clone)]
struct HitAreas {
    tabs: [(ViewKind, Rect); 3],
    refresh_btn: Rect,
    logout_btn: Rect,
    content_inner: Rect,
    weekly_grid: Option<(Rect, Vec<usize>, Vec<usize>)>, // (body_rect, col_widths, row_heights)
    list_rows: Vec<(usize, Rect)>,
}

struct Dashboard {
    profile: Profile,
    active_tab: ViewKind,
    focus: FocusPane,
    sidebar_action: SidebarAction,
    views: HashMap<ViewKind, ViewState>,
    expired: bool,
    status: String,
    status_error: bool,
    hits: HitAreas,
}

impl Dashboard {
    fn new(profile: Profile) -> Self {
        Self {
            profile,
            active_tab: ViewKind::Courses,
            focus: FocusPane::Main,
            sidebar_action: SidebarAction::Refresh,
            views: HashMap::new(),
            expired: false,
            status: String::new(),
            status_error: false,
            hits: HitAreas {
                tabs: [
                    (ViewKind::Courses, Rect::default()),
                    (ViewKind::Weekly, Rect::default()),
                    (ViewKind::Exams, Rect::default()),
                ],
                ..HitAreas::default()
            },
        }
    }

    fn apply_view_result(&mut self, kind: ViewKind, res: Result<View, ClientError>) {
        match res {
            Ok(view) => {
                self.views.insert(kind, ViewState::from_view(view, kind));
                self.status.clear();
                self.status_error = false;
            }
            Err(e) => {
                let msg = e.to_string();
                if e.is_session_expired() {
                    self.views.clear();
                    self.expired = true;
                    self.focus = FocusPane::Sidebar;
                    self.sidebar_action = SidebarAction::Logout;
                }
                self.views.insert(kind, ViewState::from_error(kind, msg.clone()));
                self.status = msg;
                self.status_error = true;
            }
        }
    }

    fn load_view<B: SrsBackend>(
        &mut self,
        backend: &mut B,
        kind: ViewKind,
        refresh: bool,
        mut draw: impl FnMut(&mut Dashboard) -> Result<()>,
    ) -> Result<()> {
        if !refresh && self.views.contains_key(&kind) {
            return Ok(());
        }
        self.status = format!("Loading {}…", kind.tab_label().to_lowercase());
        self.status_error = false;
        draw(self)?;
        let res = backend.view(kind);
        self.apply_view_result(kind, res);
        Ok(())
    }

    fn handle_key(&mut self, k: KeyEvent) -> DashAction {
        if is_quit_key(&k) || k.code == KeyCode::Char('q') {
            return DashAction::Quit;
        }
        match k.code {
            KeyCode::Char('1') => {
                self.active_tab = ViewKind::Courses;
                self.focus = FocusPane::Main;
                return DashAction::LoadTab(ViewKind::Courses, false);
            }
            KeyCode::Char('2') => {
                self.active_tab = ViewKind::Weekly;
                self.focus = FocusPane::Main;
                return DashAction::LoadTab(ViewKind::Weekly, false);
            }
            KeyCode::Char('3') => {
                self.active_tab = ViewKind::Exams;
                self.focus = FocusPane::Main;
                return DashAction::LoadTab(ViewKind::Exams, false);
            }
            KeyCode::Char('r') => {
                return DashAction::LoadTab(self.active_tab, true);
            }
            KeyCode::Char('l') => {
                return DashAction::Relogin;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    FocusPane::Main => FocusPane::Sidebar,
                    FocusPane::Sidebar => FocusPane::Main,
                };
                return DashAction::Continue;
            }
            _ => {}
        }

        if self.focus == FocusPane::Sidebar {
            match k.code {
                KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k') => {
                    self.sidebar_action = match self.sidebar_action {
                        SidebarAction::Refresh => SidebarAction::Logout,
                        SidebarAction::Logout => SidebarAction::Refresh,
                    };
                }
                KeyCode::Enter => {
                    return match self.sidebar_action {
                        SidebarAction::Refresh if !self.expired => {
                            DashAction::LoadTab(self.active_tab, true)
                        }
                        _ => DashAction::Relogin,
                    };
                }
                KeyCode::Right => self.focus = FocusPane::Main,
                _ => {}
            }
            return DashAction::Continue;
        }

        if self.expired && k.code == KeyCode::Enter {
            return DashAction::Relogin;
        }

        let Some(vs) = self.views.get_mut(&self.active_tab) else {
            return DashAction::Continue;
        };
        let Some(table) = vs.tables.first() else {
            return DashAction::Continue;
        };
        let row_count = table.rows.len();
        let col_count = table.columns.len();
        if row_count == 0 || col_count == 0 {
            return DashAction::Continue;
        }

        if self.active_tab == ViewKind::Weekly {
            match k.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    vs.weekly_row = (vs.weekly_row + 1).min(row_count - 1);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    vs.weekly_row = vs.weekly_row.saturating_sub(1);
                }
                KeyCode::Right => {
                    vs.weekly_col = (vs.weekly_col + 1).min(col_count - 1);
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    vs.weekly_col = vs.weekly_col.saturating_sub(1);
                }
                KeyCode::Home | KeyCode::Char('g') => {
                    vs.weekly_row = 0;
                }
                KeyCode::End | KeyCode::Char('G') => {
                    vs.weekly_row = row_count - 1;
                }
                _ => {}
            }
        } else {
            let cur = vs.table_state.selected().unwrap_or(0);
            match k.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    vs.table_state.select(Some((cur + 1).min(row_count - 1)));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    vs.table_state.select(Some(cur.saturating_sub(1)));
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    vs.table_state.select(Some((cur + 10).min(row_count - 1)));
                }
                KeyCode::PageUp => {
                    vs.table_state.select(Some(cur.saturating_sub(10)));
                }
                KeyCode::Home | KeyCode::Char('g') => {
                    vs.table_state.select(Some(0));
                }
                KeyCode::End | KeyCode::Char('G') => {
                    vs.table_state.select(Some(row_count - 1));
                }
                _ => {}
            }
        }
        DashAction::Continue
    }

    fn handle_mouse(&mut self, m: MouseEvent) -> DashAction {
        let pos = (m.column, m.row);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                for (kind, rect) in self.hits.tabs {
                    if contains(rect, pos) {
                        self.active_tab = kind;
                        self.focus = FocusPane::Main;
                        return DashAction::LoadTab(kind, false);
                    }
                }
                if contains(self.hits.refresh_btn, pos) {
                    self.focus = FocusPane::Sidebar;
                    self.sidebar_action = SidebarAction::Refresh;
                    return DashAction::LoadTab(self.active_tab, true);
                }
                if contains(self.hits.logout_btn, pos) {
                    return DashAction::Relogin;
                }
                if self.active_tab == ViewKind::Weekly
                    && let Some((grid_rect, ref col_widths, ref row_heights)) = self.hits.weekly_grid
                    && contains(grid_rect, pos)
                {
                    self.focus = FocusPane::Main;
                    let rel_x = (pos.0 - grid_rect.x) as usize;
                    let rel_y = (pos.1 - grid_rect.y) as usize;
                    let mut x = 0;
                    let mut clicked_col = None;
                    for (ci, &w) in col_widths.iter().enumerate() {
                        if rel_x >= x && rel_x < x + w {
                            // Ignore click directly on the `┃` column border.
                            if rel_x > x {
                                clicked_col = Some(ci);
                            }
                            break;
                        }
                        x += w;
                    }
                    let mut y = 0;
                    let mut clicked_row = None;
                    for (ri, &h) in row_heights.iter().enumerate() {
                        if rel_y >= y && rel_y < y + h {
                            clicked_row = Some(ri);
                            break;
                        }
                        y += h;
                    }
                    if let (Some(r), Some(c)) = (clicked_row, clicked_col)
                        && let Some(vs) = self.views.get_mut(&ViewKind::Weekly)
                    {
                        vs.weekly_row = r;
                        vs.weekly_col = c;
                    }
                } else if contains(self.hits.content_inner, pos) {
                    self.focus = FocusPane::Main;
                    for &(row_idx, rect) in &self.hits.list_rows {
                        if contains(rect, pos)
                            && let Some(vs) = self.views.get_mut(&self.active_tab)
                        {
                            vs.table_state.select(Some(row_idx));
                            break;
                        }
                    }
                }
            }
            MouseEventKind::ScrollDown => {
                if let Some(vs) = self.views.get_mut(&self.active_tab)
                    && let Some(table) = vs.tables.first()
                    && !table.rows.is_empty()
                {
                    if self.active_tab == ViewKind::Weekly {
                        vs.weekly_row = (vs.weekly_row + 1).min(table.rows.len() - 1);
                    } else {
                        let cur = vs.table_state.selected().unwrap_or(0);
                        vs.table_state.select(Some((cur + 1).min(table.rows.len() - 1)));
                    }
                }
            }
            MouseEventKind::ScrollUp => {
                if let Some(vs) = self.views.get_mut(&self.active_tab) {
                    if self.active_tab == ViewKind::Weekly {
                        vs.weekly_row = vs.weekly_row.saturating_sub(1);
                    } else {
                        let cur = vs.table_state.selected().unwrap_or(0);
                        vs.table_state.select(Some(cur.saturating_sub(1)));
                    }
                }
            }
            _ => {}
        }
        DashAction::Continue
    }

    fn draw(&mut self, f: &mut ratatui::Frame) {
        let [header, workspace, footer] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)])
                .areas(f.area());

        // Header
        let view_title = self
            .views
            .get(&self.active_tab)
            .map(|v| v.title.as_str())
            .unwrap_or_else(|| self.active_tab.title());
        f.render_widget(
            Line::from(vec![
                Span::styled(" STARS ", Style::new().fg(Color::Black).bg(ACCENT).bold()),
                Span::raw(format!("  {}  ", self.profile.name)),
                Span::styled(format!("·  {view_title}"), Style::new().dark_gray()),
            ]),
            header,
        );

        // Footer
        let foot = if !self.status.is_empty() {
            if self.status_error {
                Line::from(self.status.as_str()).red()
            } else {
                Line::from(self.status.as_str()).fg(ACCENT)
            }
        } else if self.expired {
            Line::from("Session expired · Enter/L sign in again · q quit").red()
        } else {
            Line::from("1-3 tab · Tab focus · ↑↓←→ move · r refresh · l logout · q quit").dark_gray()
        };
        f.render_widget(foot, footer);

        // Workspace: sidebar + main panel
        let sidebar_w = if workspace.width >= 100 { 30 } else { 24 };
        let [sidebar_area, main_area] =
            Layout::horizontal([Constraint::Length(sidebar_w), Constraint::Min(0)]).areas(workspace);

        self.draw_sidebar(f, sidebar_area);
        self.draw_main(f, main_area);
    }

    fn draw_sidebar(&mut self, f: &mut ratatui::Frame, area: Rect) {
        let active = self.focus == FocusPane::Sidebar;
        let block = Block::bordered()
            .title(" Profile ")
            .border_style(Style::new().fg(if active { ACCENT } else { BORDER_DIM }));
        let inner = block.inner(area);
        f.render_widget(block, area);

        let [details_area, actions_area] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(inner);

        let mut lines: Vec<Line> = vec![
            Line::from("ACADEMIC PROFILE").dark_gray(),
            Line::from(self.profile.name.clone()).bold(),
        ];
        if !self.profile.department.is_empty() {
            lines.push(Line::from(self.profile.department.clone()).fg(Color::Gray));
        }
        lines.push(Line::default());
        lines.push(Line::from("CGPA").dark_gray());
        lines.push(Line::from(Span::styled(
            self.profile.cgpa.clone(),
            Style::new().fg(ACCENT).bold(),
        )));

        for (label, value) in [
            ("Standing", self.profile.standing.as_str()),
            ("Class", self.profile.year.as_str()),
            ("Email", self.profile.email.as_str()),
            ("Phone", self.profile.phone.as_str()),
        ] {
            lines.push(Line::default());
            lines.push(Line::from(label).dark_gray());
            let disp = if value.is_empty() { "Not available" } else { value };
            let line = Line::from(disp.to_string());
            lines.push(if value.is_empty() { line.dark_gray() } else { line });
        }
        lines.push(Line::default());
        lines.push(Line::from("Session in memory").dark_gray());
        lines.push(Line::from("Read-only workspace").dark_gray());

        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), details_area);

        // Compact 1-line sidebar actions
        let [sep_row, refresh_row, logout_row] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(actions_area);

        f.render_widget(
            Paragraph::new("─".repeat(sep_row.width as usize)).dark_gray(),
            sep_row,
        );

        let refresh_style = if active && self.sidebar_action == SidebarAction::Refresh {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::new().fg(ACCENT)
        };
        let logout_style = if active && self.sidebar_action == SidebarAction::Logout {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::new().fg(ACCENT)
        };

        f.render_widget(Paragraph::new("Refresh [r]").style(refresh_style), refresh_row);
        f.render_widget(Paragraph::new("Logout  [l]").style(logout_style), logout_row);
        self.hits.refresh_btn = refresh_row;
        self.hits.logout_btn = logout_row;
    }

    fn draw_main(&mut self, f: &mut ratatui::Frame, area: Rect) {
        let [tabs_area, body_area] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);

        // Tabs bar
        let mut tab_spans: Vec<Span> = Vec::new();
        let mut x = tabs_area.x;
        for (idx, kind) in ViewKind::ALL.iter().copied().enumerate() {
            let text = format!(" {} {} ", idx + 1, kind.tab_label());
            let w = text.width() as u16;
            self.hits.tabs[idx] = (kind, Rect::new(x, tabs_area.y, w, 1));
            x = x.saturating_add(w + 1);
            let style = if kind == self.active_tab {
                Style::new().fg(Color::Black).bg(ACCENT).bold()
            } else {
                Style::new().fg(Color::Gray)
            };
            tab_spans.push(Span::styled(text, style));
            tab_spans.push(Span::raw(" "));
        }
        f.render_widget(Line::from(tab_spans), tabs_area);

        let active = self.focus == FocusPane::Main;
        let block = Block::bordered()
            .border_style(Style::new().fg(if active { ACCENT } else { BORDER_DIM }));
        let inner = block.inner(body_area);
        f.render_widget(block, body_area);

        self.hits.content_inner = inner;
        self.hits.weekly_grid = None;
        self.hits.list_rows.clear();

        let Some(vs) = self.views.get_mut(&self.active_tab) else {
            f.render_widget(
                Paragraph::new("Loading…").fg(ACCENT).centered(),
                centered(inner, inner.width, 1),
            );
            return;
        };

        if let Some(err) = &vs.error {
            f.render_widget(Paragraph::new(err.as_str()).red().wrap(Wrap { trim: true }), inner);
            return;
        }

        if vs.tables.is_empty() {
            let msg = if vs.message.is_empty() {
                "No data available."
            } else {
                vs.message.as_str()
            };
            f.render_widget(Paragraph::new(msg).fg(Color::Gray).wrap(Wrap { trim: true }), inner);
            return;
        }

        if self.active_tab == ViewKind::Weekly {
            let grid_info = draw_weekly_grid(f, inner, vs);
            self.hits.weekly_grid = grid_info;
        } else {
            let row_hits = draw_data_tables(f, inner, vs, self.active_tab);
            self.hits.list_rows = row_hits;
        }
    }
}

fn draw_data_tables(
    f: &mut ratatui::Frame,
    area: Rect,
    vs: &mut ViewState,
    kind: ViewKind,
) -> Vec<(usize, Rect)> {
    let mut row_hits = Vec::new();
    if area.height == 0 || area.width < 6 {
        return row_hits;
    }

    // Show optional status/title header line above the first table if present.
    let (title_area, tables_area) = if !vs.title.is_empty() && area.height > 4 {
        let [t, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        (Some(t), rest)
    } else {
        (None, area)
    };
    if let Some(t) = title_area {
        let heading = if !vs.message.is_empty() {
            vs.message.as_str()
        } else {
            vs.title.as_str()
        };
        f.render_widget(Paragraph::new(heading).fg(ACCENT).bold(), t);
    }

    let table_count = vs.tables.len();
    let per_table: Vec<Constraint> = if table_count <= 1 {
        vec![Constraint::Min(0)]
    } else {
        (0..table_count).map(|_| Constraint::Ratio(1, table_count as u32)).collect()
    };
    let slots = Layout::vertical(per_table).split(tables_area);

    for (ti, (table, slot)) in vs.tables.iter().zip(slots.iter()).enumerate() {
        let area = *slot;
        if area.height < 2 || table.columns.is_empty() {
            continue;
        }
        let col_spacing = 2usize;
        let widths = compute_column_widths(table, kind, area.width as usize, col_spacing);
        let constraints: Vec<Constraint> = widths.iter().map(|&w| Constraint::Length(w as u16)).collect();

        let header_wrapped: Vec<Vec<String>> = table
            .columns
            .iter()
            .zip(&widths)
            .map(|(col, &w)| wrap_cell(col, w))
            .collect();
        let header_h = header_wrapped.iter().map(Vec::len).max().unwrap_or(1) as u16;
        let header = Row::new(
            header_wrapped
                .into_iter()
                .map(|lines| Text::from(lines.into_iter().map(Line::from).collect::<Vec<_>>())),
        )
        .height(header_h)
        .style(Style::new().fg(ACCENT).bold());

        let mut row_heights = Vec::with_capacity(table.rows.len());
        let rows: Vec<Row> = table
            .rows
            .iter()
            .map(|row| {
                let wrapped: Vec<Vec<String>> = widths
                    .iter()
                    .enumerate()
                    .map(|(ci, &w)| wrap_cell(row.get(ci).map(String::as_str).unwrap_or(""), w))
                    .collect();
                let h = wrapped.iter().map(Vec::len).max().unwrap_or(1) as u16;
                row_heights.push(h);
                Row::new(
                    wrapped
                        .into_iter()
                        .map(|lines| Text::from(lines.into_iter().map(Line::from).collect::<Vec<_>>())),
                )
                .height(h)
            })
            .collect();

        let widget = Table::new(rows, constraints)
            .header(header)
            .column_spacing(col_spacing as u16)
            .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));

        if ti == 0 {
            f.render_stateful_widget(widget, area, &mut vs.table_state);
            // Record hit rects for visible rows starting from the current scroll offset.
            let offset = vs.table_state.offset();
            let mut y = area.y.saturating_add(header_h);
            for (idx, &h) in row_heights.iter().enumerate().skip(offset) {
                if y >= area.y + area.height {
                    break;
                }
                let vis_h = h.min((area.y + area.height).saturating_sub(y));
                row_hits.push((idx, Rect::new(area.x, y, area.width, vis_h)));
                y = y.saturating_add(h);
            }
        } else {
            f.render_widget(widget, area);
        }
    }

    row_hits
}

/// Renders the weekly timetable fitted to the exact available height without vertical scrollbars.
fn draw_weekly_grid(
    f: &mut ratatui::Frame,
    area: Rect,
    vs: &mut ViewState,
) -> Option<(Rect, Vec<usize>, Vec<usize>)> {
    let table = vs.tables.first()?;
    let col_count = table.columns.len();
    let row_count = table.rows.len();
    if col_count == 0 || row_count == 0 || area.height < 3 || area.width < col_count as u16 * 3 {
        return None;
    }

    vs.weekly_row = vs.weekly_row.min(row_count - 1);
    vs.weekly_col = vs.weekly_col.min(col_count - 1);

    let [header_area, body_area, detail_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);

    let widths = compute_column_widths(table, ViewKind::Weekly, area.width as usize, 0);

    // Column headers
    let mut hx = header_area.x;
    for (ci, (col, &w)) in table.columns.iter().zip(&widths).enumerate() {
        let cell_rect = Rect::new(hx, header_area.y, w as u16, 1);
        let label = if w >= 3 {
            format!("  {}", short_day_label(col, w.saturating_sub(2)))
        } else {
            short_day_label(col, w)
        };
        let style = if ci == vs.weekly_col {
            Style::new().fg(ACCENT).bold()
        } else {
            Style::new().fg(Color::Gray).bold()
        };
        f.render_widget(Paragraph::new(label).style(style), cell_rect);
        hx = hx.saturating_add(w as u16);
    }

    // Body rows fitted to exact height
    let body_h = body_area.height as usize;
    let row_heights: Vec<usize> = (0..row_count)
        .map(|ri| (body_h / row_count + usize::from(ri < body_h % row_count)).max(1))
        .collect();

    let mut y = body_area.y;
    for (ri, (row, &rh)) in table.rows.iter().zip(&row_heights).enumerate() {
        if y >= body_area.y + body_area.height {
            break;
        }
        let avail_rh = rh.min((body_area.y + body_area.height - y) as usize);
        let has_sep = avail_rh > 1 && ri + 1 < row_count;
        let content_h = avail_rh - usize::from(has_sep);

        let mut x = body_area.x;
        for (ci, &w) in widths.iter().enumerate() {
            let value = row.get(ci).map(String::as_str).unwrap_or("");
            let inner_w = w.saturating_sub(2).max(1);
            let mut wrapped = wrap_cell(value, inner_w);
            if wrapped.len() > content_h {
                wrapped.truncate(content_h);
                if let Some(last) = wrapped.last_mut() {
                    *last = truncate_ellipsis(last, inner_w);
                }
            }
            let top_pad = content_h.saturating_sub(wrapped.len()) / 2;
            let selected = ri == vs.weekly_row && ci == vs.weekly_col;
            let occupied = is_occupied_slot(value);

            let cell_style = if selected {
                Style::new().fg(Color::White).bg(SELECTED_BG).bold()
            } else if occupied {
                Style::new().fg(Color::White).bg(OCCUPIED_BG)
            } else {
                Style::new().fg(Color::Gray)
            };

            let mut lines: Vec<Line> = Vec::with_capacity(avail_rh);
            for ly in 0..avail_rh {
                let border_span = Span::styled("┃", Style::new().fg(BORDER_DIM));
                if has_sep && ly == avail_rh - 1 {
                    let sep = format!(" {}", "─".repeat(w.saturating_sub(2)));
                    lines.push(Line::from(vec![
                        border_span,
                        Span::styled(sep, Style::new().fg(BORDER_DIM)),
                    ]));
                    continue;
                }
                let text_line = if ly >= top_pad && ly - top_pad < wrapped.len() {
                    &wrapped[ly - top_pad]
                } else {
                    ""
                };
                let pad_right = w.saturating_sub(2 + text_line.width());
                let body_str = format!(" {text_line}{}", " ".repeat(pad_right));
                lines.push(Line::from(vec![
                    border_span,
                    Span::styled(body_str, cell_style),
                ]));
            }

            let cell_rect = Rect::new(x, y, w as u16, avail_rh as u16);
            f.render_widget(Paragraph::new(lines), cell_rect);
            x = x.saturating_add(w as u16);
        }
        y = y.saturating_add(avail_rh as u16);
    }

    // Selected cell detail bar
    let time_val = table
        .rows
        .get(vs.weekly_row)
        .and_then(|r| r.first())
        .map(String::as_str)
        .unwrap_or("");
    let col_name = table.columns.get(vs.weekly_col).map(String::as_str).unwrap_or("");
    let cell_val = table
        .rows
        .get(vs.weekly_row)
        .and_then(|r| r.get(vs.weekly_col))
        .map(String::as_str)
        .unwrap_or("");
    let detail = if cell_val.is_empty() {
        format!("{col_name} · {time_val} · (empty)")
    } else if vs.weekly_col == 0 {
        format!("{col_name}: {cell_val}")
    } else {
        format!("{col_name} · {time_val} · {cell_val}")
    };
    f.render_widget(
        Paragraph::new(truncate_ellipsis(&detail, detail_area.width as usize)).fg(ACCENT),
        detail_area,
    );

    Some((body_area, widths, row_heights))
}

fn contains(rect: Rect, (x, y): (u16, u16)) -> bool {
    rect.width > 0
        && rect.height > 0
        && x >= rect.x
        && x < rect.x + rect.width
        && y >= rect.y
        && y < rect.y + rect.height
}

// ── Entry ───────────────────────────────────────────────────────────────────

fn read_event() -> Result<Option<Event>> {
    match event::read()? {
        Event::Key(k) if k.kind == KeyEventKind::Press => Ok(Some(Event::Key(k))),
        Event::Mouse(m) => Ok(Some(Event::Mouse(m))),
        Event::Resize(w, h) => Ok(Some(Event::Resize(w, h))),
        _ => Ok(None),
    }
}

fn is_quit_key(k: &KeyEvent) -> bool {
    k.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(k.code, KeyCode::Char('c' | 'q'))
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let [v] = Layout::vertical([Constraint::Length(h.min(area.height))])
        .flex(Flex::Center)
        .areas(area);
    let [r] = Layout::horizontal([Constraint::Length(w.min(area.width))])
        .flex(Flex::Center)
        .areas(v);
    r
}

pub fn run(term: &mut DefaultTerminal) -> Result<()> {
    let _mouse = MouseGuard::enable()?;
    let mut backend = StarsClient::new()?;
    run_with_backend(term, &mut backend)
}

pub fn run_with_backend<B: SrsBackend>(term: &mut DefaultTerminal, backend: &mut B) -> Result<()> {
    loop {
        let Some(profile) = run_login(term, backend)? else {
            return Ok(());
        };
        let mut dash = Dashboard::new(profile);
        dash.load_view(backend, ViewKind::Courses, false, |d| {
            term.draw(|f| d.draw(f))?;
            Ok(())
        })?;

        let relogin = loop {
            term.draw(|f| dash.draw(f))?;
            let Some(ev) = read_event()? else { continue };
            let action = match ev {
                Event::Key(k) => dash.handle_key(k),
                Event::Mouse(m) => dash.handle_mouse(m),
                Event::Resize(_, _) => DashAction::Continue,
                _ => DashAction::Continue,
            };
            match action {
                DashAction::Quit => break false,
                DashAction::Relogin => break true,
                DashAction::LoadTab(kind, refresh) => {
                    dash.load_view(backend, kind, refresh, |d| {
                        term.draw(|f| d.draw(f))?;
                        Ok(())
                    })?;
                }
                DashAction::Continue => {}
            }
        };

        let _ = backend.reset();
        if !relogin {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    fn sample_profile() -> Profile {
        Profile {
            name: "Example Deniz Örnek".into(),
            cgpa: "2.75".into(),
            department: "TEST".into(),
            standing: "Good standing".into(),
            year: "2".into(),
            email: "example@example.invalid".into(),
            phone: String::new(),
        }
    }

    struct FakeBackend {
        fail_start: Option<String>,
        expire_weekly: bool,
        calls: Vec<&'static str>,
        reset_count: usize,
        weekly_view: Option<View>,
        exams_view: Option<View>,
    }

    impl FakeBackend {
        fn new() -> Self {
            Self {
                fail_start: None,
                expire_weekly: false,
                calls: Vec::new(),
                reset_count: 0,
                weekly_view: None,
                exams_view: None,
            }
        }
    }

    impl SrsBackend for FakeBackend {
        fn start(&mut self, _username: &str, _password: &str) -> Result<AuthStep, ClientError> {
            self.calls.push("start");
            if let Some(err) = &self.fail_start {
                return Err(ClientError::Message(err.clone()));
            }
            Ok(AuthStep::Otp { length: 5 })
        }

        fn verify(&mut self, _code: &str) -> Result<AuthStep, ClientError> {
            self.calls.push("verify");
            Ok(AuthStep::Ready(sample_profile()))
        }

        fn view(&mut self, kind: ViewKind) -> Result<View, ClientError> {
            self.calls.push(match kind {
                ViewKind::Courses => "courses",
                ViewKind::Weekly => "weekly",
                ViewKind::Exams => "exams",
            });
            if kind == ViewKind::Weekly && self.expire_weekly {
                return Err(ClientError::SessionExpired(
                    "Your session expired. Sign in again.".into(),
                ));
            }
            if kind == ViewKind::Weekly
                && let Some(v) = &self.weekly_view
            {
                return Ok(v.clone());
            }
            if kind == ViewKind::Exams
                && let Some(v) = &self.exams_view
            {
                return Ok(v.clone());
            }
            Ok(View {
                title: kind.title().into(),
                tables: vec![TableData {
                    title: "Fictional academic data".into(),
                    columns: vec!["Time".into(), "Monday".into(), "Tuesday".into()],
                    rows: (0..15)
                        .map(|i| vec![format!("{i:02}:30"), "TEST 201 · Room A".into(), "TEST 202".into()])
                        .collect(),
                }],
                message: String::new(),
            })
        }

        fn reset(&mut self) -> Result<(), ClientError> {
            self.reset_count += 1;
            Ok(())
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn buffer_text(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn login_otp_flow_and_secret_clearing() {
        let mut backend = FakeBackend::new();
        let mut login = LoginState::new();
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();

        for c in "22001234".chars() {
            login.handle_key(key(KeyCode::Char(c)));
        }
        assert_eq!(login.handle_key(key(KeyCode::Enter)), LoginAction::Continue);
        assert_eq!(login.focus, LoginField::Password);

        for c in "secret-pass".chars() {
            login.handle_key(key(KeyCode::Char(c)));
        }
        assert_eq!(login.handle_key(key(KeyCode::Enter)), LoginAction::Submit);

        let res = login_step(&mut login, &mut backend, |l| {
            term.draw(|f| l.draw(f))?;
            Ok(())
        })
        .unwrap();
        assert!(res.is_none());
        assert!(login.password.is_empty());
        assert_eq!(login.otp_length, Some(5));
        assert_eq!(login.focus, LoginField::Otp);

        for c in "12345".chars() {
            login.handle_key(key(KeyCode::Char(c)));
        }
        assert_eq!(login.handle_key(key(KeyCode::Enter)), LoginAction::Submit);

        let profile = login_step(&mut login, &mut backend, |l| {
            term.draw(|f| l.draw(f))?;
            Ok(())
        })
        .unwrap()
        .expect("should return profile");
        assert!(login.otp.is_empty());
        assert_eq!(profile.name, "Example Deniz Örnek");
    }

    #[test]
    fn auth_error_stays_in_login_and_restarts() {
        let mut backend = FakeBackend::new();
        backend.fail_start = Some("Authentication rejected.".into());
        let mut login = LoginState::new();
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        login.username = "22001234".into();
        login.password = "wrong".into();

        let res = login_step(&mut login, &mut backend, |l| {
            term.draw(|f| l.draw(f))?;
            Ok(())
        })
        .unwrap();
        assert!(res.is_none());
        assert!(login.needs_restart);
        assert!(login.error.as_deref().unwrap().contains("rejected"));
        term.draw(|f| login.draw(f)).unwrap();
        assert!(buffer_text(&term).contains("rejected"));

        assert_eq!(login.handle_key(key(KeyCode::Char('r'))), LoginAction::Restart);
        login.reset();
        assert!(!login.needs_restart);
        assert_eq!(login.focus, LoginField::Username);
    }

    #[test]
    fn dashboard_tabs_refresh_expiry_and_weekly_layout() {
        let mut backend = FakeBackend::new();
        backend.weekly_view = Some(View {
            title: "Weekly schedule".into(),
            tables: vec![TableData {
                title: "Weekly".into(),
                columns: vec!["Time".into(), "Monday".into(), "Tuesday".into()],
                rows: vec![
                    vec!["09:30".into(), "TEST 201 Room A".into(), "(Spare Hour)".into()],
                    vec!["17:30".into(), "".into(), "TEST 202".into()],
                    vec!["18:30".into(), "Late".into(), "".into()],
                ],
            }],
            message: String::new(),
        });
        let rooms = (0..6)
            .map(|i| format!("Building-{i} Room-123"))
            .collect::<Vec<_>>()
            .join(", ");
        backend.exams_view = Some(View {
            title: "Scheduled exams".into(),
            tables: vec![TableData {
                title: "Exams".into(),
                columns: vec!["Course".into(), "Date".into(), "Classrooms".into()],
                rows: vec![vec!["TEST 201".into(), "2030-01-15".into(), rooms]],
            }],
            message: String::new(),
        });

        let mut dash = Dashboard::new(sample_profile());
        let mut term = Terminal::new(TestBackend::new(120, 38)).unwrap();

        dash.load_view(&mut backend, ViewKind::Courses, false, |d| {
            term.draw(|f| d.draw(f))?;
            Ok(())
        })
        .unwrap();
        term.draw(|f| dash.draw(f)).unwrap();
        let out = buffer_text(&term);
        assert!(out.contains("Example Deniz Örnek"));
        assert!(out.contains("2.75"));

        // Switch to Weekly tab via '2'
        assert_eq!(
            dash.handle_key(key(KeyCode::Char('2'))),
            DashAction::LoadTab(ViewKind::Weekly, false)
        );
        dash.load_view(&mut backend, ViewKind::Weekly, false, |d| {
            term.draw(|f| d.draw(f))?;
            Ok(())
        })
        .unwrap();
        term.draw(|f| dash.draw(f)).unwrap();
        let out = buffer_text(&term);
        assert!(out.contains("TEST 201"));
        assert!(out.contains("(S)"));
        assert!(out.contains("17:30"));
        assert!(!out.contains("18:30"));

        // Switch to Exams tab via '3' and verify wrapped classrooms + refresh
        assert_eq!(
            dash.handle_key(key(KeyCode::Char('3'))),
            DashAction::LoadTab(ViewKind::Exams, false)
        );
        dash.load_view(&mut backend, ViewKind::Exams, false, |d| {
            term.draw(|f| d.draw(f))?;
            Ok(())
        })
        .unwrap();
        term.draw(|f| dash.draw(f)).unwrap();
        let out = buffer_text(&term);
        assert!(out.contains("Building-0"));
        assert!(out.contains("Building-5"));

        assert_eq!(
            dash.handle_key(key(KeyCode::Char('r'))),
            DashAction::LoadTab(ViewKind::Exams, true)
        );
        dash.load_view(&mut backend, ViewKind::Exams, true, |d| {
            term.draw(|f| d.draw(f))?;
            Ok(())
        })
        .unwrap();
        assert_eq!(backend.calls.iter().filter(|&&c| c == "exams").count(), 2);

        // Session expiry clears cached tables and prompts relogin
        backend.expire_weekly = true;
        dash.load_view(&mut backend, ViewKind::Weekly, true, |d| {
            term.draw(|f| d.draw(f))?;
            Ok(())
        })
        .unwrap();
        assert!(dash.expired);
        assert!(!dash.views.contains_key(&ViewKind::Courses));
        assert_eq!(dash.handle_key(key(KeyCode::Enter)), DashAction::Relogin);
    }
}
