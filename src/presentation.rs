//! Table cleanup, weekly schedule normalization, and responsive text wrapping.

use std::sync::OnceLock;

use regex::Regex;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::client::{TableData, ViewKind};

fn time_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"([01]?\d|2[0-3])[:.]([0-5]\d)").unwrap())
}

fn legend_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:column\s*\d+|online(?:\s+lab)?|lab(?:\s*/\s*studio)?|studio|lecture|face[ -]*to[ -]*face|spare\s+hour|\(*S\)*)$",
        )
        .unwrap()
    })
}

fn find_times(s: &str) -> Vec<(usize, usize, u32, u32)> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    for caps in time_re().captures_iter(s) {
        let full = caps.get(0).unwrap();
        let start = full.start();
        let end = full.end();
        let prev_digit = start > 0 && bytes[start - 1].is_ascii_digit();
        let next_digit = end < bytes.len() && bytes[end].is_ascii_digit();
        if prev_digit || next_digit {
            continue;
        }
        let h: u32 = caps[1].parse().unwrap_or(0);
        let m: u32 = caps[2].parse().unwrap_or(0);
        out.push((start, end, h, m));
    }
    out
}

fn starts_with_time(s: &str) -> bool {
    let trimmed = s.trim();
    find_times(trimmed).first().is_some_and(|&(start, _, _, _)| start == 0)
}

fn clamp_times_after_1730(s: &str) -> String {
    let matches = find_times(s);
    if matches.is_empty() {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for (start, end, h, m) in matches {
        out.push_str(&s[last..start]);
        if h * 60 + m > 17 * 60 + 30 {
            out.push_str("17:30");
        } else {
            out.push_str(&s[start..end]);
        }
        last = end;
    }
    out.push_str(&s[last..]);
    out
}

pub fn weekly_heading(value: &str) -> String {
    value
        .split(" / ")
        .map(str::trim)
        .filter(|part| !part.is_empty() && !legend_re().is_match(part))
        .collect::<Vec<_>>()
        .join(" / ")
}

pub fn is_weekly_legend(table: &TableData) -> bool {
    let mut any = false;
    for v in table
        .columns
        .iter()
        .chain(table.rows.iter().flat_map(|r| r.iter()))
    {
        any = true;
        let trimmed = v.trim();
        if !trimmed.is_empty() && !legend_re().is_match(trimmed) {
            return false;
        }
    }
    any
}

pub fn weekly_tables(tables: &[TableData]) -> Vec<TableData> {
    let candidates: Vec<TableData> = tables
        .iter()
        .filter(|t| !is_weekly_legend(t))
        .cloned()
        .collect();
    let timed: Vec<TableData> = candidates
        .iter()
        .filter(|t| {
            t.rows
                .iter()
                .any(|row| row.first().is_some_and(|c| starts_with_time(c)))
        })
        .cloned()
        .collect();
    if timed.is_empty() { candidates } else { timed }
}

fn clean_weekly_cell(cell: &str) -> String {
    static FACE_RE: OnceLock<Regex> = OnceLock::new();
    static SPARE_RE: OnceLock<Regex> = OnceLock::new();
    static EXACT_S_RE: OnceLock<Regex> = OnceLock::new();
    static PAREN_S_RE: OnceLock<Regex> = OnceLock::new();
    static LAB_RE: OnceLock<Regex> = OnceLock::new();

    let face_re =
        FACE_RE.get_or_init(|| Regex::new(r"(?i)\(?\bface[\s-]*to[\s-]*face\b\)?").unwrap());
    let spare_re = SPARE_RE.get_or_init(|| Regex::new(r"(?i)\(*\bspare\s+hour\b\)*").unwrap());
    let exact_s_re = EXACT_S_RE.get_or_init(|| Regex::new(r"^\(*S\)*$").unwrap());
    let paren_s_re = PAREN_S_RE.get_or_init(|| Regex::new(r"\(+S\)+").unwrap());
    let lab_re = LAB_RE.get_or_init(|| Regex::new(r"(?i)\(?\bLab\s*/\s*Studio\b\)?").unwrap());

    let s = face_re.replace_all(cell, "");
    let s = spare_re.replace_all(&s, "(S)");
    let trimmed = s.trim();
    let s = if exact_s_re.is_match(trimmed) {
        "(S)".to_string()
    } else {
        paren_s_re.replace_all(trimmed, "(S)").into_owned()
    };
    let s = lab_re.replace_all(&s, "");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn prepare_table(table: &TableData, kind: ViewKind) -> TableData {
    let time_column = table
        .columns
        .iter()
        .position(|name| {
            matches!(name.trim().to_lowercase().as_str(), "time" | "hour" | "hours" | "saat")
        })
        .unwrap_or(0);

    let mut rows = Vec::with_capacity(table.rows.len());
    for original in &table.rows {
        let mut row = original.clone();
        match kind {
            ViewKind::Courses => {
                for (i, col_name) in table.columns.iter().enumerate() {
                    if let Some(cell) = row.get_mut(i)
                        && col_name.trim().eq_ignore_ascii_case("course name")
                        && cell.chars().count() > 40
                    {
                        let truncated: String = cell.chars().take(37).collect();
                        *cell = format!("{truncated}...");
                    }
                }
            }
            ViewKind::Weekly => {
                if !row.is_empty()
                    && row.iter().all(|c| {
                        let t = c.trim();
                        t.is_empty() || legend_re().is_match(t)
                    })
                {
                    continue;
                }
                if let Some(time_cell) = row.get(time_column) {
                    let times = find_times(time_cell);
                    if let Some(&(_, _, h, m)) = times.first()
                        && h * 60 + m > 17 * 60 + 30
                    {
                        continue;
                    }
                    if !times.is_empty() {
                        row[time_column] = clamp_times_after_1730(time_cell);
                    }
                }
                for cell in &mut row {
                    *cell = clean_weekly_cell(cell);
                }
            }
            ViewKind::Exams => {}
        }
        rows.push(row);
    }

    let columns = if kind == ViewKind::Weekly {
        table.columns.iter().map(|c| weekly_heading(c)).collect()
    } else {
        table.columns.clone()
    };

    TableData { title: table.title.clone(), columns, rows }
}

pub fn is_occupied_slot(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && !matches!(trimmed, "(S)" | "S" | "-" | "—")
        && !trimmed.eq_ignore_ascii_case("lunch break")
}

pub fn short_day_label(name: &str, max_width: usize) -> String {
    let label = if name.width() > max_width
        && matches!(
            name,
            "Monday" | "Tuesday" | "Wednesday" | "Thursday" | "Friday" | "Saturday" | "Sunday"
        ) {
        &name[..3]
    } else {
        name
    };
    truncate_ellipsis(label, max_width)
}

pub fn truncate_ellipsis(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if s.width() <= max_width {
        return s.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw + 1 > max_width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Computes column widths that fit strictly within `available` columns without horizontal overflow.
pub fn compute_column_widths(
    table: &TableData,
    kind: ViewKind,
    available: usize,
    col_spacing: usize,
) -> Vec<usize> {
    let count = table.columns.len();
    if count == 0 {
        return Vec::new();
    }
    let total_spacing = col_spacing.saturating_mul(count.saturating_sub(1));
    let budget = available.saturating_sub(total_spacing).max(count);

    if kind == ViewKind::Weekly {
        return (0..count)
            .map(|i| budget / count + usize::from(i < budget % count))
            .collect();
    }

    let mut widths: Vec<usize> = table
        .columns
        .iter()
        .map(|name| name.width().clamp(1, 40))
        .collect();
    for row in &table.rows {
        for (i, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(cell.width().min(40));
            }
        }
    }

    let mut sum: usize = widths.iter().sum();
    while sum > budget {
        if let Some((idx, _)) = widths.iter().enumerate().max_by_key(|&(_, w)| *w) {
            if widths[idx] <= 1 {
                break;
            }
            widths[idx] -= 1;
            sum -= 1;
        } else {
            break;
        }
    }
    widths
}

/// Wraps text to lines of at most `max_width` display columns, folding words that exceed `max_width`.
pub fn wrap_cell(text: &str, max_width: usize) -> Vec<String> {
    let max_width = max_width.max(1);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return vec![String::new()];
    }

    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut cur_w = 0usize;

    for word in trimmed.split_whitespace() {
        let word_w = word.width();
        if cur_w == 0 {
            if word_w <= max_width {
                current.push_str(word);
                cur_w = word_w;
            } else {
                push_folded_word(word, max_width, &mut lines, &mut current, &mut cur_w);
            }
        } else if cur_w + 1 + word_w <= max_width {
            current.push(' ');
            current.push_str(word);
            cur_w += 1 + word_w;
        } else {
            lines.push(std::mem::take(&mut current));
            cur_w = 0;
            if word_w <= max_width {
                current.push_str(word);
                cur_w = word_w;
            } else {
                push_folded_word(word, max_width, &mut lines, &mut current, &mut cur_w);
            }
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn push_folded_word(
    word: &str,
    max_width: usize,
    lines: &mut Vec<String>,
    current: &mut String,
    cur_w: &mut usize,
) {
    for ch in word.chars() {
        let cw = ch.width().unwrap_or(0);
        if *cur_w > 0 && *cur_w + cw > max_width {
            lines.push(std::mem::take(current));
            *cur_w = 0;
        }
        current.push(ch);
        *cur_w += cw;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::parse_view;

    #[test]
    fn course_name_limit_counts_spaces_and_keeps_original() {
        let name = "An introduction to fabricated course topics and examples";
        let exact_40 = "A".repeat(40);
        let table = TableData {
            title: "Courses".into(),
            columns: vec!["Course Name".into()],
            rows: vec![vec![name.into()], vec![exact_40.clone()]],
        };
        let result = prepare_table(&table, ViewKind::Courses);
        assert_eq!(result.rows[0][0], format!("{}...", &name[..37]));
        assert_eq!(result.rows[0][0].chars().count(), 40);
        assert_eq!(result.rows[1][0], exact_40);
        assert_eq!(table.rows[0][0], name);
    }

    #[test]
    fn spare_labels_have_exactly_one_pair_of_parentheses() {
        for value in ["Spare Hour", "(Spare Hour)", "((Spare Hour))", "S", "(S)", "((S))"] {
            let table = TableData {
                title: "Week".into(),
                columns: vec!["Time".into(), "Monday".into()],
                rows: vec![vec!["09:30".into(), value.into()]],
            };
            assert_eq!(prepare_table(&table, ViewKind::Weekly).rows[0][1], "(S)", "for {value}");
        }
    }

    #[test]
    fn weekly_cutoff_and_labels() {
        let table = TableData {
            title: "Schedule » Weekly".into(),
            columns: vec!["Time".into(), "Monday".into()],
            rows: vec![
                vec!["16:30 - 17:20".into(), "TEST 201 (Face-to-face)".into()],
                vec!["17.30 - 18.20".into(), "(Spare Hour)".into()],
                vec!["18:30".into(), "Late course".into()],
            ],
        };
        let result = prepare_table(&table, ViewKind::Weekly);
        assert_eq!(
            result.rows,
            vec![
                vec!["16:30 - 17:20".to_string(), "TEST 201".to_string()],
                vec!["17.30 - 17:30".to_string(), "(S)".to_string()],
            ]
        );
    }

    #[test]
    fn weekly_legend_tables_do_not_compete_with_timetable() {
        let html = r#"
        <table><tr><td>Online</td><td>Lab/Studio</td><td>Face-to-face</td></tr></table>
        <table><tr><th>Time</th><th>Monday</th><th>Tuesday</th></tr>
        <tr><td>09:30</td><td>TEST 201 (Lab/Studio) Room A</td><td>TEST 202</td></tr>
        <tr><td>10:30</td><td>TEST 203</td><td>Spare Hour</td></tr></table>
        <table><tr><td>Unrecognized legend explanation</td></tr></table>
        "#;
        let view = parse_view(html, ViewKind::Weekly).unwrap();
        let tables = weekly_tables(&view.tables);
        assert_eq!(tables.len(), 1);
        let shown = prepare_table(&tables[0], ViewKind::Weekly);
        assert_eq!(shown.columns, vec!["Time", "Monday", "Tuesday"]);
        assert!(!shown.rows[0][1].contains("Lab/Studio"));
        assert!(shown.rows[0][1].contains("TEST 201"));
        assert!(shown.rows[0][1].contains("Room A"));
        assert_eq!(shown.rows[0][2], "TEST 202");
        assert_eq!(shown.rows[1], vec!["10:30", "TEST 203", "(S)"]);
    }

    #[test]
    fn embedded_legend_row_is_removed() {
        let table = TableData {
            title: "Weekly".into(),
            columns: vec!["Time".into(), "Monday".into(), "Tuesday".into()],
            rows: vec![
                vec!["09:30".into(), "TEST 201".into(), "TEST 202".into()],
                vec!["Online".into(), "Lab / Studio".into(), "Face-to-face".into()],
            ],
        };
        assert_eq!(
            prepare_table(&table, ViewKind::Weekly).rows,
            vec![vec!["09:30".to_string(), "TEST 201".to_string(), "TEST 202".to_string()]]
        );
    }

    #[test]
    fn wrap_cell_preserves_all_exam_rooms() {
        let rooms = (0..12)
            .map(|i| format!("Building-{i} Room-123"))
            .collect::<Vec<_>>()
            .join(", ");
        let wrapped = wrap_cell(&rooms, 28);
        assert!(wrapped.len() > 1);
        assert!(wrapped.iter().all(|l| l.width() <= 28));
        let rejoined: String = wrapped.join(" ").split_whitespace().collect();
        let original: String = rooms.split_whitespace().collect();
        assert_eq!(rejoined, original);
    }
}
