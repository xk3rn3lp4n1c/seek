//! Query input line state.

use super::state::PromptKind;

/// Query input line (or the active prompt input).
#[derive(Clone, Debug, Default)]
pub struct InputState {
    /// Query text.
    pub text: String,
    /// Cursor byte offset into `text` (always on a char boundary).
    pub cursor: usize,
    /// Active prompt, if any.
    pub prompt: Option<PromptKind>,
    /// Prompt input text (used while `prompt` is `Some`).
    pub prompt_text: String,
    /// Cursor byte offset into `prompt_text`.
    pub prompt_cursor: usize,
}

impl InputState {
    fn active_mut(&mut self) -> (&mut String, &mut usize) {
        if self.prompt.is_some() {
            (&mut self.prompt_text, &mut self.prompt_cursor)
        } else {
            (&mut self.text, &mut self.cursor)
        }
    }

    pub fn insert_char(&mut self, ch: char) -> bool {
        if ch.is_control() {
            return false;
        }
        let (text, cursor) = self.active_mut();
        text.insert(*cursor, ch);
        *cursor += ch.len_utf8();
        true
    }

    /// Insert pasted text: newlines (including CRLF) become a single space and
    /// other control characters are dropped.
    pub fn insert_str(&mut self, input: &str) -> bool {
        let mut filtered = String::with_capacity(input.len());
        let mut pending_space = false;
        for ch in input.chars() {
            if ch == '\n' || ch == '\r' {
                pending_space = !filtered.is_empty();
                continue;
            }
            if ch.is_control() {
                continue;
            }
            if pending_space {
                filtered.push(' ');
                pending_space = false;
            }
            filtered.push(ch);
        }
        if filtered.is_empty() {
            return false;
        }
        let (text, cursor) = self.active_mut();
        text.insert_str(*cursor, &filtered);
        *cursor += filtered.len();
        true
    }

    pub fn backspace(&mut self) -> bool {
        let (text, cursor) = self.active_mut();
        if *cursor == 0 {
            return false;
        }
        let prev = text[..*cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(idx, _)| idx);
        text.remove(prev);
        *cursor = prev;
        true
    }

    pub fn delete(&mut self) -> bool {
        let (text, cursor) = self.active_mut();
        if *cursor >= text.len() {
            return false;
        }
        text.remove(*cursor);
        true
    }

    pub fn move_left(&mut self) {
        let (text, cursor) = self.active_mut();
        if *cursor > 0 {
            *cursor = text[..*cursor]
                .char_indices()
                .next_back()
                .map_or(0, |(idx, _)| idx);
        }
    }

    pub fn move_right(&mut self) {
        let (text, cursor) = self.active_mut();
        if *cursor < text.len()
            && let Some(ch) = text[*cursor..].chars().next()
        {
            *cursor += ch.len_utf8();
        }
    }

    pub fn home(&mut self) {
        let (_text, cursor) = self.active_mut();
        *cursor = 0;
    }

    pub fn end(&mut self) {
        let (text, cursor) = self.active_mut();
        *cursor = text.len();
    }
}
