use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::browser::{Country, Tag};
use crate::library::history::TrackEntry;
use crate::library::stations::Station;
use crate::theme::{Theme, ThemeEntry};

#[derive(Debug, Clone)]
pub enum BrowseLevel {
    Menu,
    Tags(Vec<Tag>),
    Countries(Vec<Country>),
    Stations {
        heading: String,
        items: Vec<Station>,
    },
}

#[derive(Debug, Clone)]
pub struct DirectoryModal {
    pub query: String,
    pub input_focused: bool,
    pub level: BrowseLevel,
    pub stack: Vec<(BrowseLevel, usize)>,
    pub selected: usize,
    pub loading: bool,
    pub status: String,
    pub added_keys: Vec<String>,
    /// What was playing before the modal opened, so auditioning can restore it.
    pub prior_station: Option<Station>,
    pub auditioned_key: Option<String>,
}

impl DirectoryModal {
    pub fn new(prior_station: Option<Station>) -> Self {
        Self {
            query: String::new(),
            input_focused: true,
            level: BrowseLevel::Menu,
            stack: Vec::new(),
            selected: 0,
            loading: false,
            status: "Type to search, or press ↓ / Tab to browse categories.".into(),
            added_keys: Vec::new(),
            prior_station,
            auditioned_key: None,
        }
    }

    pub fn list_len(&self) -> usize {
        match &self.level {
            BrowseLevel::Menu => 4,
            BrowseLevel::Tags(v) => v.len(),
            BrowseLevel::Countries(v) => v.len(),
            BrowseLevel::Stations { items, .. } => items.len(),
        }
    }

    pub fn push_level(&mut self, next: BrowseLevel) {
        let prev = std::mem::replace(&mut self.level, next);
        self.stack.push((prev, self.selected));
        self.selected = 0;
        self.input_focused = false;
    }

    pub fn pop_level(&mut self) -> bool {
        if let Some((prev, sel)) = self.stack.pop() {
            self.level = prev;
            self.selected = sel;
            self.loading = false;
            true
        } else {
            false
        }
    }

    pub fn highlighted_station(&self) -> Option<&Station> {
        if let BrowseLevel::Stations { items, .. } = &self.level {
            items.get(self.selected)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct HistoryModal {
    pub entries: Vec<TrackEntry>,
    pub selected: usize,
}

impl HistoryModal {
    pub fn new(entries: Vec<TrackEntry>) -> Self {
        Self {
            entries,
            selected: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ThemeModal {
    pub entries: Vec<ThemeEntry>,
    pub selected: usize,
    pub original_theme: Theme,
    pub original_name: String,
    pub warning: Option<String>,
}

impl ThemeModal {
    pub fn new(
        entries: Vec<ThemeEntry>,
        current_theme: Theme,
        warning: Option<String>,
    ) -> Self {
        let selected = entries
            .iter()
            .position(|e| e.info.name.eq_ignore_ascii_case(&current_theme.name))
            .unwrap_or(0);
        let original_name = current_theme.name.clone();
        Self {
            entries,
            selected,
            original_theme: current_theme,
            original_name,
            warning,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ActiveModal {
    Help,
    Directory(Box<DirectoryModal>),
    History(HistoryModal),
    Themes(Box<ThemeModal>),
}

pub fn render_directory_modal(
    frame: &mut Frame,
    area: Rect,
    modal: &DirectoryModal,
    theme: &Theme,
) {
    let rect = centered_rect(area, 82, 82, 42, 14);
    frame.render_widget(Clear, rect);

    let title = match &modal.level {
        BrowseLevel::Menu => " RADIO-BROWSER DIRECTORY ".to_string(),
        BrowseLevel::Tags(_) => " RADIO-BROWSER · BY GENRE ".to_string(),
        BrowseLevel::Countries(_) => " RADIO-BROWSER · BY COUNTRY ".to_string(),
        BrowseLevel::Stations { heading, .. } => format!(" RADIO-BROWSER · {heading} "),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.modal_border_type)
        .border_style(theme.modal_border)
        .style(theme.modal_bg)
        .title(Span::styled(title, theme.wordmark));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    if inner.height < 5 || inner.width < 20 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(1),
        ])
        .split(inner);

    // Search input line
    let cursor_str = if modal.input_focused { "█" } else { "" };
    let input_style = if modal.input_focused {
        theme.np_title
    } else {
        theme.modal_bg
    };
    let prompt_label = if modal.query.is_empty() && !modal.input_focused {
        "Search station name or genre…".to_string()
    } else {
        format!("{}{cursor_str}", modal.query)
    };
    let prompt_style = if modal.query.is_empty() && !modal.input_focused {
        theme.np_detail
    } else {
        input_style
    };
    let input_line = Line::from(vec![
        Span::styled(" / ", theme.np_station),
        Span::styled(prompt_label, prompt_style),
    ]);
    frame.render_widget(Paragraph::new(input_line).style(theme.screen), chunks[0]);

    // Subtle divider
    let div_str = "─".repeat(chunks[1].width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(div_str, theme.divider))).style(theme.modal_bg),
        chunks[1],
    );

    // Body list
    let list_area = chunks[2];
    let visible_rows = list_area.height as usize;
    let width = list_area.width as usize;

    let lines: Vec<Line> = if modal.loading {
        vec![Line::from(Span::styled(
            " ◌ Contacting radio-browser.info…",
            theme.lamp_tuning,
        ))]
    } else {
        match &modal.level {
            BrowseLevel::Menu => {
                let items = [
                    ("Popular stations", "Most clicked across radio-browser.info"),
                    ("Top voted stations", "Highest community votes"),
                    ("Browse by genre", "Explore top station tags"),
                    ("Browse by country", "Explore stations by country"),
                ];
                items
                    .iter()
                    .enumerate()
                    .map(|(i, (label, desc))| {
                        let sel = !modal.input_focused && i == modal.selected;
                        let style = if sel { theme.row_cursor } else { theme.modal_bg };
                        let text = format_two_col(&format!("  {label}"), desc, width);
                        Line::from(Span::styled(text, style))
                    })
                    .collect()
            }
            BrowseLevel::Tags(tags) => {
                let scroll = compute_scroll(modal.selected, visible_rows);
                tags.iter()
                    .enumerate()
                    .skip(scroll)
                    .take(visible_rows)
                    .map(|(i, tag)| {
                        let sel = !modal.input_focused && i == modal.selected;
                        let style = if sel { theme.row_cursor } else { theme.modal_bg };
                        let count = format!("{} stations", tag.station_count);
                        let text = format_two_col(&format!("  {}", tag.name), &count, width);
                        Line::from(Span::styled(text, style))
                    })
                    .collect()
            }
            BrowseLevel::Countries(countries) => {
                let scroll = compute_scroll(modal.selected, visible_rows);
                countries
                    .iter()
                    .enumerate()
                    .skip(scroll)
                    .take(visible_rows)
                    .map(|(i, c)| {
                        let sel = !modal.input_focused && i == modal.selected;
                        let style = if sel { theme.row_cursor } else { theme.modal_bg };
                        let count = format!("{}  {} stations", c.code, c.station_count);
                        let text = format_two_col(&format!("  {}", c.name), &count, width);
                        Line::from(Span::styled(text, style))
                    })
                    .collect()
            }
            BrowseLevel::Stations { items, .. } => {
                if items.is_empty() {
                    vec![Line::from(Span::styled(
                        "  No stations found.",
                        theme.np_detail,
                    ))]
                } else {
                    let scroll = compute_scroll(modal.selected, visible_rows);
                    items
                        .iter()
                        .enumerate()
                        .skip(scroll)
                        .take(visible_rows)
                        .map(|(i, st)| {
                            let sel = !modal.input_focused && i == modal.selected;
                            let added = modal.added_keys.iter().any(|k| k == &st.key());
                            let auditioning = modal
                                .auditioned_key
                                .as_deref()
                                .is_some_and(|k| k == st.key());
                            let style = if sel {
                                theme.row_cursor
                            } else if auditioning {
                                theme.row_playing
                            } else {
                                theme.modal_bg
                            };
                            let mark = if auditioning {
                                "▶"
                            } else if added {
                                "+"
                            } else {
                                " "
                            };
                            let right = if st.country.is_empty() {
                                st.quality_label()
                            } else if st.quality_label().is_empty() {
                                st.country.clone()
                            } else {
                                format!("{} · {}", truncate_cells(&st.country, 18), st.quality_label())
                            };
                            let text = format_two_col(&format!(" {mark} {}", st.name), &right, width);
                            Line::from(Span::styled(text, style))
                        })
                        .collect()
                }
            }
        }
    };

    frame.render_widget(Paragraph::new(lines).style(theme.modal_bg), list_area);

    // Status bar
    let status_text = truncate_cells(&modal.status, chunks[3].width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(" {status_text}"),
            theme.np_detail,
        )))
        .style(theme.modal_bg),
        chunks[3],
    );
}

pub fn render_history_modal(
    frame: &mut Frame,
    area: Rect,
    modal: &HistoryModal,
    theme: &Theme,
) {
    let rect = centered_rect(area, 80, 78, 40, 12);
    frame.render_widget(Clear, rect);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.modal_border_type)
        .border_style(theme.modal_border)
        .style(theme.modal_bg)
        .title(Span::styled(" TRACK HISTORY ", theme.wordmark));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    if inner.height < 3 || inner.width < 16 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(1)])
        .split(inner);

    let visible_rows = chunks[0].height as usize;
    let width = chunks[0].width as usize;

    let lines: Vec<Line> = if modal.entries.is_empty() {
        vec![Line::from(Span::styled(
            " No tracks logged yet. Titles appear here as stations announce them.",
            theme.np_detail,
        ))]
    } else {
        let scroll = compute_scroll(modal.selected, visible_rows);
        modal
            .entries
            .iter()
            .enumerate()
            .skip(scroll)
            .take(visible_rows)
            .map(|(i, tr)| {
                let style = if i == modal.selected {
                    theme.row_cursor
                } else {
                    theme.modal_bg
                };
                let left = format!(" {:<12} {}", tr.when_short(), tr.title);
                let text = format_two_col(&left, &tr.station, width);
                Line::from(Span::styled(text, style))
            })
            .collect()
    };

    frame.render_widget(Paragraph::new(lines).style(theme.modal_bg), chunks[0]);

    let hint = if modal.entries.is_empty() {
        " Esc closes."
    } else {
        " Enter or c copies the highlighted title. Esc closes."
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(hint, theme.np_detail))).style(theme.modal_bg),
        chunks[1],
    );
}

pub fn render_theme_modal(frame: &mut Frame, area: Rect, modal: &ThemeModal, theme: &Theme) {
    let w = area.width.clamp(32, 64);
    let h = area.height.clamp(9, 18);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    );
    frame.render_widget(Clear, rect);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.modal_border_type)
        .border_style(theme.modal_border)
        .style(theme.modal_bg)
        .title(Span::styled(" THEMES (.tcss) ", theme.wordmark));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    if inner.height < 3 || inner.width < 16 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(1)])
        .split(inner);

    let visible_rows = chunks[0].height as usize;
    let width = chunks[0].width as usize;
    let scroll = compute_scroll(modal.selected, visible_rows);

    let lines: Vec<Line> = modal
        .entries
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_rows)
        .map(|(i, entry)| {
            let style = if i == modal.selected {
                theme.row_cursor
            } else {
                theme.modal_bg
            };
            let left = format!("  {:<14} [{}]", entry.info.name, entry.info.group);
            let text = format_two_col(&left, &entry.info.description, width);
            Line::from(Span::styled(text, style))
        })
        .collect();

    frame.render_widget(Paragraph::new(lines).style(theme.modal_bg), chunks[0]);

    let footer = modal
        .warning
        .as_deref()
        .unwrap_or(" ↑/↓ live preview · Enter saves · Esc reverts");
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            truncate_cells(footer, chunks[1].width as usize),
            theme.np_detail,
        )))
        .style(theme.modal_bg),
        chunks[1],
    );
}

fn centered_rect(area: Rect, pct_w: u16, pct_h: u16, min_w: u16, min_h: u16) -> Rect {
    let w = ((area.width as u32 * pct_w as u32) / 100) as u16;
    let h = ((area.height as u32 * pct_h as u32) / 100) as u16;
    let w = w.max(min_w).min(area.width.saturating_sub(2)).max(16);
    let h = h.max(min_h).min(area.height.saturating_sub(2)).max(6);
    Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    )
}

fn compute_scroll(selected: usize, visible: usize) -> usize {
    if visible == 0 || selected < visible {
        0
    } else {
        selected + 1 - visible
    }
}

fn format_two_col(left: &str, right: &str, width: usize) -> String {
    let right_w = UnicodeWidthStr::width(right);
    let show_right = !right.is_empty() && width > right_w + 10;
    let left_room = if show_right {
        width.saturating_sub(right_w + 2)
    } else {
        width
    };
    let left_trunc = truncate_cells(left, left_room);
    let left_w = UnicodeWidthStr::width(left_trunc.as_str());
    if show_right {
        let gap = width.saturating_sub(left_w + right_w);
        format!("{left_trunc}{}{right}", " ".repeat(gap))
    } else {
        let pad = width.saturating_sub(left_w);
        format!("{left_trunc}{}", " ".repeat(pad))
    }
}

fn truncate_cells(text: &str, max_cells: usize) -> String {
    if max_cells == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= max_cells {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let limit = max_cells.saturating_sub(1);
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > limit {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}
