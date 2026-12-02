//! Choosing from a list, on a terminal: one row, or a checkbox on each.
//!
//! Two halves. `Picker` is what the list is and what a key does to it, and knows nothing about
//! terminals, so tests drive it directly. `choose` and `choose_many` draw it with crossterm and
//! feed it keys.
//!
//! `/` searches, as in vim. The list narrows to the rows with what you type in them, and enter
//! stops typing and keeps it narrowed, for j and k and enter as ever. Esc brings every row back.
//! A list that takes text too (`typed`) takes what you typed when no row matches, so `/main~1` is
//! a revision.

use std::io::Write;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::{Attribute, Print, SetAttribute};
use crossterm::{cursor, execute, queue, terminal};

use crate::error::{Refused, Result};
use crate::timing;

/// What a list that takes text makes of it: the value, or why not.
pub type Typed<'a> = &'a dyn Fn(&str) -> (Option<String>, String);

#[derive(Clone, Default)]
pub struct Row {
    /// Which row this is, through searches and expansions.
    id: usize,
    /// Columns, aligned across rows.
    pub cells: Vec<String>,
    /// What choosing it returns.
    pub value: Option<String>,
    /// A label, such as "best guess".
    pub tag: String,
    /// Chosen, it becomes these.
    pub expand: Option<Rc<dyn Fn() -> Vec<Row>>>,
    /// Chosen, it asks for text after this.
    pub prompt: String,
    /// In a checkbox list.
    pub checked: bool,
}

impl Row {
    pub fn new(cells: Vec<String>, value: Option<String>) -> Row {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Row {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            cells,
            value,
            ..Row::default()
        }
    }

    pub fn tag(mut self, tag: impl Into<String>) -> Row {
        self.tag = tag.into();
        self
    }

    pub fn expand(mut self, expand: impl Fn() -> Vec<Row> + 'static) -> Row {
        self.expand = Some(Rc::new(expand));
        self
    }

    pub fn prompt(mut self, prompt: impl Into<String>) -> Row {
        self.prompt = prompt.into();
        self
    }

    #[cfg(test)]
    pub fn checked(mut self, checked: bool) -> Row {
        self.checked = checked;
        self
    }
}

pub struct Picker<'a> {
    pub rows: Vec<Row>,
    pub cursor: usize,
    /// The first row on screen.
    pub top: usize,
    /// Rows on screen.
    pub height: usize,
    /// The text typed so far, while typing.
    pub typing: Option<String>,
    /// What it's typed after.
    pub prompt: String,
    /// One line under the list.
    pub message: String,
    pub chosen: Option<String>,
    pub cancelled: bool,
    pub typed: Option<Typed<'a>>,
    /// The search typed so far, while typing it.
    pub searching: Option<String>,
    /// The search the list is narrowed to.
    pub query: String,
    /// All the rows, while a search shows some.
    pub everything: Option<Vec<Row>>,
    /// A checkbox on each row, and enter only from the last. Getting there means having passed
    /// every row, so every one is a decision made.
    pub checkboxes: bool,
}

/// A key the picker acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A character to type, never a control character.
    Char(char),
    Enter,
    Escape,
    Backspace,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    /// Ctrl-C, which the terminal in raw mode hands over as a key.
    Interrupt,
    /// Ctrl-D.
    EndOfFile,
}

impl Key {
    /// The key crossterm read, or None for one the picker has no use for.
    fn from_event(key: KeyEvent) -> Option<Key> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        Some(match key.code {
            KeyCode::Char('c') if control => Key::Interrupt,
            KeyCode::Char('d') if control => Key::EndOfFile,
            KeyCode::Char('h') if control => Key::Backspace,
            KeyCode::Char('j' | 'm') if control => Key::Enter,
            KeyCode::Char(_) if control => return None,
            KeyCode::Char(c) if !c.is_control() => Key::Char(c),
            KeyCode::Enter => Key::Enter,
            KeyCode::Esc => Key::Escape,
            KeyCode::Backspace => Key::Backspace,
            KeyCode::Up => Key::Up,
            KeyCode::Down => Key::Down,
            KeyCode::PageUp => Key::PageUp,
            KeyCode::PageDown => Key::PageDown,
            KeyCode::Home => Key::Home,
            KeyCode::End => Key::End,
            _ => return None,
        })
    }
}

impl<'a> Picker<'a> {
    pub fn new(
        rows: Vec<Row>,
        cursor: usize,
        typed: Option<Typed<'a>>,
        checkboxes: bool,
    ) -> Picker<'a> {
        Picker::sized(rows, cursor, typed, checkboxes, 10)
    }

    pub fn sized(
        rows: Vec<Row>,
        cursor: usize,
        typed: Option<Typed<'a>>,
        checkboxes: bool,
        height: usize,
    ) -> Picker<'a> {
        let mut picker = Picker {
            cursor: cursor.min(rows.len().saturating_sub(1)),
            rows,
            top: 0,
            height,
            typing: None,
            prompt: "/".into(),
            message: String::new(),
            chosen: None,
            cancelled: false,
            typed,
            searching: None,
            query: String::new(),
            everything: None,
            checkboxes,
        };
        picker.scroll();
        picker
    }

    pub fn done(&self) -> bool {
        self.chosen.is_some() || self.cancelled
    }

    /// Keep the cursor on screen, with the list starting where it can.
    pub fn scroll(&mut self) {
        if self.cursor < self.top {
            self.top = self.cursor;
        } else if self.cursor >= self.top + self.height {
            self.top = self.cursor + 1 - self.height;
        }
    }

    fn move_by(&mut self, by: isize) {
        let last = self.rows.len().saturating_sub(1) as isize;
        self.cursor = (self.cursor as isize + by).clamp(0, last.max(0)) as usize;
        self.message.clear();
        self.scroll();
    }

    pub fn checked(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter(|r| r.checked)
            .filter_map(|r| r.value.clone())
            .collect()
    }

    fn enter(&mut self) {
        let Some(row) = self.rows.get(self.cursor).cloned() else {
            return;
        };
        if self.checkboxes {
            if self.cursor == self.rows.len() - 1 {
                self.chosen = Some(String::new());
            } else {
                self.message = "go through every row first: j to the last, then enter".into();
            }
        } else if !row.prompt.is_empty() && self.typed.is_some() {
            self.typing = Some(String::new());
            self.prompt = row.prompt.clone();
            self.message.clear();
        } else if let Some(expand) = &row.expand {
            if self.everything.is_some() {
                // Its rows go in the whole list.
                self.end_search();
            }
            let at = self
                .rows
                .iter()
                .position(|r| r.id == row.id)
                .unwrap_or(self.cursor);
            self.rows.splice(at..at + 1, expand());
            self.cursor = at.min(self.rows.len().saturating_sub(1));
            self.scroll();
        } else if let Some(value) = &row.value {
            self.chosen = Some(value.clone());
        }
    }

    /// One key.
    pub fn key(&mut self, key: Key) {
        let height = self.height as isize;
        if self.searching.is_some() {
            return self.search_key(key);
        }
        if self.typing.is_some() {
            return self.type_key(key);
        }
        match key {
            Key::Char('j') | Key::Down => self.move_by(1),
            Key::Char('k') | Key::Up => self.move_by(-1),
            Key::Char(' ') if self.checkboxes => {
                if let Some(row) = self.rows.get_mut(self.cursor) {
                    row.checked = !row.checked;
                }
            }
            Key::Char(' ') | Key::PageDown => self.move_by(height),
            Key::PageUp => self.move_by(-height),
            Key::Char('g') | Key::Home => self.move_by(-(self.rows.len() as isize)),
            Key::Char('G') | Key::End => self.move_by(self.rows.len() as isize),
            Key::Enter => self.enter(),
            Key::Escape if self.everything.is_some() => self.end_search(),
            Key::Char('q') | Key::Escape | Key::Interrupt | Key::EndOfFile => {
                self.cancelled = true;
            }
            Key::Char('/') if !self.checkboxes => {
                if self.everything.is_none() {
                    self.everything = Some(self.rows.clone());
                }
                self.searching = Some(self.query.clone());
                self.message.clear();
            }
            _ => {}
        }
    }

    // -- searching

    fn search_key(&mut self, key: Key) {
        let searching = self.searching.clone().unwrap_or_default();
        let height = self.height as isize;
        match key {
            Key::Enter => self.search_enter(),
            Key::Escape | Key::Interrupt => self.end_search(),
            Key::Backspace if searching.is_empty() => self.end_search(),
            Key::Backspace => {
                let mut shorter = searching;
                shorter.pop();
                self.narrow(&shorter);
            }
            Key::Down => self.move_by(1),
            Key::Up => self.move_by(-1),
            Key::PageDown => self.move_by(height),
            Key::PageUp => self.move_by(-height),
            Key::Char(c) => self.narrow(&format!("{searching}{c}")),
            _ => {}
        }
    }

    /// The rows with `text` in them, any case, with the cursor on one that's exactly it, else the
    /// first.
    fn narrow(&mut self, text: &str) {
        self.searching = Some(text.into());
        self.query = text.into();
        let needle = text.to_lowercase();
        let everything = self.everything.as_deref().unwrap_or_default();
        self.rows = everything
            .iter()
            .filter(|r| {
                let mut said = r.cells.clone();
                said.push(r.tag.clone());
                said.join("  ").to_lowercase().contains(&needle)
            })
            .cloned()
            .collect();
        self.cursor = self
            .rows
            .iter()
            .position(|r| r.cells.first().is_some_and(|c| c.to_lowercase() == needle))
            .unwrap_or(0);
        self.top = 0;
        self.scroll();
    }

    /// Back to every row, the cursor on the one it was on.
    fn end_search(&mut self) {
        let here = self.rows.get(self.cursor).map(|r| r.id);
        if let Some(everything) = self.everything.take() {
            self.rows = everything;
        }
        self.searching = None;
        self.query.clear();
        self.cursor = self
            .rows
            .iter()
            .position(|r| Some(r.id) == here)
            .unwrap_or(0);
        self.scroll();
    }

    /// Stop typing, the list kept narrowed. With nothing typed, every row comes back. When
    /// nothing matches, a list that takes text takes it, or says why not.
    fn search_enter(&mut self) {
        let text = self.searching.clone().unwrap_or_default();
        if text.is_empty() {
            self.end_search();
        } else if !self.rows.is_empty() {
            self.searching = None;
        } else if let Some(typed) = self.typed {
            let (value, why) = typed(&text);
            match value {
                Some(value) => self.chosen = Some(value),
                None => {
                    self.message = why;
                    self.end_search();
                }
            }
        }
    }

    fn type_key(&mut self, key: Key) {
        let Some(mut typing) = self.typing.clone() else {
            return;
        };
        match key {
            Key::Enter if typing.is_empty() => self.typing = None,
            Key::Enter => {
                let Some(typed) = self.typed else { return };
                let (value, why) = typed(&typing);
                match value {
                    Some(value) => self.chosen = Some(value),
                    None => {
                        self.message = why;
                        self.typing = None;
                    }
                }
            }
            Key::Escape | Key::Interrupt => self.typing = None,
            Key::Backspace => {
                typing.pop();
                self.typing = Some(typing);
            }
            Key::Char(c) => {
                typing.push(c);
                self.typing = Some(typing);
            }
            _ => {}
        }
    }

    // -- what's on screen

    /// The visible rows as text, and which one has the cursor.
    ///
    /// A tag goes in a column of its own after the first cell, so a long row can't push it off
    /// the screen.
    pub fn lines(&self, width: usize) -> Vec<(String, bool)> {
        let tagged = self.rows.iter().any(|r| !r.tag.is_empty());
        let table: Vec<Vec<&str>> = self
            .rows
            .iter()
            .map(|r| {
                let mut cells: Vec<&str> = r.cells.iter().map(String::as_str).collect();
                if tagged {
                    cells.insert(1.min(cells.len()), &r.tag);
                }
                cells
            })
            .collect();
        let mut widths = vec![0; table.iter().map(Vec::len).max().unwrap_or(0)];
        for cells in &table {
            for (i, c) in cells.iter().enumerate() {
                widths[i] = widths[i].max(c.chars().count());
            }
        }
        let mut out = Vec::new();
        for i in self.top..(self.top + self.height).min(self.rows.len()) {
            let text = table[i]
                .iter()
                .enumerate()
                .map(|(n, c)| format!("{c:<width$}", width = widths[n]))
                .collect::<Vec<_>>()
                .join("  ");
            let mut mark = if i == self.cursor { "> " } else { "  " }.to_string();
            if self.checkboxes {
                mark.push_str(if self.rows[i].checked { "[x] " } else { "[ ] " });
            }
            let line = format!("{mark}{}", text.trim_end());
            out.push((
                line.chars().take(width.saturating_sub(1)).collect(),
                i == self.cursor,
            ));
        }
        out
    }

    pub fn footer(&self) -> String {
        if let Some(searching) = &self.searching {
            if !self.rows.is_empty() || searching.is_empty() {
                return format!("/{searching}");
            }
            let takes = if self.typed.is_some() {
                "; enter takes it as typed"
            } else {
                ""
            };
            return format!("/{searching}   no match{takes}");
        }
        if self.everything.is_some() && self.message.is_empty() {
            return format!(
                "/{}   j/k move   enter choose   / edit   esc all rows",
                self.query
            );
        }
        if let Some(typing) = &self.typing {
            return format!("{}{typing}", self.prompt);
        }
        if !self.message.is_empty() {
            return self.message.clone();
        }
        if self.checkboxes {
            return "j/k move   space toggles   enter on the last row confirms   q/esc cancel"
                .into();
        }
        "j/k move   enter choose   / search   q/esc cancel".into()
    }
}

/// Draw the list, and return what was chosen. Refused when cancelled.
pub fn choose(
    header: &[String],
    rows: Vec<Row>,
    cursor: usize,
    typed: Option<Typed>,
    cancelled: &str,
) -> Result<String> {
    let picker = show(Picker::new(rows, cursor, typed, false), header)?;
    picker.chosen.ok_or_else(|| Refused(cancelled.into()))
}

/// Checkboxes, confirmed from the last row. The values left checked.
pub fn choose_many(header: &[String], rows: Vec<Row>, cancelled: &str) -> Result<Vec<String>> {
    let picker = show(Picker::new(rows, 0, None, true), header)?;
    if picker.chosen.is_none() {
        return Err(Refused(cancelled.into()));
    }
    Ok(picker.checked())
}

/// The terminal's size: $COLUMNS and $LINES if they're set, else the terminal's own, else 80 by
/// 24. The variables first, as curses had it, so a size can be forced.
fn size() -> (usize, usize) {
    let env = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n > 0)
    };
    let (width, height) = terminal::size().unwrap_or((0, 0));
    let or = |given: u16, default: usize| {
        if given > 0 {
            usize::from(given)
        } else {
            default
        }
    };
    (
        env("COLUMNS").unwrap_or(or(width, 80)),
        env("LINES").unwrap_or(or(height, 24)),
    )
}

fn draw(out: &mut impl Write, picker: &mut Picker, header: &[String]) -> std::io::Result<()> {
    let (width, height) = size();
    picker.height = height.saturating_sub(header.len() + 2).max(1);
    picker.scroll();
    let clip = |text: &str| -> String { text.chars().take(width.saturating_sub(1)).collect() };
    queue!(out, terminal::Clear(terminal::ClearType::All))?;
    let mut y = 0;
    for line in header {
        queue!(out, cursor::MoveTo(0, y as u16), Print(clip(line)))?;
        y += 1;
    }
    for (text, here) in picker.lines(width) {
        queue!(out, cursor::MoveTo(0, y as u16))?;
        if here {
            queue!(
                out,
                SetAttribute(Attribute::Reverse),
                Print(clip(&text)),
                SetAttribute(Attribute::Reset)
            )?;
        } else {
            queue!(out, Print(clip(&text)))?;
        }
        y += 1;
    }
    let footer = (y + 1).min(height.saturating_sub(1));
    queue!(
        out,
        cursor::MoveTo(0, footer as u16),
        SetAttribute(Attribute::Dim),
        Print(clip(&picker.footer())),
        SetAttribute(Attribute::Reset)
    )?;
    out.flush()
}

/// Draw the list and feed it keys until it's done.
fn show<'a>(mut picker: Picker<'a>, header: &[String]) -> Result<Picker<'a>> {
    let mut out = std::io::stdout();
    let shown = timing::waiting(|| -> std::io::Result<()> {
        terminal::enable_raw_mode()?;
        let drawn = execute!(out, terminal::EnterAlternateScreen, cursor::Hide).and_then(|()| {
            while !picker.done() {
                draw(&mut out, &mut picker, header)?;
                if let Event::Key(key) = event::read()?
                    && key.kind != KeyEventKind::Release
                    && let Some(key) = Key::from_event(key)
                {
                    picker.key(key);
                }
            }
            Ok(())
        });
        let _ = execute!(out, cursor::Show, terminal::LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
        drawn
    });
    shown.map_err(|error| Refused(format!("the terminal: {error}")))?;
    Ok(picker)
}

#[cfg(test)]
mod tests {
    use super::{Key, Picker, Row};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn keys_from_the_terminal_are_what_the_picker_acts_on() {
        let key = |code, modifiers| Key::from_event(KeyEvent::new(code, modifiers));
        let (none, control) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
        assert_eq!(key(KeyCode::Char('x'), none), Some(Key::Char('x')));
        assert_eq!(key(KeyCode::Char('c'), control), Some(Key::Interrupt));
        assert_eq!(key(KeyCode::Char('d'), control), Some(Key::EndOfFile));
        assert_eq!(key(KeyCode::Char('h'), control), Some(Key::Backspace));
        assert_eq!(key(KeyCode::Char('m'), control), Some(Key::Enter));
        assert_eq!(key(KeyCode::Enter, none), Some(Key::Enter));
        assert_eq!(key(KeyCode::PageDown, none), Some(Key::PageDown));
        // Not typed as the letter it's on, as it used to be.
        assert_eq!(key(KeyCode::Char('a'), control), None);
        assert_eq!(key(KeyCode::Tab, none), None);
        assert_eq!(key(KeyCode::Left, none), None);
    }

    fn rows(n: usize) -> Vec<Row> {
        (0..n)
            .map(|i| Row::new(vec![i.to_string()], Some(i.to_string())))
            .collect()
    }

    fn row(cells: &[&str], value: &str) -> Row {
        Row::new(
            cells.iter().map(|c| c.to_string()).collect(),
            Some(value.into()),
        )
    }

    fn keys(p: &mut Picker, keys: &[Key]) {
        for k in keys {
            p.key(*k);
        }
    }

    /// The key a character stands for in these tests, as a terminal in raw mode sends it.
    fn typed(c: char) -> Key {
        match c {
            '\n' | '\r' => Key::Enter,
            '\x1b' => Key::Escape,
            '\x7f' => Key::Backspace,
            '\x03' => Key::Interrupt,
            '\x04' => Key::EndOfFile,
            c => Key::Char(c),
        }
    }

    fn chars(p: &mut Picker, text: &str) {
        for c in text.chars() {
            p.key(typed(c));
        }
    }

    fn values(p: &Picker) -> Vec<String> {
        p.rows.iter().filter_map(|r| r.value.clone()).collect()
    }

    fn no(_: &str) -> (Option<String>, String) {
        (None, "no".into())
    }

    fn cannot(text: &str) -> (Option<String>, String) {
        (None, format!("cannot resolve {text}"))
    }

    fn itself(text: &str) -> (Option<String>, String) {
        (Some(text.into()), String::new())
    }

    #[test]
    fn a_cursor_past_the_end_starts_on_the_last_row() {
        assert_eq!(Picker::new(rows(3), 10, None, false).cursor, 2);
    }

    #[test]
    fn moving_clears_a_message() {
        let mut p = Picker::new(rows(2), 0, Some(&no), false);
        chars(&mut p, "/x\n");
        assert_eq!(p.footer(), "no");
        p.key(Key::Char('j'));
        assert_ne!(p.footer(), "no");
    }

    #[test]
    fn a_row_that_expands_to_nothing_leaves_the_cursor_on_the_list() {
        let more = Row::new(vec!["more".into()], None).expand(Vec::new);
        let mut p = Picker::new(vec![row(&["a"], "a"), more], 1, None, false);
        p.key(Key::Enter);
        assert_eq!(p.cursor, 0);
        p.key(Key::Enter);
        assert_eq!(p.chosen.as_deref(), Some("a"));
    }

    #[test]
    fn typing_ignores_keys_that_are_not_characters() {
        let mut p = Picker::new(rows(2), 0, Some(&itself), false);
        keys(
            &mut p,
            &[
                Key::Char('/'),
                Key::Char('a'),
                Key::Home,
                Key::End,
                Key::Char('b'),
            ],
        );
        assert_eq!(p.footer(), "/ab   no match; enter takes it as typed");
    }

    #[test]
    fn columns_line_up_and_the_cursor_row_is_marked() {
        let p = Picker::new(
            vec![row(&["a", "x"], "a"), row(&["bbb", "y"], "b")],
            1,
            None,
            false,
        );
        assert_eq!(
            p.lines(80),
            vec![
                ("  a    x".to_string(), false),
                ("> bbb  y".to_string(), true)
            ]
        );
    }

    #[test]
    fn a_checkbox_shows_whether_it_is_ticked() {
        let p = Picker::new(
            vec![row(&["a"], "a").checked(true), row(&["b"], "b")],
            0,
            None,
            true,
        );
        let texts: Vec<String> = p.lines(80).into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts, ["> [x] a", "  [ ] b"]);
    }

    #[test]
    fn moving_stops_at_the_ends() {
        let mut p = Picker::new(rows(3), 0, None, false);
        p.key(Key::Char('k'));
        assert_eq!(p.cursor, 0);
        chars(&mut p, "jjjjj");
        assert_eq!(p.cursor, 2);
    }

    #[test]
    fn a_page_at_a_time_and_straight_to_the_end() {
        let mut p = Picker::sized(rows(20), 0, None, false, 5);
        p.key(Key::PageDown);
        assert_eq!(p.cursor, 5);
        p.key(Key::PageUp);
        assert_eq!(p.cursor, 0);
        p.key(Key::Char('G'));
        assert_eq!((p.cursor, p.top), (19, 15));
    }

    #[test]
    fn the_list_scrolls_to_keep_the_cursor_on_screen() {
        let mut p = Picker::sized(rows(20), 15, None, false, 5);
        assert_eq!(p.top, 11);
        p.key(Key::Char('g'));
        assert_eq!((p.cursor, p.top), (0, 0));
    }

    #[test]
    fn enter_on_an_expanding_row_puts_its_rows_in_its_place() {
        let more = Row::new(vec!["<show local>".into()], None).expand(|| rows(2));
        let mut p = Picker::new(vec![row(&["a"], "a"), more], 1, None, false);
        p.key(Key::Enter);
        assert_eq!(p.chosen, None);
        assert_eq!(values(&p), ["a", "0", "1"]);
        p.key(Key::Enter);
        assert_eq!(p.chosen.as_deref(), Some("0"));
    }

    #[test]
    fn typing_something_unknown_says_why_and_keeps_the_list() {
        let mut p = Picker::new(rows(2), 0, Some(&cannot), false);
        chars(&mut p, "/xy\x7f");
        assert_eq!(p.footer(), "/x   no match; enter takes it as typed");
        p.key(Key::Enter);
        assert!(!p.done());
        assert_eq!(p.footer(), "cannot resolve x");
    }

    #[test]
    fn enter_with_nothing_typed_goes_back_to_the_list() {
        let asked = std::cell::RefCell::new(Vec::new());
        let typed = |text: &str| {
            asked.borrow_mut().push(text.to_string());
            (None, "no".to_string())
        };
        let mut p = Picker::new(rows(2), 0, Some(&typed), false);
        p.key(Key::Char('/'));
        p.key(Key::Enter);
        assert_eq!(p.searching, None);
        assert!(asked.borrow().is_empty());
        assert_eq!(
            p.footer(),
            "j/k move   enter choose   / search   q/esc cancel"
        );
        assert!(!p.done());
    }

    #[test]
    fn slash_narrows_the_list_and_enter_keeps_it_for_j_and_k() {
        let rows = vec![
            row(&["main", "x"], "m"),
            row(&["feature", "y"], "f"),
            row(&["other", "y"], "o").tag("best guess"),
        ];
        let mut p = Picker::new(rows, 0, None, false);
        chars(&mut p, "/Y\n");
        assert_eq!(values(&p), ["f", "o"]);
        assert_eq!(
            p.footer(),
            "/Y   j/k move   enter choose   / edit   esc all rows"
        );
        p.key(Key::Char('j'));
        assert!(!p.done());
        p.key(Key::Enter);
        assert_eq!(p.chosen.as_deref(), Some("o"));
    }

    #[test]
    fn search_matches_tags_and_prefers_a_row_that_is_exactly_it() {
        let rows = vec![
            row(&["main2"], "2"),
            row(&["main"], "m"),
            row(&["x"], "x").tag("best guess"),
        ];
        let mut p = Picker::new(rows, 0, None, false);
        chars(&mut p, "/main");
        assert_eq!(p.rows[p.cursor].value.as_deref(), Some("m"));
        chars(&mut p, "\x1b/guess");
        assert_eq!(values(&p), ["x"]);
    }

    #[test]
    fn slash_again_edits_the_search() {
        let mut p = Picker::new(rows(12), 0, None, false);
        chars(&mut p, "/1\n/");
        assert_eq!(p.footer(), "/1");
        chars(&mut p, "1\n");
        assert_eq!(values(&p), ["11"]);
    }

    #[test]
    fn escape_brings_back_every_row_with_the_cursor_where_it_was() {
        for keys in ["/3\x1b", "/3\n\x1b"] {
            let mut p = Picker::new(rows(5), 0, None, false);
            chars(&mut p, keys);
            assert_eq!(
                (p.rows.len(), p.cursor, &p.searching, p.everything.is_none()),
                (5, 3, &None, true),
                "{keys:?}"
            );
            assert!(!p.done());
        }
    }

    #[test]
    fn escape_with_every_row_shown_cancels_as_ever() {
        let mut p = Picker::new(rows(2), 0, None, false);
        p.key(Key::Escape);
        assert!(p.cancelled);
    }

    #[test]
    fn backspace_past_the_start_ends_the_search() {
        let mut p = Picker::new(rows(3), 0, None, false);
        keys(
            &mut p,
            &[
                Key::Char('/'),
                Key::Char('1'),
                Key::Backspace,
                Key::Backspace,
            ],
        );
        assert_eq!(p.searching, None);
        assert_eq!(p.rows.len(), 3);
    }

    #[test]
    fn with_no_match_enter_does_nothing_in_a_list_that_takes_no_text() {
        let mut p = Picker::new(rows(2), 0, None, false);
        chars(&mut p, "/zz");
        assert_eq!(p.footer(), "/zz   no match");
        p.key(Key::Enter);
        assert!(!p.done());
    }

    #[test]
    fn a_list_that_takes_text_takes_it_when_nothing_matches() {
        let typed = |text: &str| {
            (
                (text == "main~1").then(|| "m1".to_string()),
                format!("cannot resolve {text}"),
            )
        };
        let list = || {
            vec![
                row(&["abc", "(main) x"], "m"),
                row(&["def", "Merge main"], "d"),
            ]
        };
        let mut p = Picker::new(list(), 0, Some(&typed), false);
        chars(&mut p, "/main~1\n");
        assert_eq!(p.chosen.as_deref(), Some("m1"));
        let mut p = Picker::new(list(), 0, Some(&typed), false);
        chars(&mut p, "/nope\n");
        assert_eq!(
            (p.done(), p.footer(), p.rows.len()),
            (false, "cannot resolve nope".to_string(), 2)
        );
    }

    #[test]
    fn an_expanding_row_found_by_search_expands_in_the_whole_list() {
        let more = Row::new(vec!["<show local>".into()], None).expand(|| rows(2));
        let mut p = Picker::new(vec![row(&["a"], "a"), more], 0, None, false);
        chars(&mut p, "/local\n\n");
        assert_eq!(values(&p), ["a", "0", "1"]);
        assert!(p.everything.is_none());
    }

    #[test]
    fn checkboxes_have_no_search() {
        let mut p = Picker::new(rows(2), 0, None, true);
        p.key(Key::Char('/'));
        assert_eq!(p.searching, None);
    }

    #[test]
    fn a_row_with_a_prompt_asks_for_text_when_chosen() {
        let new = Row::new(vec!["<new branch>".into()], None).prompt("new branch: ");
        let mut list = vec![new];
        list.extend(rows(2));
        let typed = |text: &str| (Some(format!("new:{text}")), String::new());
        let mut p = Picker::new(list, 0, Some(&typed), false);
        p.key(Key::Enter);
        assert_eq!(p.footer(), "new branch: ");
        chars(&mut p, "x\n");
        assert_eq!(p.chosen.as_deref(), Some("new:x"));
    }

    fn checkboxes() -> Picker<'static> {
        Picker::new(
            ["a", "b", "c"].iter().map(|a| row(&[a], a)).collect(),
            0,
            None,
            true,
        )
    }

    #[test]
    fn space_toggles_the_row_under_the_cursor() {
        let mut p = checkboxes();
        chars(&mut p, " j  j");
        assert_eq!(p.checked(), ["a"]);
    }

    #[test]
    fn the_footer_says_how_to_confirm() {
        assert!(
            checkboxes()
                .footer()
                .contains("enter on the last row confirms")
        );
    }

    #[test]
    fn enter_before_the_last_row_says_why_and_does_nothing() {
        let mut p = checkboxes();
        chars(&mut p, "j\n");
        assert!(!p.done());
        assert!(p.footer().contains("every row"));
    }

    #[test]
    fn enter_on_the_last_row_confirms_what_is_checked() {
        let mut p = checkboxes();
        chars(&mut p, "j jj \n");
        assert!(p.done());
        assert_eq!(p.checked(), ["b", "c"]);
    }

    #[test]
    fn nothing_checked_is_an_answer_too() {
        let mut p = checkboxes();
        chars(&mut p, "jj\n");
        assert!(p.done());
        assert!(p.checked().is_empty());
    }
}
