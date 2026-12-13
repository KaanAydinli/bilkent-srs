//! HTTP client, strict redirect/host checks, and HTML parsers for Bilkent STARS/SRS.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, Write};
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use url::Url;

pub const START_URL: &str = "https://stars.bilkent.edu.tr/srs/";
pub const ALLOWED_HOSTS: &[&str] = &["signin.bilkent.edu.tr", "stars.bilkent.edu.tr"];
pub const TIMEOUT_SECS: u64 = 25;
const USER_AGENT: &str = "Mozilla/5.0 STARS-CLI/0.3";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    SessionExpired(String),
    Network(String),
    Message(String),
}

impl ClientError {
    pub fn is_session_expired(&self) -> bool {
        matches!(self, ClientError::SessionExpired(_))
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::SessionExpired(m)
            | ClientError::Network(m)
            | ClientError::Message(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ClientError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub cgpa: String,
    pub department: String,
    pub standing: String,
    pub year: String,
    pub email: String,
    pub phone: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableData {
    pub title: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub title: String,
    pub tables: Vec<TableData>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ViewKind {
    #[default]
    Courses,
    Weekly,
    Exams,
}

impl ViewKind {
    pub const ALL: [ViewKind; 3] = [ViewKind::Courses, ViewKind::Weekly, ViewKind::Exams];

    pub fn path(self) -> &'static str {
        match self {
            ViewKind::Courses => "ajax/home.php",
            ViewKind::Weekly => "/srs-v2/schedule/index/weekly",
            ViewKind::Exams => "ajax/exam/index.php",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            ViewKind::Courses => "Current courses",
            ViewKind::Weekly => "Weekly schedule",
            ViewKind::Exams => "Scheduled exams",
        }
    }

    pub fn tab_label(self) -> &'static str {
        match self {
            ViewKind::Courses => "Courses",
            ViewKind::Weekly => "Weekly schedule",
            ViewKind::Exams => "Scheduled exams",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthStep {
    Otp { length: usize },
    Ready(Profile),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    Otp,
    Password,
    Username,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub url: Url,
    pub status: u16,
    pub content_type: String,
    pub location: Option<String>,
    pub body: String,
}

pub trait Transport {
    fn send(
        &mut self,
        method: HttpMethod,
        url: &Url,
        form: Option<&[(String, String)]>,
        headers: &[(&str, String)],
    ) -> Result<HttpResponse, ClientError>;
}

pub struct ReqwestTransport {
    client: reqwest::blocking::Client,
}

impl ReqwestTransport {
    pub fn new() -> Result<Self, ClientError> {
        let client = reqwest::blocking::Client::builder()
            .cookie_store(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(TIMEOUT_SECS))
            .user_agent(USER_AGENT)
            .build()
            .map_err(|e| ClientError::Network(format!("HTTP client init failed: {e}")))?;
        Ok(Self { client })
    }
}

impl Transport for ReqwestTransport {
    fn send(
        &mut self,
        method: HttpMethod,
        url: &Url,
        form: Option<&[(String, String)]>,
        headers: &[(&str, String)],
    ) -> Result<HttpResponse, ClientError> {
        let mut req = match method {
            HttpMethod::Get => self.client.get(url.as_str()),
            HttpMethod::Post => self.client.post(url.as_str()),
        };
        for (k, v) in headers {
            req = req.header(*k, v.as_str());
        }
        if let Some(fields) = form {
            req = req.form(fields);
        }
        let resp = req
            .send()
            .map_err(|e| ClientError::Network(format!("Network request failed: {e}")))?;
        let status = resp.status().as_u16();
        let final_url = resp.url().clone();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let body = resp
            .text()
            .map_err(|e| ClientError::Network(format!("Failed reading response body: {e}")))?;
        Ok(HttpResponse { url: final_url, status, content_type, location, body })
    }
}

pub fn safe_url(raw: &str) -> Result<Url, ClientError> {
    let parsed = Url::parse(raw)
        .map_err(|_| ClientError::Message("Unexpected URL (request blocked).".into()))?;
    check_safe_url(&parsed)?;
    Ok(parsed)
}

pub fn check_safe_url(parsed: &Url) -> Result<(), ClientError> {
    let host_ok = parsed.host_str().is_some_and(|h| ALLOWED_HOSTS.contains(&h));
    let port_ok = matches!(parsed.port(), None | Some(443));
    if parsed.scheme() != "https"
        || !host_ok
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !port_ok
    {
        return Err(ClientError::Message("Unexpected URL (request blocked).".into()));
    }
    Ok(())
}

pub fn safe_request<T: Transport>(
    transport: &mut T,
    mut method: HttpMethod,
    initial_url: &str,
    mut form: Option<Vec<(String, String)>>,
    mut headers: Vec<(&str, String)>,
) -> Result<HttpResponse, ClientError> {
    let mut url = safe_url(initial_url)?;
    for _ in 0..10 {
        check_safe_url(&url)?;
        let resp = transport.send(method, &url, form.as_deref(), &headers)?;
        if resp.status >= 400 {
            return Err(ClientError::Network(format!("HTTP error {}", resp.status)));
        }
        if !matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            check_safe_url(&resp.url)?;
            return Ok(resp);
        }
        let loc = resp
            .location
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ClientError::Message("Redirect destination is missing.".into()))?;
        let target = url
            .join(loc)
            .map_err(|_| ClientError::Message("Unexpected URL (request blocked).".into()))?;
        check_safe_url(&target)?;
        if resp.status == 303 || (matches!(resp.status, 301 | 302) && method == HttpMethod::Post) {
            method = HttpMethod::Get;
            form = None;
        } else if method == HttpMethod::Post && target.host_str() != url.host_str() {
            return Err(ClientError::Message("Cross-origin form forwarding was blocked.".into()));
        }
        headers.clear();
        url = target;
    }
    Err(ClientError::Message("Too many redirects.".into()))
}

fn sel(css: &str) -> Selector {
    Selector::parse(css).expect("valid static CSS selector")
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn element_text(el: ElementRef<'_>) -> String {
    let mut buf = String::new();
    for piece in el.text() {
        if !buf.is_empty() {
            buf.push(' ');
        }
        buf.push_str(piece);
    }
    normalize_ws(&buf)
}

fn element_text_excluding(el: ElementRef<'_>, excluded: &[&str]) -> String {
    fn walk(el: ElementRef<'_>, excluded: &[&str], buf: &mut String) {
        if excluded
            .iter()
            .any(|x| x.eq_ignore_ascii_case(el.value().name()))
        {
            return;
        }
        for child in el.children() {
            match child.value() {
                Node::Text(t) => {
                    if !buf.is_empty() {
                        buf.push(' ');
                    }
                    buf.push_str(&t.text);
                }
                Node::Element(_) => {
                    if let Some(child_el) = ElementRef::wrap(child) {
                        walk(child_el, excluded, buf);
                    }
                }
                _ => {}
            }
        }
    }
    let mut buf = String::new();
    walk(el, excluded, &mut buf);
    normalize_ws(&buf)
}

pub fn form_kind<'a>(doc: &'a Html) -> Option<(FormKind, ElementRef<'a>)> {
    let forms: Vec<_> = doc.select(&sel("form")).collect();
    let code_sel = sel(r#"input[name="code"]"#);
    let pin_sel = sel("[data-pin-input]");
    let otc_sel = sel(r#"input[autocomplete="one-time-code"]"#);
    let pass_sel = sel(r#"input[type="password"]"#);
    let user_sel = sel(r#"input[name="username"], input[name="email"], input[name="identifier"]"#);

    for &form in &forms {
        if form.select(&code_sel).next().is_some()
            && (form.select(&pin_sel).next().is_some() || form.select(&otc_sel).next().is_some())
        {
            return Some((FormKind::Otp, form));
        }
    }
    for &form in &forms {
        if form.select(&pass_sel).next().is_some() {
            return Some((FormKind::Password, form));
        }
    }
    for &form in &forms {
        if form.select(&user_sel).next().is_some() {
            return Some((FormKind::Username, form));
        }
    }
    None
}

pub fn form_fields(form: ElementRef<'_>) -> Vec<(String, String)> {
    let mut data: Vec<(String, String)> = Vec::new();
    for field in form.select(&sel("input[name]")) {
        let el = field.value();
        if el.attr("disabled").is_some() {
            continue;
        }
        let kind = el.attr("type").unwrap_or("text").to_ascii_lowercase();
        if matches!(kind.as_str(), "button" | "submit" | "reset" | "file" | "image") {
            continue;
        }
        if matches!(kind.as_str(), "checkbox" | "radio") && el.attr("checked").is_none() {
            continue;
        }
        let Some(name) = el.attr("name") else { continue };
        let value = el.attr("value").unwrap_or("").to_string();
        set_field(&mut data, name, value);
    }
    data
}

fn set_field(fields: &mut Vec<(String, String)>, name: &str, value: String) {
    if let Some((_, existing)) = fields.iter_mut().find(|(k, _)| k == name) {
        *existing = value;
    } else {
        fields.push((name.to_string(), value));
    }
}

fn user_field_name(form: ElementRef<'_>) -> Option<String> {
    let s = sel(
        r#"input[name="username"], input[name="email"], input[name="identifier"], input[autocomplete="username"]"#,
    );
    form.select(&s)
        .next()
        .and_then(|el| el.value().attr("name"))
        .map(ToString::to_string)
}

fn password_field_name(form: ElementRef<'_>) -> Option<String> {
    form.select(&sel(r#"input[type="password"]"#))
        .next()
        .and_then(|el| el.value().attr("name"))
        .map(ToString::to_string)
}

fn otp_pin_length(form: ElementRef<'_>) -> usize {
    let count = form.select(&sel(r#"[data-pin-input] input[type="text"]"#)).count();
    if count == 0 { 5 } else { count }
}

pub fn extract_server_error(doc: &Html) -> Option<String> {
    let s = sel(r#"[role="alert"], .bk-form-error, .alert-error, .kc-feedback-text, #input-error"#);
    let msg = doc.select(&s).next().map(element_text)?;
    if msg.is_empty() {
        return None;
    }
    Some(msg.chars().take(250).collect())
}

pub fn is_logged_in(url: &Url) -> bool {
    url.host_str() == Some("stars.bilkent.edu.tr")
        && (url.path() == "/srs" || url.path().starts_with("/srs/"))
        && !url.path().contains("keycloak")
}

fn submit_form<T: Transport>(
    transport: &mut T,
    response: &HttpResponse,
    form: ElementRef<'_>,
    fields: Vec<(String, String)>,
) -> Result<HttpResponse, ClientError> {
    let raw_action = form.value().attr("action").filter(|s| !s.is_empty());
    let action = match raw_action {
        Some(a) => response
            .url
            .join(a)
            .map_err(|_| ClientError::Message("Unexpected URL (request blocked).".into()))?,
        None => response.url.clone(),
    };
    check_safe_url(&action)?;
    let method = form.value().attr("method").unwrap_or("get");
    if !method.eq_ignore_ascii_case("post") {
        return Err(ClientError::Message("Unexpected form method: expected POST.".into()));
    }
    let origin = match response.url.port() {
        Some(p) => format!("{}://{}:{}", response.url.scheme(), response.url.host_str().unwrap_or(""), p),
        None => format!("{}://{}", response.url.scheme(), response.url.host_str().unwrap_or("")),
    };
    let headers = vec![("Referer", response.url.to_string()), ("Origin", origin)];
    safe_request(transport, HttpMethod::Post, action.as_str(), Some(fields), headers)
}

fn find_academic_status(doc: &Html) -> Option<ElementRef<'_>> {
    let fieldset_sel = sel("fieldset");
    let legend_sel = sel("legend");
    doc.select(&fieldset_sel).find(|fs| {
        fs.select(&legend_sel)
            .next()
            .is_some_and(|l| element_text(l) == "Academic Status")
    })
}

fn nearest_ancestor_tag<'a>(el: ElementRef<'a>, tag: &str) -> Option<ElementRef<'a>> {
    let mut cur = el.parent();
    while let Some(node) = cur {
        if let Some(parent_el) = ElementRef::wrap(node)
            && parent_el.value().name().eq_ignore_ascii_case(tag)
        {
            return Some(parent_el);
        }
        cur = node.parent();
    }
    None
}

fn direct_child_elements<'a>(el: ElementRef<'a>, tags: &[&str]) -> Vec<ElementRef<'a>> {
    el.children()
        .filter_map(ElementRef::wrap)
        .filter(|child| tags.iter().any(|t| child.value().name().eq_ignore_ascii_case(t)))
        .collect()
}

fn valid_decimal(raw: &str) -> Option<String> {
    static DECIMAL_RE: OnceLock<Regex> = OnceLock::new();
    let re = DECIMAL_RE.get_or_init(|| Regex::new(r"^[+-]?(?:\d+\.?\d*|\.\d+)$").unwrap());
    let cleaned = raw.trim().replace(',', ".");
    if cleaned.is_empty() || !re.is_match(&cleaned) {
        return None;
    }
    let parsed: f64 = cleaned.parse().ok()?;
    if parsed.is_finite() { Some(cleaned) } else { None }
}

pub fn parse_profile(html: &str) -> Result<(String, String), ClientError> {
    let doc = Html::parse_document(html);
    let status = find_academic_status(&doc).ok_or_else(|| {
        ClientError::Message("Academic Status was not found in the profile response.".into())
    })?;
    let logout = status.select(&sel("#logoutButton")).next();
    let identity = logout.and_then(|l| nearest_ancestor_tag(l, "table"));
    let tr_sel = sel("tr");
    let rows: Vec<_> = identity.map(|t| t.select(&tr_sel).collect()).unwrap_or_default();
    let name_parts: Vec<String> = rows.iter().take(2).map(|&r| element_text(r)).collect();
    if name_parts.len() != 2 || name_parts.iter().any(|s| s.is_empty()) {
        return Err(ClientError::Message("Student name was not found in Academic Status.".into()));
    }

    for row in status.select(&tr_sel) {
        let cells = direct_child_elements(row, &["td"]);
        if cells.len() == 2 && element_text(cells[0]) == "CGPA" {
            let value = element_text(cells[1]);
            if let Some(cgpa) = valid_decimal(&value) {
                return Ok((format!("{} {}", name_parts[0], name_parts[1]), cgpa));
            }
            break;
        }
    }
    Err(ClientError::Message("CGPA is missing or invalid in Academic Status.".into()))
}

pub fn parse_student(html: &str) -> Result<Profile, ClientError> {
    let (name, cgpa) = parse_profile(html)?;
    let doc = Html::parse_document(html);
    let status = find_academic_status(&doc).ok_or_else(|| {
        ClientError::Message("Academic Status was not found in the profile response.".into())
    })?;
    let logout = status.select(&sel("#logoutButton")).next().ok_or_else(|| {
        ClientError::Message("Student identity table was not found.".into())
    })?;
    let identity = nearest_ancestor_tag(logout, "table").ok_or_else(|| {
        ClientError::Message("Student identity table was not found.".into())
    })?;
    let tr_sel = sel("tr");
    let table_sel = sel("table");
    let rows: Vec<_> = identity.select(&tr_sel).collect();
    let department = rows.get(2).map(|&r| element_text(r)).unwrap_or_default();

    let mut labels: HashMap<String, String> = HashMap::new();
    for row in status.select(&tr_sel) {
        let cells = direct_child_elements(row, &["td"]);
        if cells.len() == 2 && !cells.iter().any(|c| c.select(&table_sel).next().is_some()) {
            labels.insert(element_text(cells[0]), element_text(cells[1]));
        }
    }

    let flat = element_text(status);
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();
    static PHONE_RE: OnceLock<Regex> = OnceLock::new();
    let email_re = EMAIL_RE.get_or_init(|| Regex::new(r"[\w.+-]+@[\w.-]+\.[A-Za-z]{2,}").unwrap());
    let phone_re =
        PHONE_RE.get_or_init(|| Regex::new(r"Mobile Phone:\s*([+\d][\d ()-]{7,})").unwrap());

    let email = email_re.find(&flat).map(|m| m.as_str().to_string()).unwrap_or_default();
    let phone = phone_re
        .captures(&flat)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .unwrap_or_default();

    Ok(Profile {
        name,
        cgpa,
        department,
        standing: labels.get("Standing").cloned().unwrap_or_default(),
        year: labels.get("Class").cloned().unwrap_or_default(),
        email,
        phone,
    })
}

fn is_inside_thead(row: ElementRef<'_>, table: ElementRef<'_>) -> bool {
    let mut cur = row.parent();
    while let Some(node) = cur {
        if node.id() == table.id() {
            return false;
        }
        if let Some(el) = ElementRef::wrap(node)
            && el.value().name().eq_ignore_ascii_case("thead")
        {
            return true;
        }
        cur = node.parent();
    }
    false
}

pub fn table_grid(table: ElementRef<'_>) -> Result<(Vec<String>, Vec<Vec<String>>), ClientError> {
    let tr_sel = sel("tr");
    let rows: Vec<_> = table
        .select(&tr_sel)
        .filter(|&r| nearest_ancestor_tag(r, "table").is_some_and(|t| t.id() == table.id()))
        .collect();
    if rows.len() > 500 {
        return Err(ClientError::Message(
            "The returned table is too large to display safely.".into(),
        ));
    }

    let mut grid: HashMap<(usize, usize), String> = HashMap::new();
    let mut header_rows: HashSet<usize> = HashSet::new();
    let mut max_col = 0usize;

    for (y, &row) in rows.iter().enumerate() {
        let cells = direct_child_elements(row, &["td", "th"]);
        if is_inside_thead(row, table)
            || (!cells.is_empty() && cells.iter().all(|c| c.value().name().eq_ignore_ascii_case("th")))
        {
            header_rows.insert(y);
        }
        let mut x = 0usize;
        for cell in cells {
            while grid.contains_key(&(y, x)) {
                x += 1;
            }
            let height = cell
                .value()
                .attr("rowspan")
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 100);
            let width = cell
                .value()
                .attr("colspan")
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 30);
            if x + width > 60 {
                return Err(ClientError::Message(
                    "The returned table has too many columns.".into(),
                ));
            }
            let value = element_text_excluding(cell, &["script", "style", "button", "input"]);
            for dy in 0..height {
                for dx in 0..width {
                    grid.insert((y + dy, x + dx), value.clone());
                    max_col = max_col.max(x + dx + 1);
                }
            }
            x += width;
        }
    }

    if rows.is_empty() || max_col == 0 {
        return Ok((Vec::new(), Vec::new()));
    }

    let data: Vec<Vec<String>> = (0..rows.len())
        .map(|y| (0..max_col).map(|x| grid.get(&(y, x)).cloned().unwrap_or_default()).collect())
        .collect();

    if header_rows.is_empty() {
        const KNOWN: &[&str] = &[
            "time",
            "day",
            "date",
            "course",
            "course code",
            "exam",
            "assessment",
            "monday",
            "type",
        ];
        if data[0].iter().any(|v| KNOWN.contains(&v.to_lowercase().as_str())) {
            header_rows.insert(0);
        }
    }

    let mut sorted_headers: Vec<usize> = header_rows.iter().copied().collect();
    sorted_headers.sort_unstable();

    let columns: Vec<String> = (0..max_col)
        .map(|x| {
            let mut parts: Vec<String> = Vec::new();
            for &y in &sorted_headers {
                let val = &data[y][x];
                if !val.is_empty() && !parts.contains(val) {
                    parts.push(val.clone());
                }
            }
            if parts.is_empty() {
                format!("Column {}", x + 1)
            } else {
                parts.join(" / ")
            }
        })
        .collect();

    let body_rows: Vec<Vec<String>> = data
        .into_iter()
        .enumerate()
        .filter(|(y, r)| !header_rows.contains(y) && r.iter().any(|c| !c.is_empty()))
        .map(|(_, r)| r)
        .collect();

    Ok((columns, body_rows))
}

fn find_previous_heading(table: ElementRef<'_>) -> Option<String> {
    fn last_heading_in(el: ElementRef<'_>) -> Option<String> {
        for child in el.children().rev() {
            if let Some(child_el) = ElementRef::wrap(child)
                && let Some(found) = last_heading_in(child_el)
            {
                return Some(found);
            }
        }
        if matches!(el.value().name(), "h1" | "h2" | "h3" | "h4") {
            let txt = element_text(el);
            if !txt.is_empty() {
                return Some(txt);
            }
        }
        None
    }

    let mut cur = *table;
    loop {
        let mut sib = cur.prev_sibling();
        while let Some(s) = sib {
            if let Some(sib_el) = ElementRef::wrap(s)
                && let Some(found) = last_heading_in(sib_el)
            {
                return Some(found);
            }
            sib = s.prev_sibling();
        }
        cur = cur.parent()?;
    }
}

pub fn parse_view(html: &str, kind: ViewKind) -> Result<View, ClientError> {
    let doc = Html::parse_document(html);
    let mut title = kind.title().to_string();
    let table_sel = sel("table");

    let candidates: Vec<ElementRef<'_>> = if kind == ViewKind::Courses {
        doc.select(&sel("#coursesHome")).collect()
    } else {
        let root_sel = sel("main, #content, .content-wrapper");
        let root = doc.select(&root_sel).next().unwrap_or_else(|| doc.root_element());
        root.select(&table_sel)
            .filter(|t| t.select(&table_sel).nth(1).is_none())
            .collect()
    };

    let caption_sel = sel("caption");
    let mut tables = Vec::new();
    for table in candidates {
        let (columns, rows) = table_grid(table)?;
        if !columns.is_empty() {
            let caption = table
                .select(&caption_sel)
                .next()
                .map(element_text)
                .filter(|s| !s.is_empty())
                .or_else(|| find_previous_heading(table))
                .unwrap_or_else(|| title.clone());
            tables.push(TableData { title: caption, columns, rows });
        }
    }

    if let Some(sem) = doc.select(&sel(".home-semester b")).next() {
        let sem_text = element_text(sem);
        if !sem_text.is_empty() {
            title = format!("Current courses · {sem_text}");
        }
    }

    if !tables.is_empty() {
        return Ok(View { title, tables, message: String::new() });
    }

    let visible = element_text_excluding(
        doc.root_element(),
        &["script", "style", "nav", "header", "footer", "form"],
    );
    static EMPTY_RE: OnceLock<Regex> = OnceLock::new();
    let empty_re = EMPTY_RE.get_or_init(|| {
        Regex::new(r"(?i)\bno (?:scheduled )?(?:exams|assessments|courses|events)(?:\s+(?:found|scheduled|available))?\b").unwrap()
    });
    if let Some(m) = empty_re.find(&visible) {
        return Ok(View { title, tables: Vec::new(), message: m.as_str().to_string() });
    }

    Ok(View {
        title,
        tables: Vec::new(),
        message: "This page did not contain a recognizable table. It may load its data with JavaScript. A redacted response from this view is needed to finish its parser.".into(),
    })
}

fn check_content_type(ct: &str) -> Result<(), ClientError> {
    let mime = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if matches!(mime.as_str(), "text/html" | "application/xhtml+xml" | "text/plain") {
        Ok(())
    } else {
        Err(ClientError::Message(
            "The service returned an unsupported response format.".into(),
        ))
    }
}

pub trait SrsBackend {
    fn start(&mut self, username: &str, password: &str) -> Result<AuthStep, ClientError>;
    fn verify(&mut self, code: &str) -> Result<AuthStep, ClientError>;
    fn view(&mut self, kind: ViewKind) -> Result<View, ClientError>;
    fn reset(&mut self) -> Result<(), ClientError>;
}

pub struct StarsClient<T: Transport = ReqwestTransport> {
    transport: T,
    response: Option<HttpResponse>,
    ready: bool,
    otp_length: usize,
    otp_sent: bool,
    credentials_sent: bool,
    username_sent: bool,
}

impl StarsClient<ReqwestTransport> {
    pub fn new() -> Result<Self, ClientError> {
        Ok(Self::with_transport(ReqwestTransport::new()?))
    }
}

impl<T: Transport> StarsClient<T> {
    pub fn with_transport(transport: T) -> Self {
        Self {
            transport,
            response: None,
            ready: false,
            otp_length: 5,
            otp_sent: false,
            credentials_sent: false,
            username_sent: false,
        }
    }

    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        self.ready
    }

    pub fn close(&mut self) {
        self.ready = false;
        self.response = None;
    }

    pub fn start(&mut self, username: &str, password: &str) -> Result<AuthStep, ClientError> {
        self.response = Some(safe_request(
            &mut self.transport,
            HttpMethod::Get,
            START_URL,
            None,
            Vec::new(),
        )?);
        self.advance(username, password)
    }

    pub fn verify(&mut self, code: &str) -> Result<AuthStep, ClientError> {
        if self.otp_sent {
            return Err(ClientError::Message(
                "SMS code was already submitted. Start a fresh login.".into(),
            ));
        }
        if code.len() != self.otp_length || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ClientError::Message(format!(
                "Enter the {}-digit SMS code.",
                self.otp_length
            )));
        }
        let resp = self.response.clone().ok_or_else(|| {
            ClientError::Message("The SMS form is no longer available. Start a fresh login.".into())
        })?;
        let doc = Html::parse_document(&resp.body);
        let Some((FormKind::Otp, form)) = form_kind(&doc) else {
            return Err(ClientError::Message(
                "The SMS form is no longer available. Start a fresh login.".into(),
            ));
        };
        let mut fields = form_fields(form);
        set_field(&mut fields, "code", code.to_string());
        self.otp_sent = true;
        self.response = Some(submit_form(&mut self.transport, &resp, form, fields)?);
        self.advance("", "")
    }

    fn advance(&mut self, username: &str, password: &str) -> Result<AuthStep, ClientError> {
        for _ in 0..6 {
            let resp = self.response.clone().ok_or_else(|| {
                ClientError::Message("Unexpected login response. Please start a fresh login.".into())
            })?;
            let doc = Html::parse_document(&resp.body);
            if let Some((kind, form)) = form_kind(&doc) {
                match kind {
                    FormKind::Otp => {
                        if self.otp_sent {
                            return Err(ClientError::Message(
                                "The SMS code was rejected or expired. Start a fresh login.".into(),
                            ));
                        }
                        self.otp_length = otp_pin_length(form);
                        return Ok(AuthStep::Otp { length: self.otp_length });
                    }
                    FormKind::Username | FormKind::Password => {
                        if self.credentials_sent
                            || self.otp_sent
                            || (kind == FormKind::Username && self.username_sent)
                        {
                            let detail = extract_server_error(&doc)
                                .map(|m| format!(" ({m})"))
                                .unwrap_or_default();
                            return Err(ClientError::Message(format!(
                                "Authentication was rejected{detail}. Start a fresh login."
                            )));
                        }
                        let mut fields = form_fields(form);
                        if let Some(u_name) = user_field_name(form) {
                            set_field(&mut fields, &u_name, username.to_string());
                        } else if fields.iter().any(|(k, _)| k == "username") {
                            set_field(&mut fields, "username", username.to_string());
                        }
                        if kind == FormKind::Password {
                            let p_name = password_field_name(form).ok_or_else(|| {
                                ClientError::Message("Password field not found in login form.".into())
                            })?;
                            set_field(&mut fields, &p_name, password.to_string());
                            self.credentials_sent = true;
                        } else {
                            self.username_sent = true;
                        }
                        self.response = Some(submit_form(&mut self.transport, &resp, form, fields)?);
                        continue;
                    }
                }
            }
            if is_logged_in(&resp.url) {
                let profile = self.profile()?;
                self.ready = true;
                return Ok(AuthStep::Ready(profile));
            }
            return Err(ClientError::Message(
                "Unexpected login response. Please start a fresh login.".into(),
            ));
        }
        Err(ClientError::Message(
            "Too many authentication steps. Please start a fresh login.".into(),
        ))
    }

    pub fn read(&mut self, path: &str) -> Result<String, ClientError> {
        let base = Url::parse(START_URL).unwrap();
        let target = base
            .join(path)
            .map_err(|_| ClientError::Message("Unexpected URL (request blocked).".into()))?;
        let resp = safe_request(
            &mut self.transport,
            HttpMethod::Get,
            target.as_str(),
            None,
            vec![("Referer", START_URL.to_string())],
        )?;
        let doc = Html::parse_document(&resp.body);
        if resp.url.host_str() != Some("stars.bilkent.edu.tr")
            || form_kind(&doc).is_some()
            || resp.body.trim_start().starts_with("Logout")
        {
            self.ready = false;
            return Err(ClientError::SessionExpired(
                "Your session expired. Sign in to start again.".into(),
            ));
        }
        check_content_type(&resp.content_type)?;
        Ok(resp.body)
    }

    pub fn profile(&mut self) -> Result<Profile, ClientError> {
        let html = self.read("ajax/userInfo.php")?;
        parse_student(&html)
    }

    pub fn view(&mut self, kind: ViewKind) -> Result<View, ClientError> {
        if !self.ready {
            return Err(ClientError::SessionExpired("Please sign in first.".into()));
        }
        let html = self.read(kind.path())?;
        parse_view(&html, kind)
    }
}

impl SrsBackend for StarsClient<ReqwestTransport> {
    fn start(&mut self, username: &str, password: &str) -> Result<AuthStep, ClientError> {
        StarsClient::start(self, username, password)
    }

    fn verify(&mut self, code: &str) -> Result<AuthStep, ClientError> {
        StarsClient::verify(self, code)
    }

    fn view(&mut self, kind: ViewKind) -> Result<View, ClientError> {
        StarsClient::view(self, kind)
    }

    fn reset(&mut self) -> Result<(), ClientError> {
        *self = StarsClient::new()?;
        Ok(())
    }
}

/// Line-based login mode (`srs --classic`).
pub fn run_classic() -> anyhow::Result<()> {
    println!("=== Bilkent STARS CLI ===");
    print!("Bilkent ID: ");
    io::stdout().flush()?;
    let mut username = String::new();
    io::stdin().read_line(&mut username)?;
    let username = username.trim().to_string();
    if username.is_empty() {
        anyhow::bail!("Bilkent ID cannot be empty.");
    }
    let password = rpassword::prompt_password("Password: ")?;
    if password.is_empty() {
        anyhow::bail!("Password cannot be empty.");
    }

    let mut client = StarsClient::new()?;
    println!("\nOpening STARS sign-in page...");
    let step = client.start(&username, &password)?;
    let profile = match step {
        AuthStep::Ready(p) => p,
        AuthStep::Otp { length } => {
            println!("\nSMS verification required.");
            print!("SMS code ({length} digits): ");
            io::stdout().flush()?;
            let mut code = String::new();
            io::stdin().read_line(&mut code)?;
            let code = code.trim();
            println!("Verifying code...");
            match client.verify(code)? {
                AuthStep::Ready(p) => p,
                AuthStep::Otp { .. } => anyhow::bail!("SMS verification did not complete."),
            }
        }
    };

    println!("\n✓ Signed in to STARS/SRS");
    println!("Name: {}", profile.name);
    println!("CGPA: {}", profile.cgpa);
    if !profile.department.is_empty() {
        println!("Department: {}", profile.department);
    }
    println!("Session is kept in memory only.");
    print!("Press Enter to exit...");
    io::stdout().flush()?;
    let mut dummy = String::new();
    let _ = io::stdin().read_line(&mut dummy);
    client.close();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    pub const HOME_HTML: &str = r#"
    <div id="westContent"><fieldset><legend>Academic Status</legend>
    <table><tr><td><img src="/unused-photo"></td><td><table>
    <tr><td>Example&nbsp; Deniz</td></tr><tr><td>Örnek</td></tr>
    <tr><td>TEST</td></tr><tr><td>00000000</td></tr>
    <tr><td><input id="logoutButton" type="button"></td></tr>
    </table></td></tr><tr><td colspan="2"><table>
    <tr><td>CGPA</td><td>2.75</td></tr>
    <tr><td>Standing</td><td>Example</td></tr>
    <tr><td>Class</td><td>2</td></tr>
    </table></td></tr></table></fieldset></div>
    "#;

    const PASSWORD_FORM: &str = r#"<form method="post" action="/auth"><input name="username"><input name="password" type="password"><input name="state" value="fictional"></form>"#;
    const OTP_FORM: &str = r#"<form method="post" action="/verify"><div data-pin-input><input type="text"><input type="text"><input type="text"><input type="text"><input type="text"></div><input name="code" type="hidden"></form>"#;

    struct RecordedCall {
        method: HttpMethod,
        url: Url,
        form: Option<Vec<(String, String)>>,
    }

    struct MockTransport {
        responses: VecDeque<HttpResponse>,
        calls: Vec<RecordedCall>,
    }

    impl MockTransport {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self { responses: responses.into(), calls: Vec::new() }
        }
    }

    impl Transport for MockTransport {
        fn send(
            &mut self,
            method: HttpMethod,
            url: &Url,
            form: Option<&[(String, String)]>,
            _headers: &[(&str, String)],
        ) -> Result<HttpResponse, ClientError> {
            self.calls.push(RecordedCall {
                method,
                url: url.clone(),
                form: form.map(|f| f.to_vec()),
            });
            Ok(self.responses.pop_front().expect("unexpected extra HTTP call"))
        }
    }

    fn resp(body: &str, url: &str, status: u16, location: Option<&str>) -> HttpResponse {
        HttpResponse {
            url: Url::parse(url).unwrap(),
            status,
            content_type: "text/html; charset=utf-8".into(),
            location: location.map(ToString::to_string),
            body: body.into(),
        }
    }

    #[test]
    fn profile_with_nested_tables_and_unicode() {
        assert_eq!(parse_profile(HOME_HTML).unwrap(), ("Example Deniz Örnek".into(), "2.75".into()));
    }

    #[test]
    fn comma_decimal_cgpa() {
        let html = HOME_HTML.replace("2.75", "2,75");
        assert_eq!(parse_profile(&html).unwrap().1, "2.75");
    }

    #[test]
    fn missing_or_invalid_profile_fails() {
        let cases = [
            "<form><input type='password'></form>".to_string(),
            "Logout".to_string(),
            HOME_HTML.replace(r#"id="logoutButton""#, ""),
            HOME_HTML.replace("Örnek", ""),
            HOME_HTML.replace("CGPA", "Other"),
            HOME_HTML.replace("2.75", ""),
            HOME_HTML.replace("2.75", "unavailable"),
            HOME_HTML.replace("2.75", "NaN"),
        ];
        for html in cases {
            assert!(parse_profile(&html).is_err(), "expected error for: {}", &html[..html.len().min(40)]);
        }
    }

    #[test]
    fn profile_fragment_without_wrapper() {
        let fragment = HOME_HTML.replace(r#"<div id="westContent">"#, "").replace("</div>", "");
        assert_eq!(parse_profile(&fragment).unwrap(), ("Example Deniz Örnek".into(), "2.75".into()));
    }

    #[test]
    fn profile_email_and_missing_phone() {
        let html = HOME_HTML.replace(
            "</fieldset>",
            "<p>Contact E-Mail Address: example@example.invalid</p></fieldset>",
        );
        let p = parse_student(&html).unwrap();
        assert_eq!(p.email, "example@example.invalid");
        assert_eq!(p.phone, "");
        assert_eq!(p.department, "TEST");
        assert_eq!(p.standing, "Example");
        assert_eq!(p.year, "2");
    }

    #[test]
    fn dynamic_password_and_otp_then_profile() {
        let transport = MockTransport::new(vec![
            resp(PASSWORD_FORM, "https://signin.bilkent.edu.tr/start", 200, None),
            resp(OTP_FORM, "https://signin.bilkent.edu.tr/step", 200, None),
            resp(r#"<script>completeLogin("HOME")</script>"#, START_URL, 200, None),
            resp(HOME_HTML, "https://stars.bilkent.edu.tr/srs/ajax/userInfo.php", 200, None),
        ]);
        let mut client = StarsClient::with_transport(transport);
        assert_eq!(
            client.start("fictional-id", "fictional-password").unwrap(),
            AuthStep::Otp { length: 5 }
        );
        assert!(!client.is_ready());
        let AuthStep::Ready(profile) = client.verify("12345").unwrap() else {
            panic!("expected ready profile");
        };
        assert_eq!(profile.name, "Example Deniz Örnek");
        assert!(client.is_ready());

        let calls = &client.transport.calls;
        assert_eq!(calls.len(), 4);
        assert!(calls[1]
            .form
            .as_ref()
            .unwrap()
            .contains(&("state".into(), "fictional".into())));
        assert_eq!(calls[2].method, HttpMethod::Post);
        assert_eq!(calls[2].url.as_str(), "https://signin.bilkent.edu.tr/verify");
        assert!(calls[2]
            .form
            .as_ref()
            .unwrap()
            .contains(&("code".into(), "12345".into())));

        // Submitting OTP a second time is rejected without making another HTTP call.
        assert!(client.verify("12345").is_err());
        assert_eq!(client.transport.calls.len(), 4);
    }

    #[test]
    fn rejected_otp_is_not_retried() {
        let transport = MockTransport::new(vec![resp(
            OTP_FORM,
            "https://signin.bilkent.edu.tr/step",
            200,
            None,
        )]);
        let mut client = StarsClient::with_transport(transport);
        client.response = Some(resp(OTP_FORM, "https://signin.bilkent.edu.tr/step", 200, None));
        let err = client.verify("12345").unwrap_err().to_string();
        assert!(err.contains("rejected"));
        assert!(client.verify("12345").is_err());
        assert_eq!(client.transport.calls.len(), 1);
    }

    #[test]
    fn block_untrusted_redirects_before_sending() {
        for loc in [
            "https://untrusted.invalid/",
            "http://stars.bilkent.edu.tr/",
            "https://user@stars.bilkent.edu.tr/",
        ] {
            let mut transport =
                MockTransport::new(vec![resp("", START_URL, 302, Some(loc))]);
            let res = safe_request(
                &mut transport,
                HttpMethod::Post,
                START_URL,
                Some(vec![("code".into(), "fictional".into())]),
                Vec::new(),
            );
            assert!(res.is_err());
            assert_eq!(transport.calls.len(), 1);
        }
    }

    #[test]
    fn post_redirect_drops_body() {
        let mut transport = MockTransport::new(vec![
            resp("", "https://signin.bilkent.edu.tr/auth", 302, Some("/srs/")),
            resp(HOME_HTML, "https://signin.bilkent.edu.tr/srs/", 200, None),
        ]);
        safe_request(
            &mut transport,
            HttpMethod::Post,
            "https://signin.bilkent.edu.tr/auth",
            Some(vec![("code".into(), "fictional".into())]),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(transport.calls[1].method, HttpMethod::Get);
        assert!(transport.calls[1].form.is_none());
    }

    #[test]
    fn cross_origin_307_post_is_blocked() {
        let mut transport = MockTransport::new(vec![resp(
            "",
            "https://signin.bilkent.edu.tr/auth",
            307,
            Some("https://stars.bilkent.edu.tr/srs/"),
        )]);
        let res = safe_request(
            &mut transport,
            HttpMethod::Post,
            "https://signin.bilkent.edu.tr/auth",
            Some(vec![("a".into(), "b".into())]),
            Vec::new(),
        );
        assert!(res.is_err());
        assert_eq!(transport.calls.len(), 1);
    }

    #[test]
    fn expired_html_response() {
        let transport = MockTransport::new(vec![resp("Logout::expired", START_URL, 200, None)]);
        let mut client = StarsClient::with_transport(transport);
        client.ready = true;
        let err = client.view(ViewKind::Weekly).unwrap_err();
        assert!(err.is_session_expired());
        assert!(!client.is_ready());
    }

    #[test]
    fn weekly_spans_preserve_alignment() {
        let html = r#"<table><tr><th>Time</th><th>Monday</th><th>Tuesday</th></tr>
        <tr><td>09:00</td><td rowspan="2">TEST 201</td><td>A</td></tr>
        <tr><td>10:00</td><td>B</td></tr></table>"#;
        let view = parse_view(html, ViewKind::Weekly).unwrap();
        assert_eq!(view.tables[0].columns, vec!["Time", "Monday", "Tuesday"]);
        assert_eq!(view.tables[0].rows[1], vec!["10:00", "TEST 201", "B"]);
    }

    #[test]
    fn headerless_table_preserves_first_record() {
        let view = parse_view("<table><tr><td>TEST 201</td><td>12:00</td></tr></table>", ViewKind::Exams)
            .unwrap();
        assert_eq!(view.tables[0].rows, vec![vec!["TEST 201", "12:00"]]);
    }

    #[test]
    fn missing_table_vs_empty_message() {
        let js = parse_view(r#"<div id="calendar"></div>"#, ViewKind::Weekly).unwrap();
        assert!(js.message.contains("JavaScript"));
        let empty = parse_view("<p>No scheduled exams found</p>", ViewKind::Exams).unwrap();
        assert_eq!(empty.message, "No scheduled exams found");
    }
}
