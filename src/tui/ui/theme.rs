//! Rendering theme and style helpers.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Block;

// ── Theme ───────────────────────────────────────────────────────────────────

/// Color/attribute policy for rendering.
///
/// When `color` is false (the `NO_COLOR` environment variable is present) no
/// foreground/background colors are emitted; the UI relies on attributes
/// (bold, reverse, underline) and the `▸` selection marker instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub color: bool,
}

impl Theme {
    /// Build a theme from whether `NO_COLOR` is present (presence-based).
    pub fn from_no_color(no_color_set: bool) -> Self {
        Self {
            color: !no_color_set,
        }
    }

    /// Read `NO_COLOR` from the process environment (presence-based, including
    /// an empty value).
    pub fn from_env() -> Self {
        Self::from_no_color(std::env::var_os("NO_COLOR").is_some())
    }

    /// Colored theme (default when `NO_COLOR` is unset).
    pub fn colored() -> Self {
        Self { color: true }
    }

    /// Plain theme (attributes + markers only, no colors).
    pub fn plain() -> Self {
        Self { color: false }
    }

    /// Apply `color` + `modifier` when colors are allowed, otherwise only
    /// `modifier`.
    pub(super) fn paint(self, color: Color, modifier: Modifier) -> Style {
        let style = Style::new().add_modifier(modifier);
        if self.color { style.fg(color) } else { style }
    }
}

pub(super) fn path_style(theme: &Theme) -> Style {
    theme.paint(Color::Cyan, Modifier::BOLD)
}

pub(super) fn pos_style(theme: &Theme) -> Style {
    theme.paint(Color::Green, Modifier::BOLD)
}

/// Snippet text keeps the terminal's default foreground (no `DIM`, no gray)
/// so it stays readable on both light and dark terminals.
pub(super) fn snippet_style() -> Style {
    Style::new()
}

/// Matched text: red+bold+underline when colors are enabled, bold+underline
/// (visible on any background and under selection) when `NO_COLOR` is set.
pub(super) fn match_style(theme: &Theme) -> Style {
    theme.paint(Color::Red, Modifier::BOLD | Modifier::UNDERLINED)
}

pub(super) fn fuzzy_match_style(theme: &Theme) -> Style {
    theme.paint(Color::Yellow, Modifier::BOLD | Modifier::UNDERLINED)
}

pub(super) fn error_style(theme: &Theme) -> Style {
    theme.paint(Color::LightRed, Modifier::BOLD)
}

pub(super) fn warning_style(theme: &Theme) -> Style {
    theme.paint(Color::Yellow, Modifier::BOLD)
}

pub(super) fn accent_style(theme: &Theme) -> Style {
    theme.paint(Color::Cyan, Modifier::BOLD)
}

pub(super) fn secondary_style(theme: &Theme) -> Style {
    theme.paint(Color::Gray, Modifier::empty())
}

pub(super) fn selected_patch(selected: bool) -> Style {
    if selected {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::new()
    }
}

pub(super) fn panel_block(title: String, theme: &Theme) -> Block<'static> {
    let title_style = if theme.color {
        Style::new().fg(Color::Gray)
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    };
    let border_style = if theme.color {
        Style::new().fg(Color::DarkGray)
    } else {
        Style::new()
    };
    Block::bordered()
        .title(Line::from(title).style(title_style))
        .border_style(border_style)
}
