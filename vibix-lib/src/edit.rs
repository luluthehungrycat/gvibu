//! `edit FILE`: a small full-screen text editor for a raw VIBIX terminal.
//!
//! The editor has no modes: printable keys insert, arrows/Home/End/PgUp/PgDn
//! move, Backspace/Delete remove, Ctrl-S saves and Ctrl-Q quits (twice when
//! there are unsaved changes). The screen is redrawn completely after every
//! batch of keys with ANSI cursor addressing; the last row is a status line.
//!
//! Everything except `cmd_edit` is pure and runs in host unit tests: the text
//! is a gap buffer over a caller-supplied byte slice, keys come from a
//! byte-at-a-time decoder, and rendering writes into a caller-supplied buffer.
//! Flat VIBIX programs get a single 4 KiB stack page, so the large buffers
//! live in memory obtained with `brk`, never on the stack.

use crate::runtime::{self, Fd, SysError};

// ── Text: a gap buffer ──────────────────────────────────────────────────────

/// Text stored as `buf[..gap_start] ++ buf[gap_end..]`. The cursor is always
/// at the gap, so typing and deleting at the cursor cost O(1); moving the
/// cursor moves bytes across the gap.
pub struct Text<'a> {
    buf: &'a mut [u8],
    gap_start: usize,
    gap_end: usize,
}

impl<'a> Text<'a> {
    pub fn new(buf: &'a mut [u8]) -> Self {
        let gap_end = buf.len();
        Self { buf, gap_start: 0, gap_end }
    }

    pub fn len(&self) -> usize {
        self.buf.len() - (self.gap_end - self.gap_start)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// Byte at logical position `pos` (`pos < len()`).
    pub fn at(&self, pos: usize) -> u8 {
        if pos < self.gap_start {
            self.buf[pos]
        } else {
            self.buf[pos + (self.gap_end - self.gap_start)]
        }
    }

    pub fn cursor(&self) -> usize {
        self.gap_start
    }

    /// Move the cursor (and the gap) to `pos`, clamped to the text.
    pub fn set_cursor(&mut self, pos: usize) {
        let pos = pos.min(self.len());
        if pos < self.gap_start {
            let count = self.gap_start - pos;
            self.buf.copy_within(pos..self.gap_start, self.gap_end - count);
            self.gap_start = pos;
            self.gap_end -= count;
        } else if pos > self.gap_start {
            let count = pos - self.gap_start;
            self.buf.copy_within(self.gap_end..self.gap_end + count, self.gap_start);
            self.gap_start += count;
            self.gap_end += count;
        }
    }

    /// Insert `byte` before the cursor. Fails when the buffer is full.
    pub fn insert(&mut self, byte: u8) -> bool {
        if self.gap_start == self.gap_end {
            return false;
        }
        self.buf[self.gap_start] = byte;
        self.gap_start += 1;
        true
    }

    /// Delete the byte before the cursor.
    pub fn delete_back(&mut self) -> bool {
        if self.gap_start == 0 {
            return false;
        }
        self.gap_start -= 1;
        true
    }

    /// Delete the byte under the cursor.
    pub fn delete_forward(&mut self) -> bool {
        if self.gap_end == self.buf.len() {
            return false;
        }
        self.gap_end += 1;
        true
    }

    /// The text as two slices, for saving.
    pub fn halves(&self) -> (&[u8], &[u8]) {
        (&self.buf[..self.gap_start], &self.buf[self.gap_end..])
    }

    /// Free space after the cursor, for loading a file into an empty text.
    /// Call `commit` with the number of bytes written.
    pub fn spare_mut(&mut self) -> &mut [u8] {
        &mut self.buf[self.gap_start..self.gap_end]
    }

    pub fn commit(&mut self, count: usize) {
        self.gap_start = (self.gap_start + count).min(self.gap_end);
    }

    // Line helpers. A line ends at '\n' (exclusive) or at the end of text.

    pub fn line_start(&self, pos: usize) -> usize {
        let mut p = pos.min(self.len());
        while p > 0 && self.at(p - 1) != b'\n' {
            p -= 1;
        }
        p
    }

    pub fn line_end(&self, pos: usize) -> usize {
        let len = self.len();
        let mut p = pos.min(len);
        while p < len && self.at(p) != b'\n' {
            p += 1;
        }
        p
    }

    /// Start of the line after the one holding `pos`, if there is one.
    pub fn next_line(&self, pos: usize) -> Option<usize> {
        let end = self.line_end(pos);
        if end < self.len() { Some(end + 1) } else { None }
    }

    /// Start of the line before the one holding `pos`, if there is one.
    pub fn prev_line(&self, pos: usize) -> Option<usize> {
        let start = self.line_start(pos);
        if start == 0 { None } else { Some(self.line_start(start - 1)) }
    }

    /// Screen column of `pos` within its line (tabs expanded).
    pub fn column(&self, pos: usize) -> usize {
        let mut col = 0;
        for p in self.line_start(pos)..pos {
            col = advance(col, self.at(p));
        }
        col
    }

    /// Position in the line starting at `start` closest to screen column
    /// `col` without passing it.
    pub fn pos_at_column(&self, start: usize, col: usize) -> usize {
        let end = self.line_end(start);
        let mut p = start;
        let mut c = 0;
        while p < end {
            let next = advance(c, self.at(p));
            if next > col {
                break;
            }
            c = next;
            p += 1;
        }
        p
    }

    /// 1-based line number of `pos`.
    pub fn line_number(&self, pos: usize) -> usize {
        1 + (0..pos.min(self.len())).filter(|&p| self.at(p) == b'\n').count()
    }
}

pub const TAB_WIDTH: usize = 8;

/// Screen column after drawing `byte` at column `col`.
fn advance(col: usize, byte: u8) -> usize {
    if byte == b'\t' { (col / TAB_WIDTH + 1) * TAB_WIDTH } else { col + 1 }
}

// ── Keys ────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Char(u8),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Save,
    Quit,
}

/// Turns terminal input bytes into keys. Escape sequences may arrive split
/// across reads, so the decoder keeps state between bytes.
#[derive(Default)]
pub struct KeyDecoder {
    state: DecodeState,
    param: u16,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum DecodeState {
    #[default]
    Ground,
    Escape,
    /// After `ESC [`: digits, then a final byte.
    Csi,
    /// After `ESC O`: one final byte.
    Ss3,
}

impl KeyDecoder {
    pub fn feed(&mut self, byte: u8) -> Option<Key> {
        match self.state {
            DecodeState::Ground => match byte {
                0x1b => {
                    self.state = DecodeState::Escape;
                    None
                }
                b'\r' | b'\n' => Some(Key::Enter),
                0x7f | 0x08 => Some(Key::Backspace),
                0x13 => Some(Key::Save),
                0x11 => Some(Key::Quit),
                b'\t' | 0x20..=0x7e => Some(Key::Char(byte)),
                _ => None,
            },
            DecodeState::Escape => match byte {
                b'[' => {
                    self.state = DecodeState::Csi;
                    self.param = 0;
                    None
                }
                b'O' => {
                    self.state = DecodeState::Ss3;
                    None
                }
                // A lone ESC has no meaning here; decode what follows it.
                _ => {
                    self.state = DecodeState::Ground;
                    self.feed(byte)
                }
            },
            DecodeState::Csi => match byte {
                b'0'..=b'9' => {
                    self.param = self.param.saturating_mul(10).saturating_add((byte - b'0') as u16);
                    None
                }
                b';' => None,
                0x40..=0x7e => {
                    self.state = DecodeState::Ground;
                    match byte {
                        b'~' => match self.param {
                            1 | 7 => Some(Key::Home),
                            3 => Some(Key::Delete),
                            4 | 8 => Some(Key::End),
                            5 => Some(Key::PageUp),
                            6 => Some(Key::PageDown),
                            _ => None,
                        },
                        _ => final_key(byte),
                    }
                }
                _ => {
                    self.state = DecodeState::Ground;
                    None
                }
            },
            DecodeState::Ss3 => {
                self.state = DecodeState::Ground;
                final_key(byte)
            }
        }
    }
}

fn final_key(byte: u8) -> Option<Key> {
    match byte {
        b'A' => Some(Key::Up),
        b'B' => Some(Key::Down),
        b'C' => Some(Key::Right),
        b'D' => Some(Key::Left),
        b'H' => Some(Key::Home),
        b'F' => Some(Key::End),
        _ => None,
    }
}

// ── Output sink ─────────────────────────────────────────────────────────────

/// A fixed-capacity byte sink; bytes beyond the capacity are dropped.
pub struct Out<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl<'a> Out<'a> {
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, len: 0 }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn push(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
        self.len += n;
    }

    pub fn push_num(&mut self, mut value: usize) {
        let mut digits = [0u8; 20];
        let mut i = digits.len();
        loop {
            i -= 1;
            digits[i] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        self.push(&digits[i..]);
    }

    /// `ESC [ row ; col H` with 1-based coordinates.
    fn goto(&mut self, row: usize, col: usize) {
        self.push(b"\x1b[");
        self.push_num(row + 1);
        self.push(b";");
        self.push_num(col + 1);
        self.push(b"H");
    }
}

// ── Editor state ────────────────────────────────────────────────────────────

/// What the caller must do after a key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Continue,
    Save,
    Quit,
}

const MESSAGE_CAP: usize = 80;

pub struct Editor<'a> {
    pub text: Text<'a>,
    /// Rows available for text (the terminal height minus the status line).
    rows: usize,
    cols: usize,
    /// Start of the first line on screen.
    top: usize,
    /// First screen column shown (horizontal scrolling).
    left: usize,
    /// Column that Up/Down aim for, kept across short lines.
    goal_col: Option<usize>,
    pub dirty: bool,
    quit_armed: bool,
    message: [u8; MESSAGE_CAP],
    message_len: usize,
}

impl<'a> Editor<'a> {
    pub fn new(text: Text<'a>, rows: usize, cols: usize) -> Self {
        Self {
            text,
            rows: rows.max(2) - 1,
            cols: cols.max(1),
            top: 0,
            left: 0,
            goal_col: None,
            dirty: false,
            quit_armed: false,
            message: [0; MESSAGE_CAP],
            message_len: 0,
        }
    }

    pub fn set_message(&mut self, parts: &[&[u8]]) {
        self.message_len = 0;
        for part in parts {
            let n = part.len().min(MESSAGE_CAP - self.message_len);
            self.message[self.message_len..self.message_len + n].copy_from_slice(&part[..n]);
            self.message_len += n;
        }
    }

    pub fn message(&self) -> &[u8] {
        &self.message[..self.message_len]
    }

    /// Apply one key.
    pub fn handle(&mut self, key: Key) -> Action {
        let quit_armed = core::mem::replace(&mut self.quit_armed, false);
        if !matches!(key, Key::Up | Key::Down | Key::PageUp | Key::PageDown) {
            self.goal_col = None;
        }
        match key {
            Key::Char(byte) => self.insert(byte),
            Key::Enter => self.insert(b'\n'),
            Key::Backspace => {
                if self.text.delete_back() {
                    self.dirty = true;
                }
            }
            Key::Delete => {
                if self.text.delete_forward() {
                    self.dirty = true;
                }
            }
            Key::Left => {
                let c = self.text.cursor();
                self.text.set_cursor(c.saturating_sub(1));
            }
            Key::Right => {
                let c = self.text.cursor();
                self.text.set_cursor(c + 1);
            }
            Key::Home => {
                let c = self.text.cursor();
                self.text.set_cursor(self.text.line_start(c));
            }
            Key::End => {
                let c = self.text.cursor();
                self.text.set_cursor(self.text.line_end(c));
            }
            Key::Up => self.vertical(1, false),
            Key::Down => self.vertical(1, true),
            Key::PageUp => self.vertical(self.rows, false),
            Key::PageDown => self.vertical(self.rows, true),
            Key::Save => return Action::Save,
            Key::Quit => {
                if !self.dirty || quit_armed {
                    return Action::Quit;
                }
                self.quit_armed = true;
                self.set_message(&[b"Unsaved: Ctrl-Q again to discard"]);
            }
        }
        Action::Continue
    }

    fn insert(&mut self, byte: u8) {
        if self.text.insert(byte) {
            self.dirty = true;
        } else {
            self.set_message(&[b"Buffer full"]);
        }
    }

    /// Move `lines` lines up or down, keeping the goal column.
    fn vertical(&mut self, lines: usize, down: bool) {
        let cursor = self.text.cursor();
        let goal = *self.goal_col.get_or_insert(self.text.column(cursor));
        let mut start = self.text.line_start(cursor);
        for _ in 0..lines {
            let next = if down { self.text.next_line(start) } else { self.text.prev_line(start) };
            match next {
                Some(line) => start = line,
                None => break,
            }
        }
        self.text.set_cursor(self.text.pos_at_column(start, goal));
    }

    /// Adjust `top` and `left` so the cursor is on screen.
    fn scroll(&mut self) {
        let cursor = self.text.cursor();
        let cursor_line = self.text.line_start(cursor);
        self.top = self.text.line_start(self.top);
        if cursor_line < self.top {
            self.top = cursor_line;
        } else {
            // Keep the cursor line within the last `rows` lines from top.
            let mut line = cursor_line;
            for _ in 1..self.rows {
                match self.text.prev_line(line) {
                    Some(prev) if prev >= self.top => line = prev,
                    _ => break,
                }
            }
            if line > self.top {
                self.top = line;
            }
        }
        let col = self.text.column(cursor);
        if col < self.left {
            self.left = col;
        } else if col >= self.left + self.cols {
            self.left = col + 1 - self.cols;
        }
    }

    /// Draw the whole screen into `out`.
    pub fn render(&mut self, name: &[u8], out: &mut Out) {
        self.scroll();
        out.push(b"\x1b[?25l\x1b[H");
        let mut line = Some(self.top);
        let mut cursor_row = 0;
        for row in 0..self.rows {
            out.goto(row, 0);
            match line {
                Some(start) => {
                    if start == self.text.line_start(self.text.cursor()) {
                        cursor_row = row;
                    }
                    self.draw_line(start, out);
                    line = self.text.next_line(start);
                }
                None => out.push(b"~"),
            }
            out.push(b"\x1b[K");
        }
        self.draw_status(name, out);
        out.goto(cursor_row, self.text.column(self.text.cursor()) - self.left);
        out.push(b"\x1b[?25h");
    }

    fn draw_line(&self, start: usize, out: &mut Out) {
        let end = self.text.line_end(start);
        let right = self.left + self.cols;
        let mut col = 0;
        for p in start..end {
            let byte = self.text.at(p);
            let next = advance(col, byte);
            for c in col..next {
                if c >= self.left && c < right {
                    let shown = match byte {
                        b'\t' => b' ',
                        0x20..=0x7e => byte,
                        _ => b'?',
                    };
                    out.push(&[shown]);
                }
            }
            col = next;
            if col >= right {
                break;
            }
        }
    }

    fn draw_status(&self, name: &[u8], out: &mut Out) {
        out.goto(self.rows, 0);
        out.push(b"\x1b[7m");
        let mut status_buf = [0u8; 160];
        let mut status = Out::new(&mut status_buf);
        status.push(b" ");
        status.push(name);
        if self.dirty {
            status.push(b" [modified]");
        }
        status.push(b" | line ");
        let cursor = self.text.cursor();
        status.push_num(self.text.line_number(cursor));
        status.push(b", col ");
        status.push_num(self.text.column(cursor) + 1);
        if self.message_len > 0 {
            status.push(b" | ");
            status.push(self.message());
        }
        let shown = &status.bytes()[..status.bytes().len().min(self.cols)];
        out.push(shown);
        for _ in shown.len()..self.cols {
            out.push(b" ");
        }
        out.push(b"\x1b[m");
    }
}

// ── The command ─────────────────────────────────────────────────────────────

/// Largest file the editor holds; matches the tmpfs per-file limit.
pub const TEXT_CAPACITY: usize = 256 * 1024;
const OUT_CAPACITY: usize = 32 * 1024;

fn fail(path: &str, error: SysError) -> i32 {
    crate::vibix_eprint("edit: ");
    crate::vibix_eprint(path);
    crate::vibix_eprint(": ");
    crate::vibix_eprint(runtime::error_text(error));
    crate::vibix_eprint("\n");
    1
}

/// Read `path` into the empty `text`. A missing file is a new, empty text.
fn load(path: &str, text: &mut Text) -> Result<bool, SysError> {
    match runtime::stat_mode(path) {
        Ok(mode) if mode & runtime::S_IFMT == runtime::S_IFDIR => {
            return Err(SysError::Errno(runtime::EISDIR));
        }
        Ok(_) => {}
        Err(SysError::Errno(runtime::ENOENT)) => return Ok(false),
        Err(error) => return Err(error),
    }
    let fd = runtime::open_read(path)?;
    let result = loop {
        if text.spare_mut().is_empty() {
            // Full: anything more means the file does not fit.
            let mut probe = [0u8; 1];
            break match runtime::read(fd, &mut probe) {
                Ok(0) => Ok(true),
                Ok(_) => Err(SysError::Errno(runtime::EFBIG)),
                Err(error) => Err(error),
            };
        }
        match runtime::read(fd, text.spare_mut()) {
            Ok(0) => break Ok(true),
            Ok(n) => text.commit(n),
            Err(error) => break Err(error),
        }
    };
    runtime::close(fd);
    text.set_cursor(0);
    result
}

/// Unix text files end in a newline, so tools like `cat`, `wc -l` and the
/// shell prompt treat the last line as a line. Saving adds one to non-empty
/// text that lacks it; the buffer itself is unchanged.
pub fn needs_final_newline(text: &Text) -> bool {
    !text.is_empty() && text.at(text.len() - 1) != b'\n'
}

fn save(path: &str, text: &Text) -> Result<usize, SysError> {
    let fd = runtime::open_truncate(path)?;
    let (front, back) = text.halves();
    let newline: &[u8] = if needs_final_newline(text) { b"\n" } else { b"" };
    let result = runtime::write_all(fd, front)
        .and_then(|_| runtime::write_all(fd, back))
        .and_then(|_| runtime::write_all(fd, newline));
    runtime::close(fd);
    result.map(|_| front.len() + back.len() + newline.len())
}

/// Bytes of free memory from `brk`, never released: the process exits.
fn allocate(size: usize) -> Option<&'static mut [u8]> {
    let start = runtime::brk(0).ok()?;
    let end = runtime::brk(start.checked_add(size)?).ok()?;
    if end < start + size {
        return None;
    }
    // SAFETY: the kernel mapped [start, end) for this process, zero-filled,
    // and nothing else refers to it.
    Some(unsafe { core::slice::from_raw_parts_mut(start as *mut u8, size) })
}

pub fn cmd_edit(args: &[&str]) -> i32 {
    let path = match args {
        [path] if !path.starts_with('-') => *path,
        _ => {
            crate::vibix_eprint("usage: edit FILE\n");
            return 2;
        }
    };
    let saved_lflag = match runtime::terminal_lflag(Fd::STDIN) {
        Ok(lflag) => lflag,
        Err(_) => {
            crate::vibix_eprint("edit: standard input is not a terminal\n");
            return 1;
        }
    };
    let (rows, cols) = match runtime::window_size(Fd::STDOUT) {
        Ok((rows, cols)) if rows >= 3 && cols >= 20 => (rows as usize, cols as usize),
        _ => (24, 80),
    };
    let (text_buf, out_buf) = match (allocate(TEXT_CAPACITY), allocate(OUT_CAPACITY)) {
        (Some(text), Some(out)) => (text, out),
        _ => {
            crate::vibix_eprint("edit: out of memory\n");
            return 1;
        }
    };
    let mut text = Text::new(text_buf);
    let existed = match load(path, &mut text) {
        Ok(existed) => existed,
        Err(error) => return fail(path, error),
    };

    let raw = saved_lflag & !(runtime::ICANON | runtime::ECHO | runtime::ISIG);
    if let Err(error) = runtime::set_terminal_lflag(Fd::STDIN, raw) {
        return fail(path, error);
    }
    let mut editor = Editor::new(text, rows.min(200), cols.min(400));
    if !existed {
        editor.set_message(&[b"New file"]);
    }
    let mut out = Out::new(out_buf);
    let mut decoder = KeyDecoder::default();
    // Alternate screen: the shell's screen comes back on exit.
    let _ = runtime::write_all(Fd::STDOUT, b"\x1b[?1049h");
    'session: loop {
        out.clear();
        editor.render(path.as_bytes(), &mut out);
        if runtime::write_all(Fd::STDOUT, out.bytes()).is_err() {
            break;
        }
        let mut input = [0u8; 32];
        let count = match runtime::read(Fd::STDIN, &mut input) {
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        for &byte in &input[..count] {
            let Some(key) = decoder.feed(byte) else { continue };
            match editor.handle(key) {
                Action::Continue => {}
                Action::Quit => break 'session,
                Action::Save => match save(path, &editor.text) {
                    Ok(bytes) => {
                        editor.dirty = false;
                        let mut num_buf = [0u8; 20];
                        let mut num = Out::new(&mut num_buf);
                        num.push_num(bytes);
                        editor.set_message(&[b"Wrote ", num.bytes(), b" bytes"]);
                    }
                    Err(error) => {
                        editor.set_message(&[b"Save failed: ", runtime::error_text(error).as_bytes()]);
                    }
                },
            }
        }
    }
    let _ = runtime::write_all(Fd::STDOUT, b"\x1b[?1049l");
    let _ = runtime::set_terminal_lflag(Fd::STDIN, saved_lflag);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    fn editor_with<'a>(buf: &'a mut [u8], content: &[u8], rows: usize, cols: usize) -> Editor<'a> {
        let mut text = Text::new(buf);
        text.spare_mut()[..content.len()].copy_from_slice(content);
        text.commit(content.len());
        text.set_cursor(0);
        Editor::new(text, rows, cols)
    }

    fn contents(text: &Text) -> Vec<u8> {
        let (a, b) = text.halves();
        [a, b].concat()
    }

    fn keys(decoder: &mut KeyDecoder, bytes: &[u8]) -> Vec<Key> {
        bytes.iter().filter_map(|&b| decoder.feed(b)).collect()
    }

    #[test]
    fn gap_buffer_edits_around_the_cursor() {
        let mut buf = [0u8; 16];
        let mut text = Text::new(&mut buf);
        for &b in b"held" {
            assert!(text.insert(b));
        }
        text.set_cursor(3);
        text.insert(b'l');
        text.insert(b'o');
        text.set_cursor(6);
        assert!(text.delete_back());
        text.set_cursor(0);
        assert!(text.delete_forward());
        assert_eq!(contents(&text), b"ello");
        assert_eq!(text.len(), 4);
        assert_eq!(text.at(3), b'o');
    }

    #[test]
    fn gap_buffer_refuses_to_overflow() {
        let mut buf = [0u8; 2];
        let mut text = Text::new(&mut buf);
        assert!(text.insert(b'a'));
        assert!(text.insert(b'b'));
        assert!(!text.insert(b'c'));
        assert!(!text.delete_forward());
    }

    #[test]
    fn decoder_handles_split_sequences_and_controls() {
        let mut d = KeyDecoder::default();
        let mut got = keys(&mut d, b"a\x1b[");
        got.extend(keys(&mut d, b"A\x1b[3~\x1bOH\x1b[6~\r\x7f\x13\x11\x01"));
        assert_eq!(
            got,
            vec![
                Key::Char(b'a'),
                Key::Up,
                Key::Delete,
                Key::Home,
                Key::PageDown,
                Key::Enter,
                Key::Backspace,
                Key::Save,
                Key::Quit,
            ]
        );
        // A lone ESC does not swallow the next key.
        assert_eq!(keys(&mut d, b"\x1bx"), vec![Key::Char(b'x')]);
    }

    #[test]
    fn vertical_moves_keep_the_goal_column() {
        let mut buf = [0u8; 64];
        let mut e = editor_with(&mut buf, b"abcdef\nab\nabcdef", 10, 80);
        e.handle(Key::End);
        assert_eq!(e.text.cursor(), 6);
        e.handle(Key::Down);
        assert_eq!(e.text.cursor(), 9, "short line clamps to its end");
        e.handle(Key::Down);
        assert_eq!(e.text.cursor(), 16, "goal column 6 is restored");
        e.handle(Key::Up);
        e.handle(Key::Up);
        assert_eq!(e.text.cursor(), 6);
        e.handle(Key::Up);
        assert_eq!(e.text.cursor(), 6, "Up on the first line stays");
    }

    #[test]
    fn typing_splitting_and_joining_lines() {
        let mut buf = [0u8; 64];
        let mut e = editor_with(&mut buf, b"helloworld", 10, 80);
        for _ in 0..5 {
            e.handle(Key::Right);
        }
        e.handle(Key::Enter);
        assert_eq!(contents(&e.text), b"hello\nworld");
        assert_eq!(e.text.line_number(e.text.cursor()), 2);
        e.handle(Key::Backspace);
        e.handle(Key::Char(b' '));
        assert_eq!(contents(&e.text), b"hello world");
        assert!(e.dirty);
    }

    #[test]
    fn saving_adds_a_missing_final_newline_only() {
        let mut buf = [0u8; 16];
        let e = editor_with(&mut buf, b"", 10, 80);
        assert!(!needs_final_newline(&e.text), "an empty file stays empty");
        let mut buf = [0u8; 16];
        let e = editor_with(&mut buf, b"a\nb", 10, 80);
        assert!(needs_final_newline(&e.text));
        let mut buf = [0u8; 16];
        let e = editor_with(&mut buf, b"a\n", 10, 80);
        assert!(!needs_final_newline(&e.text));
    }

    #[test]
    fn tabs_expand_to_eight_columns() {
        let mut buf = [0u8; 64];
        let e = editor_with(&mut buf, b"a\tb", 10, 80);
        assert_eq!(e.text.column(2), 8);
        assert_eq!(e.text.pos_at_column(0, 5), 1);
        assert_eq!(e.text.pos_at_column(0, 8), 2);
    }

    #[test]
    fn quit_with_unsaved_changes_needs_a_second_press() {
        let mut buf = [0u8; 64];
        let mut e = editor_with(&mut buf, b"", 10, 80);
        assert_eq!(e.handle(Key::Quit), Action::Quit, "clean buffer quits at once");
        e.handle(Key::Char(b'x'));
        assert_eq!(e.handle(Key::Quit), Action::Continue);
        assert!(e.message().starts_with(b"Unsaved: Ctrl-Q again to discard"));
        e.handle(Key::Left);
        assert_eq!(e.handle(Key::Quit), Action::Continue, "another key disarms the quit");
        assert_eq!(e.handle(Key::Quit), Action::Quit);
    }

    fn screen(e: &mut Editor, name: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; 8192];
        let mut out = Out::new(&mut buf);
        e.render(name, &mut out);
        out.bytes().to_vec()
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn render_scrolls_to_the_cursor_and_shows_status() {
        let mut buf = [0u8; 256];
        let mut content = Vec::new();
        for i in 0..20u8 {
            content.extend_from_slice(&[b'L', b'0' + i / 10, b'0' + i % 10, b'\n']);
        }
        let mut e = editor_with(&mut buf, &content, 5, 40);
        let first = screen(&mut e, b"f");
        assert!(contains(&first, b"L00") && contains(&first, b"L03") && !contains(&first, b"L04"));
        e.handle(Key::PageDown);
        e.handle(Key::PageDown);
        e.handle(Key::PageDown);
        let later = screen(&mut e, b"f");
        assert!(contains(&later, b"L12") && !contains(&later, b"L08"), "4 text rows end at the cursor line");
        assert!(contains(&later, b" f | line 13, col 1"));
        // The cursor is placed on the last text row.
        assert!(later.ends_with(b"\x1b[4;1H\x1b[?25h"));
        e.handle(Key::Char(b'!'));
        assert!(contains(&screen(&mut e, b"f"), b" f [modified] | line 13, col 2"));
    }

    #[test]
    fn render_scrolls_long_lines_horizontally() {
        let mut buf = [0u8; 128];
        let mut e = editor_with(&mut buf, b"0123456789abcdefghij", 3, 10);
        e.handle(Key::End);
        let s = screen(&mut e, b"f");
        assert!(contains(&s, b"bcdefghij\x1b[K"), "the end of the line is visible");
        assert!(!contains(&s, b"0123"));
        assert!(s.ends_with(b"\x1b[1;10H\x1b[?25h"));
    }
}
