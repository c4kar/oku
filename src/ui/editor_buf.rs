/// Owned text buffer with char-indexed cursor and UTF-16 offset conversion for `tern-sdk`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TextBuffer {
    pub text: String,
    pub cursor: usize,
}

impl TextBuffer {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.chars().count();
        Self { text, cursor }
    }

    pub fn byte_offset(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map_or(self.text.len(), |(i, _)| i)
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

    pub fn insert(&mut self, s: &str) {
        let at = self.byte_offset(self.cursor);
        self.text.insert_str(at, s);
        self.cursor += s.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let at = self.byte_offset(self.cursor - 1);
        self.text.remove(at);
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.text.chars().count() {
            return;
        }
        let at = self.byte_offset(self.cursor);
        self.text.remove(at);
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let max = self.text.chars().count();
        self.cursor = (self.cursor + 1).min(max);
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.text.chars().count();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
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
        let from_ch = self.char_idx_from_utf16(from_utf16);
        let to_ch = self.char_idx_from_utf16(to_utf16);
        let from_byte = self.byte_offset(from_ch);
        let to_byte = self.byte_offset(to_ch);
        if from_byte > to_byte || to_byte > self.text.len() {
            return false;
        }
        self.text.replace_range(from_byte..to_byte, replacement);
        self.cursor = self.char_idx_from_utf16(cursor_utf16);
        true
    }
}
