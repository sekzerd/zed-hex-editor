//! Interactive full-screen hex editor.
//!
//! The viewport is the only thing ever read: each frame asks the document for
//! the bytes of the visible rows, so scrolling through a 100 GB image costs the
//! same as scrolling through a 100 byte file.

use std::io::{self, Write};
use std::path::PathBuf;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::{
    Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute, queue};

use hex_core::{find_all, parse_input, HexDocument, InputFormat};

const BYTES_PER_ROW: u64 = 16;
const MAX_MATCHES: usize = 10_000;

pub fn run(path: PathBuf) -> Result<(), String> {
    let doc =
        HexDocument::open_or_create(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let mut app = App::new(doc, path);
    let _guard = TerminalGuard::enter().map_err(|err| err.to_string())?;

    loop {
        app.draw().map_err(|err| err.to_string())?;
        if app.quit {
            break;
        }
        if let Event::Key(key) = event::read().map_err(|err| err.to_string())? {
            app.on_key(key);
        }
    }
    Ok(())
}

/// Restores the terminal even if the editor panics.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, cursor::Hide)?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), LeaveAlternateScreen, cursor::Show);
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Hex,
    Ascii,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ByteStyle {
    Normal,
    Selected,
    Cursor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Prompt {
    Goto,
    Search,
    SaveAs,
    Quit,
}

struct App {
    doc: HexDocument,
    path: PathBuf,
    cursor: u64,
    anchor: Option<u64>,
    top_row: u64,
    focus: Focus,
    nibble: u8,
    prompt: Option<Prompt>,
    input: String,
    message: String,
    matches: Vec<u64>,
    match_index: usize,
    window: Vec<u8>,
    quit: bool,
}

impl App {
    fn new(doc: HexDocument, path: PathBuf) -> Self {
        Self {
            doc,
            path,
            cursor: 0,
            anchor: None,
            top_row: 0,
            focus: Focus::Hex,
            nibble: 0,
            prompt: None,
            input: String::new(),
            message: String::new(),
            matches: Vec::new(),
            match_index: 0,
            window: Vec::new(),
            quit: false,
        }
    }

    // ---- rendering -------------------------------------------------------

    fn draw(&mut self) -> io::Result<()> {
        let (width, height) = terminal::size()?;
        let width = width.max(20) as usize;
        let data_rows = height.saturating_sub(2).max(1) as u64;

        let cursor_row = self.cursor / BYTES_PER_ROW;
        if cursor_row < self.top_row {
            self.top_row = cursor_row;
        } else if cursor_row >= self.top_row + data_rows {
            self.top_row = cursor_row + 1 - data_rows;
        }

        let offset_width = if self.doc.len() > u32::MAX as u64 {
            16
        } else {
            8
        };
        let start = self.top_row * BYTES_PER_ROW;
        let want = (data_rows * BYTES_PER_ROW).min(self.doc.len().saturating_sub(start));
        self.window.resize(want as usize, 0);
        let read = if want > 0 {
            self.doc.read_at(start, &mut self.window)?
        } else {
            0
        };

        let mut out = io::stdout().lock();
        queue!(out, cursor::Hide)?;

        let dirty = if self.doc.is_dirty() {
            "  [modified]"
        } else {
            ""
        };
        let header = format!(
            " {}  {} bytes{}",
            self.path.display(),
            self.doc.len(),
            dirty
        );
        queue!(
            out,
            cursor::MoveTo(0, 0),
            SetBackgroundColor(Color::DarkGrey),
            SetForegroundColor(Color::White),
            SetAttribute(Attribute::Bold),
            Print(pad_to(&header, width)),
            SetAttribute(Attribute::Reset),
            ResetColor,
        )?;

        for row in 0..data_rows {
            self.draw_row(
                &mut out,
                1 + row as u16,
                row,
                start,
                read,
                offset_width,
                width,
            )?;
        }

        self.draw_status(&mut out, height.saturating_sub(1), width)?;
        out.flush()
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_row(
        &self,
        out: &mut impl Write,
        y: u16,
        row: u64,
        start: u64,
        read: usize,
        offset_width: usize,
        width: usize,
    ) -> io::Result<()> {
        let row_start = (self.top_row + row) * BYTES_PER_ROW;
        let index = (row_start - start) as usize;
        let available = read.saturating_sub(index).min(BYTES_PER_ROW as usize);
        let bytes = if available == 0 {
            &[][..]
        } else {
            &self.window[index..index + available]
        };

        queue!(out, cursor::MoveTo(0, y))?;
        queue!(
            out,
            SetAttribute(Attribute::Reset),
            SetBackgroundColor(Color::Reset),
            SetForegroundColor(Color::DarkGrey),
            Print(format!("{:0w$X}", row_start, w = offset_width)),
            Print("  "),
        )?;

        for i in 0..BYTES_PER_ROW as usize {
            if i > 0 {
                queue!(out, Print(" "))?;
            }
            match bytes.get(i) {
                Some(byte) => self.draw_hex_byte(out, row_start + i as u64, *byte)?,
                None => queue!(
                    out,
                    SetAttribute(Attribute::Reset),
                    SetBackgroundColor(Color::Reset),
                    SetForegroundColor(Color::DarkGrey),
                    Print("  "),
                )?,
            }
        }

        queue!(
            out,
            SetAttribute(Attribute::Reset),
            SetBackgroundColor(Color::Reset),
            SetForegroundColor(Color::DarkGrey),
            Print("  |"),
        )?;

        for i in 0..BYTES_PER_ROW as usize {
            match bytes.get(i) {
                Some(byte) => {
                    apply_style(out, self.style_of(row_start + i as u64))?;
                    let ch = if (0x20..=0x7e).contains(byte) {
                        *byte as char
                    } else {
                        '.'
                    };
                    queue!(out, Print(ch))?;
                }
                None => queue!(
                    out,
                    SetAttribute(Attribute::Reset),
                    SetBackgroundColor(Color::Reset),
                    SetForegroundColor(Color::DarkGrey),
                    Print(' '),
                )?,
            }
        }

        queue!(
            out,
            SetAttribute(Attribute::Reset),
            SetBackgroundColor(Color::Reset),
            SetForegroundColor(Color::DarkGrey),
            Print("|"),
        )?;

        let used =
            offset_width + 2 + (BYTES_PER_ROW as usize * 3 - 1) + 2 + BYTES_PER_ROW as usize + 2;
        if width > used {
            queue!(out, Print(" ".repeat(width - used)))?;
        }
        Ok(())
    }

    fn draw_hex_byte(&self, out: &mut impl Write, offset: u64, byte: u8) -> io::Result<()> {
        let style = self.style_of(offset);
        if style == ByteStyle::Cursor && self.focus == Focus::Hex {
            queue!(
                out,
                SetAttribute(Attribute::Reset),
                SetBackgroundColor(Color::Grey),
                SetForegroundColor(Color::Black),
            )?;
            let high = char::from_digit((byte >> 4) as u32, 16).unwrap_or('0');
            let low = char::from_digit((byte & 0x0f) as u32, 16).unwrap_or('0');
            if self.nibble == 0 {
                queue!(
                    out,
                    SetAttribute(Attribute::Underlined),
                    Print(high),
                    SetAttribute(Attribute::NoUnderline),
                    Print(low),
                )?;
            } else {
                queue!(
                    out,
                    Print(high),
                    SetAttribute(Attribute::Underlined),
                    Print(low),
                    SetAttribute(Attribute::NoUnderline),
                )?;
            }
        } else {
            apply_style(out, style)?;
            queue!(out, Print(format!("{byte:02x}")))?;
        }
        Ok(())
    }

    fn draw_status(&self, out: &mut impl Write, y: u16, width: usize) -> io::Result<()> {
        let text = match self.prompt {
            Some(Prompt::Quit) => {
                "unsaved changes — (y) save and quit, (n) discard, (esc) cancel".to_string()
            }
            Some(prompt) => {
                let label = match prompt {
                    Prompt::Goto => "goto offset: ",
                    Prompt::Search => "search (h: prefix for hex): ",
                    Prompt::SaveAs => "save as: ",
                    Prompt::Quit => unreachable!(),
                };
                format!("{label}{}", self.input)
            }
            None => {
                let selection = match self.selection() {
                    Some((low, high)) => format!("  sel {} bytes", high - low + 1),
                    None => String::new(),
                };
                let matches = if self.matches.is_empty() {
                    String::new()
                } else {
                    format!("  match {}/{}", self.match_index + 1, self.matches.len())
                };
                let message = if self.message.is_empty() {
                    String::new()
                } else {
                    format!("  {}", self.message)
                };
                format!(
                    " 0x{:X}  of {} bytes  {}{}{}{}",
                    self.cursor,
                    self.doc.len(),
                    match self.focus {
                        Focus::Hex => "hex",
                        Focus::Ascii => "ascii",
                    },
                    selection,
                    matches,
                    message,
                )
            }
        };

        queue!(
            out,
            cursor::MoveTo(0, y),
            SetBackgroundColor(Color::DarkGrey),
            SetForegroundColor(Color::White),
            Print(pad_to(&text, width)),
            SetAttribute(Attribute::Reset),
            ResetColor,
        )
    }

    fn style_of(&self, offset: u64) -> ByteStyle {
        if offset == self.cursor {
            ByteStyle::Cursor
        } else if self.is_selected(offset) {
            ByteStyle::Selected
        } else {
            ByteStyle::Normal
        }
    }

    fn selection(&self) -> Option<(u64, u64)> {
        let anchor = self.anchor?;
        if anchor == self.cursor {
            return None;
        }
        Some(if anchor <= self.cursor {
            (anchor, self.cursor)
        } else {
            (self.cursor, anchor)
        })
    }

    fn is_selected(&self, offset: u64) -> bool {
        match self.selection() {
            Some((low, high)) => offset >= low && offset <= high,
            None => false,
        }
    }

    // ---- input -----------------------------------------------------------

    fn on_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        if self.prompt.is_some() {
            self.on_prompt_key(key);
            return;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => self.request_quit(),
            KeyCode::Char('q') if ctrl => self.request_quit(),
            KeyCode::Char('s') if ctrl => self.save(),
            KeyCode::Char('w') if ctrl => self.start_prompt(Prompt::SaveAs),
            KeyCode::Char('z') if ctrl => self.undo(),
            KeyCode::Char('y') if ctrl => self.redo(),
            KeyCode::Char('g') if ctrl => self.start_prompt(Prompt::Goto),
            KeyCode::Char('f') if ctrl => self.start_prompt(Prompt::Search),
            KeyCode::Char('n') if ctrl => self.next_match(),
            KeyCode::Char('p') if ctrl => self.prev_match(),
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Hex => Focus::Ascii,
                    Focus::Ascii => Focus::Hex,
                };
            }
            KeyCode::Esc => {
                self.anchor = None;
                self.message.clear();
            }
            KeyCode::Home if ctrl => {
                self.cursor = 0;
                self.nibble = 0;
            }
            KeyCode::End if ctrl => {
                self.cursor = self.doc.len();
                self.nibble = 0;
            }
            KeyCode::Left => self.move_by(-1),
            KeyCode::Right => self.move_by(1),
            KeyCode::Up => self.move_rows(-1),
            KeyCode::Down => self.move_rows(1),
            KeyCode::PageUp => {
                let rows = self.page_rows() as i64;
                self.move_rows(-rows)
            }
            KeyCode::PageDown => {
                let rows = self.page_rows() as i64;
                self.move_rows(rows)
            }
            KeyCode::Home => self.move_to_row_start(),
            KeyCode::End => self.move_to_row_end(),
            KeyCode::Delete => self.delete_byte(),
            KeyCode::Insert => self.insert_byte(),
            KeyCode::Backspace => self.move_by(-1),
            KeyCode::Char(ch) if !ctrl => self.type_char(ch),
            _ => {}
        }
    }

    fn on_prompt_key(&mut self, key: KeyEvent) {
        if self.prompt == Some(Prompt::Quit) {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.save();
                    if !self.doc.is_dirty() {
                        self.quit = true;
                    }
                    self.prompt = None;
                }
                KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.quit = true;
                    self.prompt = None;
                }
                KeyCode::Esc => {
                    self.prompt = None;
                    self.message = "quit cancelled".to_string();
                }
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Esc => {
                self.prompt = None;
                self.input.clear();
            }
            KeyCode::Enter => self.submit_prompt(),
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(ch) => self.input.push(ch),
            _ => {}
        }
    }

    fn submit_prompt(&mut self) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        let input = std::mem::take(&mut self.input);

        match prompt {
            Prompt::Goto => match crate::parse_number(&input) {
                Ok(offset) => {
                    self.cursor = offset.min(self.doc.len());
                    self.nibble = 0;
                    self.message = format!("jumped to 0x{:X}", self.cursor);
                }
                Err(err) => self.message = err,
            },
            Prompt::Search => self.run_search(&input),
            Prompt::SaveAs => {
                if input.is_empty() {
                    self.message = "save cancelled".to_string();
                    return;
                }
                match self.doc.save_as(&input) {
                    Ok(()) => {
                        self.path = PathBuf::from(&input);
                        self.message = format!("saved to {input}");
                    }
                    Err(err) => self.message = format!("save failed: {err}"),
                }
            }
            Prompt::Quit => {}
        }
    }

    fn run_search(&mut self, input: &str) {
        let needle = match input.strip_prefix("h:") {
            Some(rest) => parse_input(rest, InputFormat::Hex),
            None => Ok(input.as_bytes().to_vec()),
        };

        match needle {
            Ok(needle) if !needle.is_empty() => {
                self.matches = find_all(&self.doc, &needle, 0, MAX_MATCHES);
                self.match_index = 0;
                match self.matches.first().copied() {
                    Some(first) => {
                        self.cursor = first;
                        self.nibble = 0;
                        self.message = format!("{} match(es)", self.matches.len());
                    }
                    None => self.message = "no matches".to_string(),
                }
            }
            Ok(_) => self.message = "empty pattern".to_string(),
            Err(err) => self.message = err,
        }
    }

    fn next_match(&mut self) {
        if self.matches.is_empty() {
            self.message = "no matches".to_string();
            return;
        }
        self.match_index = (self.match_index + 1) % self.matches.len();
        self.cursor = self.matches[self.match_index];
        self.nibble = 0;
    }

    fn prev_match(&mut self) {
        if self.matches.is_empty() {
            self.message = "no matches".to_string();
            return;
        }
        self.match_index = (self.match_index + self.matches.len() - 1) % self.matches.len();
        self.cursor = self.matches[self.match_index];
        self.nibble = 0;
    }

    // ---- editing ---------------------------------------------------------

    fn type_char(&mut self, ch: char) {
        match self.focus {
            Focus::Hex => {
                if let Some(digit) = ch.to_digit(16) {
                    self.edit_nibble(digit as u8);
                }
            }
            Focus::Ascii => {
                let code = ch as u32;
                if (0x20..=0x7e).contains(&code) {
                    self.write_byte(self.cursor, code as u8);
                    self.cursor += 1;
                    self.clamp_cursor();
                    self.nibble = 0;
                }
            }
        }
    }

    fn edit_nibble(&mut self, digit: u8) {
        let offset = self.cursor;
        let current = self.doc.read_byte(offset).unwrap_or(0);
        let value = if self.nibble == 0 {
            (digit << 4) | (current & 0x0f)
        } else {
            (current & 0xf0) | digit
        };
        self.write_byte(offset, value);
        if self.nibble == 0 {
            self.nibble = 1;
            self.cursor = offset;
        } else {
            self.nibble = 0;
            self.cursor = offset + 1;
        }
        self.clamp_cursor();
    }

    fn write_byte(&mut self, offset: u64, value: u8) {
        if offset >= self.doc.len() {
            self.doc.insert(self.doc.len(), &[value]);
        } else {
            self.doc.overwrite(offset, &[value]);
        }
    }

    fn delete_byte(&mut self) {
        if self.cursor < self.doc.len() {
            self.doc.delete(self.cursor, 1);
            self.clamp_cursor();
            self.message = "byte deleted".to_string();
        }
    }

    fn insert_byte(&mut self) {
        self.doc.insert(self.cursor, &[0]);
        self.cursor += 1;
        self.clamp_cursor();
        self.message = "byte inserted".to_string();
    }

    fn undo(&mut self) {
        if self.doc.undo() {
            self.clamp_cursor();
            self.message = "undo".to_string();
        } else {
            self.message = "nothing to undo".to_string();
        }
    }

    fn redo(&mut self) {
        if self.doc.redo() {
            self.clamp_cursor();
            self.message = "redo".to_string();
        } else {
            self.message = "nothing to redo".to_string();
        }
    }

    fn save(&mut self) {
        match self.doc.save() {
            Ok(()) => self.message = format!("saved {} bytes", self.doc.len()),
            Err(err) => self.message = format!("save failed: {err}"),
        }
    }

    fn request_quit(&mut self) {
        if self.doc.is_dirty() {
            self.start_prompt(Prompt::Quit);
        } else {
            self.quit = true;
        }
    }

    fn start_prompt(&mut self, prompt: Prompt) {
        self.prompt = Some(prompt);
        self.input.clear();
    }

    // ---- movement --------------------------------------------------------

    fn move_by(&mut self, delta: i64) {
        let len = self.doc.len() as i64;
        self.cursor = (self.cursor as i64 + delta).clamp(0, len) as u64;
        self.nibble = 0;
    }

    fn move_rows(&mut self, delta: i64) {
        let row = (self.cursor / BYTES_PER_ROW) as i64;
        let column = self.cursor % BYTES_PER_ROW;
        let target = (row + delta).max(0) as u64;
        self.cursor = (target * BYTES_PER_ROW + column).min(self.doc.len());
        self.nibble = 0;
    }

    fn move_to_row_start(&mut self) {
        self.cursor = (self.cursor / BYTES_PER_ROW) * BYTES_PER_ROW;
        self.nibble = 0;
    }

    fn move_to_row_end(&mut self) {
        let row = self.cursor / BYTES_PER_ROW;
        self.cursor = ((row + 1) * BYTES_PER_ROW - 1).min(self.doc.len());
        self.nibble = 0;
    }

    fn clamp_cursor(&mut self) {
        self.cursor = self.cursor.min(self.doc.len());
    }

    fn page_rows(&self) -> u64 {
        terminal::size()
            .map(|(_, height)| height.saturating_sub(2).max(1) as u64)
            .unwrap_or(20)
    }
}

fn apply_style(out: &mut impl Write, style: ByteStyle) -> io::Result<()> {
    match style {
        ByteStyle::Normal => queue!(
            out,
            SetAttribute(Attribute::Reset),
            SetBackgroundColor(Color::Reset),
            SetForegroundColor(Color::Grey),
        )?,
        ByteStyle::Selected => queue!(
            out,
            SetAttribute(Attribute::Reset),
            SetBackgroundColor(Color::DarkBlue),
            SetForegroundColor(Color::White),
        )?,
        ByteStyle::Cursor => queue!(
            out,
            SetAttribute(Attribute::Reset),
            SetBackgroundColor(Color::Grey),
            SetForegroundColor(Color::Black),
        )?,
    }
    Ok(())
}

fn pad_to(text: &str, width: usize) -> String {
    let mut out: String = text.chars().take(width).collect();
    let len = out.chars().count();
    for _ in len..width {
        out.push(' ');
    }
    out
}
