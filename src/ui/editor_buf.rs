use std::collections::VecDeque;

use tern_sdk::Key;

const UNDO_LIMIT: usize = 200;
const HISTORY_LIMIT: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    text: String,
    cursor: usize,
}

/// Outcome of handling a key in [`TextBuffer::handle_key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOutcome {
    /// Key was not an editing key.
    Ignored,
    /// Buffer text or cursor changed (or key was consumed as an edit command).
    Handled,
    /// Plain Enter requested submission.
    Submit,
}

/// Owned text buffer with char-indexed cursor, UTF-16 offset conversion for `tern-sdk`,
/// undo/redo history, readline motions/kills, multiline navigation, and prompt history.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TextBuffer {
    pub text: String,
    pub cursor: usize,
    undo_stack: VecDeque<Snapshot>,
    redo_stack: Vec<Snapshot>,
    typing_burst: bool,
    kill: String,
    history: Vec<String>,
    history_pos: Option<usize>,
    history_draft: String,
}

impl TextBuffer {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.chars().count();
        Self {
            text,
            cursor,
            ..Self::default()
        }
    }

    pub fn byte_offset(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map_or(self.text.len(), |(i, _)| i)
    }

    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    pub fn utf16_cursor(&self) -> usize {
        self.text
            .chars()
            .take(self.cursor)
            .map(char::len_utf16)
            .sum()
    }

    pub fn utf16_len(&self) -> usize {
        self.text.encode_utf16().count()
    }

    pub fn char_idx_from_utf16(&self, utf16_offset: usize) -> usize {
        let mut units = 0usize;
        let mut chars = 0usize;
        for ch in self.text.chars() {
            if units >= utf16_offset {
                break;
            }
            units += ch.len_utf16();
            chars += 1;
        }
        chars
    }

    /// Ends the current typing burst so the next edit creates a distinct undo step.
    pub fn break_undo_burst(&mut self) {
        self.typing_burst = false;
    }

    fn record_undo(&mut self, merge_typing: bool) {
        if merge_typing && self.typing_burst {
            return;
        }
        self.redo_stack.clear();
        if self.undo_stack.len() >= UNDO_LIMIT {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(Snapshot {
            text: self.text.clone(),
            cursor: self.cursor,
        });
        self.typing_burst = merge_typing;
    }

    fn reset_history_browse(&mut self) {
        self.history_pos = None;
        self.history_draft.clear();
    }

    /// Replaces the entire buffer contents as a single undoable step.
    pub fn set(&mut self, text: impl Into<String>, cursor: Option<usize>) {
        self.record_undo(false);
        self.text = text.into();
        let max = self.char_len();
        self.cursor = cursor.map_or(max, |c| c.min(max));
        self.reset_history_browse();
    }

    pub fn insert(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let mut chars = s.chars();
        let single_char_typing =
            chars.next().is_some_and(|c| c != '\n' && c != '\r') && chars.next().is_none();
        self.record_undo(single_char_typing);
        let at = self.byte_offset(self.cursor);
        self.text.insert_str(at, s);
        self.cursor += s.chars().count();
        self.reset_history_browse();
    }

    /// Inserts pasted text as its own undo step (never coalesced with surrounding typing).
    pub fn insert_paste(&mut self, s: &str, multiline: bool) {
        if s.is_empty() {
            return;
        }
        let normalized = if multiline {
            s.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            s.replace("\r\n", " ").replace(['\r', '\n'], " ")
        };
        if normalized.is_empty() {
            return;
        }
        self.record_undo(false);
        let at = self.byte_offset(self.cursor);
        self.text.insert_str(at, &normalized);
        self.cursor += normalized.chars().count();
        self.reset_history_browse();
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop_back() else {
            return false;
        };
        self.redo_stack.push(Snapshot {
            text: std::mem::replace(&mut self.text, prev.text),
            cursor: std::mem::replace(&mut self.cursor, prev.cursor),
        });
        self.typing_burst = false;
        self.reset_history_browse();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        if self.undo_stack.len() >= UNDO_LIMIT {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(Snapshot {
            text: std::mem::replace(&mut self.text, next.text),
            cursor: std::mem::replace(&mut self.cursor, next.cursor),
        });
        self.typing_burst = false;
        self.reset_history_browse();
        true
    }

    fn delete_char_range(&mut self, start: usize, end: usize, save_kill: bool) {
        let len = self.char_len();
        let start = start.min(len);
        let end = end.min(len);
        if start >= end {
            return;
        }
        self.record_undo(false);
        let from_b = self.byte_offset(start);
        let to_b = self.byte_offset(end);
        if save_kill {
            self.kill = self.text[from_b..to_b].to_owned();
        }
        self.text.replace_range(from_b..to_b, "");
        self.cursor = start;
        self.reset_history_browse();
    }

    fn prev_cluster(&self, idx: usize) -> usize {
        if idx == 0 {
            return 0;
        }
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = idx.min(chars.len()) - 1;
        while i > 0 {
            if is_combining_or_joiner(chars[i]) {
                i -= 1;
            } else if i >= 2 && chars[i - 1] == '\u{200D}' {
                i -= 2;
            } else {
                break;
            }
        }
        i
    }

    fn next_cluster(&self, idx: usize) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let len = chars.len();
        if idx >= len {
            return len;
        }
        let mut i = idx + 1;
        while i < len {
            if is_combining_or_joiner(chars[i]) || chars[i - 1] == '\u{200D}' {
                i += 1;
            } else {
                break;
            }
        }
        i
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let from = self.prev_cluster(self.cursor);
        self.delete_char_range(from, self.cursor, false);
    }

    pub fn delete(&mut self) {
        let len = self.char_len();
        if self.cursor >= len {
            return;
        }
        let to = self.next_cluster(self.cursor);
        self.delete_char_range(self.cursor, to, false);
    }

    pub fn move_left(&mut self) {
        self.typing_burst = false;
        self.cursor = self.prev_cluster(self.cursor);
    }

    pub fn move_right(&mut self) {
        self.typing_burst = false;
        self.cursor = self.next_cluster(self.cursor);
    }

    fn word_left_idx(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor.min(chars.len());
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }

    fn word_right_idx(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let len = chars.len();
        let mut i = self.cursor.min(len);
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        while i < len && !chars[i].is_whitespace() {
            i += 1;
        }
        i
    }

    pub fn move_word_left(&mut self) {
        self.typing_burst = false;
        self.cursor = self.word_left_idx();
    }

    pub fn move_word_right(&mut self) {
        self.typing_burst = false;
        self.cursor = self.word_right_idx();
    }

    pub fn delete_word_back(&mut self) {
        let from = self.word_left_idx();
        self.delete_char_range(from, self.cursor, true);
    }

    pub fn delete_word_forward(&mut self) {
        let to = self.word_right_idx();
        self.delete_char_range(self.cursor, to, true);
    }

    pub fn home(&mut self) {
        self.typing_burst = false;
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.typing_burst = false;
        self.cursor = self.char_len();
    }

    pub fn line_start(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor.min(chars.len());
        while i > 0 && chars[i - 1] != '\n' {
            i -= 1;
        }
        i
    }

    pub fn line_end(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let len = chars.len();
        let mut i = self.cursor.min(len);
        while i < len && chars[i] != '\n' {
            i += 1;
        }
        i
    }

    pub fn move_line_start(&mut self) {
        self.typing_burst = false;
        self.cursor = self.line_start();
    }

    pub fn move_line_end(&mut self) {
        self.typing_burst = false;
        self.cursor = self.line_end();
    }

    pub fn kill_to_line_start(&mut self) {
        let start = self.line_start();
        self.delete_char_range(start, self.cursor, true);
    }

    pub fn kill_to_line_end(&mut self) {
        let end = self.line_end();
        let to = if end == self.cursor {
            (end + 1).min(self.char_len())
        } else {
            end
        };
        self.delete_char_range(self.cursor, to, true);
    }

    pub fn yank(&mut self) {
        if self.kill.is_empty() {
            return;
        }
        let killed = self.kill.clone();
        self.record_undo(false);
        let at = self.byte_offset(self.cursor);
        self.text.insert_str(at, &killed);
        self.cursor += killed.chars().count();
        self.reset_history_browse();
    }

    /// Moves cursor up one line, preserving column. Returns `false` if already on the first line.
    pub fn move_up(&mut self) -> bool {
        self.typing_burst = false;
        let chars: Vec<char> = self.text.chars().collect();
        let cur_start = self.line_start();
        if cur_start == 0 {
            return false;
        }
        let col = self.cursor.saturating_sub(cur_start);
        let prev_end = cur_start - 1; // index of the '\n'
        let mut prev_start = prev_end;
        while prev_start > 0 && chars[prev_start - 1] != '\n' {
            prev_start -= 1;
        }
        let prev_len = prev_end - prev_start;
        self.cursor = prev_start + col.min(prev_len);
        true
    }

    /// Moves cursor down one line, preserving column. Returns `false` if already on the last line.
    pub fn move_down(&mut self) -> bool {
        self.typing_burst = false;
        let chars: Vec<char> = self.text.chars().collect();
        let len = chars.len();
        let cur_start = self.line_start();
        let cur_end = self.line_end();
        if cur_end >= len {
            return false;
        }
        let col = self.cursor.saturating_sub(cur_start);
        let next_start = cur_end + 1;
        let mut next_end = next_start;
        while next_end < len && chars[next_end] != '\n' {
            next_end += 1;
        }
        let next_len = next_end - next_start;
        self.cursor = next_start + col.min(next_len);
        true
    }

    pub fn push_history(&mut self, entry: &str) {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.history.last().map(String::as_str) == Some(trimmed) {
            return;
        }
        if self.history.len() >= HISTORY_LIMIT {
            self.history.remove(0);
        }
        self.history.push(trimmed.to_owned());
    }

    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Steps backward in prompt history, saving the current draft on first entry.
    pub fn history_prev(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        let next_pos = match self.history_pos {
            None => {
                self.history_draft = self.text.clone();
                self.history.len() - 1
            }
            Some(0) => return false,
            Some(pos) => pos - 1,
        };
        self.history_pos = Some(next_pos);
        self.text = self.history[next_pos].clone();
        self.cursor = self.char_len();
        self.typing_burst = false;
        true
    }

    /// Steps forward in prompt history, restoring the saved draft at the end.
    pub fn history_next(&mut self) -> bool {
        let Some(pos) = self.history_pos else {
            return false;
        };
        if pos + 1 < self.history.len() {
            let next_pos = pos + 1;
            self.history_pos = Some(next_pos);
            self.text = self.history[next_pos].clone();
            self.cursor = self.char_len();
        } else {
            self.history_pos = None;
            self.text = std::mem::take(&mut self.history_draft);
            self.cursor = self.char_len();
        }
        self.typing_burst = false;
        true
    }

    pub fn clear(&mut self) {
        if self.text.is_empty() && self.cursor == 0 {
            return;
        }
        self.record_undo(false);
        self.text.clear();
        self.cursor = 0;
        self.reset_history_browse();
    }

    pub fn take(&mut self) -> String {
        self.cursor = 0;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.typing_burst = false;
        self.reset_history_browse();
        std::mem::take(&mut self.text)
    }

    /// Takes the buffer contents, remembers non-empty text in prompt history, and resets editing state.
    pub fn take_and_remember(&mut self) -> String {
        let text = self.take();
        self.push_history(&text);
        text
    }

    /// Applies a native `Event::Edit` carrying UTF-16 offsets when `expected_len` still matches.
    pub fn apply_utf16_edit(
        &mut self,
        from_utf16: usize,
        to_utf16: usize,
        replacement: &str,
        cursor_utf16: usize,
        expected_len_utf16: usize,
    ) -> bool {
        if self.utf16_len() != expected_len_utf16 {
            return false;
        }
        if from_utf16 == to_utf16 && replacement.is_empty() {
            self.cursor = self.char_idx_from_utf16(cursor_utf16);
            self.typing_burst = false;
            return true;
        }
        let from_ch = self.char_idx_from_utf16(from_utf16);
        let to_ch = self.char_idx_from_utf16(to_utf16);
        let from_byte = self.byte_offset(from_ch);
        let to_byte = self.byte_offset(to_ch);
        if from_byte > to_byte || to_byte > self.text.len() {
            return false;
        }
        let mut chars = replacement.chars();
        let typed = from_utf16 == to_utf16
            && chars.next().is_some_and(|c| c != '\n' && c != '\r')
            && chars.next().is_none();
        self.record_undo(typed);
        self.text.replace_range(from_byte..to_byte, replacement);
        self.cursor = self.char_idx_from_utf16(cursor_utf16);
        self.reset_history_browse();
        true
    }

    /// Unified key handler supporting readline motions/kills, undo/redo, paste, multiline navigation,
    /// and prompt history on Up/Down at the first/last line.
    pub fn handle_key(&mut self, key: &Key, multiline: bool) -> KeyOutcome {
        let name = key.name.as_str();
        if name == "paste" {
            let pasted = key.text.as_deref().unwrap_or_default();
            self.insert_paste(pasted, multiline);
            return KeyOutcome::Handled;
        }
        if name == "enter" || key.is("ctrl+j") {
            if multiline && (key.shift || key.alt || name == "j") {
                self.insert("\n");
                return KeyOutcome::Handled;
            }
            return KeyOutcome::Submit;
        }
        if key.is("ctrl+_") {
            self.undo();
            return KeyOutcome::Handled;
        }
        if (key.ctrl || key.meta) && name == "z" {
            if key.shift {
                self.redo();
            } else {
                self.undo();
            }
            return KeyOutcome::Handled;
        }
        if key.ctrl && !key.alt && !key.meta {
            match name {
                "a" => self.move_line_start(),
                "e" => self.move_line_end(),
                "b" => self.move_left(),
                "f" => self.move_right(),
                "d" => self.delete(),
                "k" => self.kill_to_line_end(),
                "u" => self.kill_to_line_start(),
                "w" | "backspace" => self.delete_word_back(),
                "delete" => self.delete_word_forward(),
                "left" => self.move_word_left(),
                "right" => self.move_word_right(),
                "y" => self.yank(),
                "home" => self.home(),
                "end" => self.end(),
                _ => return KeyOutcome::Ignored,
            }
            return KeyOutcome::Handled;
        }
        if key.alt && !key.ctrl && !key.meta {
            match name {
                "b" | "left" => self.move_word_left(),
                "f" | "right" => self.move_word_right(),
                "backspace" => self.delete_word_back(),
                "d" | "delete" => self.delete_word_forward(),
                _ => return KeyOutcome::Ignored,
            }
            return KeyOutcome::Handled;
        }
        if key.meta {
            return KeyOutcome::Ignored;
        }
        match name {
            "backspace" => self.backspace(),
            "delete" => self.delete(),
            "left" => self.move_left(),
            "right" => self.move_right(),
            "home" => self.move_line_start(),
            "end" => self.move_line_end(),
            "up" => {
                if !multiline || !self.move_up() {
                    self.history_prev();
                }
            }
            "down" => {
                if !multiline || !self.move_down() {
                    self.history_next();
                }
            }
            _ => match key.typed() {
                Some(text) if !text.is_empty() => self.insert(text),
                _ => return KeyOutcome::Ignored,
            },
        }
        KeyOutcome::Handled
    }
}

fn is_combining_or_joiner(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0x200D
    )
}
