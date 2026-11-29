//! Server-side title bar configuration, independent of the rendering backend.

use crate::Color;

/// When Poly adds a title bar to a toplevel window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TitleBarMode {
    /// Do not draw a title bar.
    #[default]
    Off,
    /// Require an explicit server-side decoration agreement.
    Negotiated,
    /// Respect client preferences; show when no preference is known.
    On,
    /// Show even on windows that draw their own decorations.
    Forced,
}

impl TitleBarMode {
    /// Parse the configuration spelling.
    pub fn parse(value: &str) -> Option<Self> {
        return match value {
            "off" => Some(Self::Off),
            "negotiated" => Some(Self::Negotiated),
            "on" => Some(Self::On),
            "forced" => Some(Self::Forced),
            _ => None,
        };
    }

    /// Resolve a negotiated preference (`true` means server-side).
    pub fn visible(self, server_side: Option<bool>) -> bool {
        return match self {
            Self::Off => false,
            Self::Negotiated => server_side == Some(true),
            Self::On => server_side != Some(false),
            Self::Forced => true,
        };
    }
}

/// An action button, ordered from the title towards the outside edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitleBarButton {
    /// Hide the window until restored.
    Minimize,
    /// Toggle maximum usable output size.
    Maximize,
    /// Ask the client to close.
    Close,
}

impl TitleBarButton {
    /// Parse the configuration spelling.
    pub fn parse(value: &str) -> Option<Self> {
        return match value {
            "minimize" => Some(Self::Minimize),
            "maximize" => Some(Self::Maximize),
            "close" => Some(Self::Close),
            _ => None,
        };
    }
}

/// Side of the title occupied by buttons.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TitleBarButtonPosition {
    /// Left edge, with the last configured button outermost.
    Left,
    /// Right edge, with the last configured button outermost.
    #[default]
    Right,
}

/// `general.title_bar`: sizes are in logical pixels; colors use straight alpha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleBar {
    /// Visibility policy; defaults to off.
    pub mode: TitleBarMode,
    /// Height inside the layout allocation, 16 through 128 logical pixels.
    pub height: i32,
    /// Font family (system font fallback also applies).
    pub font: String,
    /// Font size in logical pixels.
    pub font_size: i32,
    /// Side of the title occupied by buttons.
    pub button_position: TitleBarButtonPosition,
    /// Visible controls, from the title outwards; no duplicates.
    pub buttons: Vec<TitleBarButton>,
    /// Focused background.
    pub background: Color,
    /// Unfocused background.
    pub background_unfocused: Color,
    /// Focused text and symbolic icons.
    pub text: Color,
    /// Unfocused text and symbolic icons.
    pub text_unfocused: Color,
    /// Hovered button background.
    pub hover: Color,
    /// Pressed button background.
    pub pressed: Color,
    /// Hovered close button background.
    pub close_hover: Color,
}

impl Default for TitleBar {
    fn default() -> Self {
        return Self {
            mode: TitleBarMode::Off,
            height: 28,
            font: "sans-serif".to_owned(),
            font_size: 13,
            button_position: TitleBarButtonPosition::Right,
            buttons: vec![
                TitleBarButton::Minimize,
                TitleBarButton::Maximize,
                TitleBarButton::Close,
            ],
            background: Color::rgb(0x29, 0x29, 0x33),
            background_unfocused: Color::rgb(0x1a, 0x1a, 0x1f),
            text: Color::rgb(0xe8, 0xe8, 0xea),
            text_unfocused: Color::rgb(0x8a, 0x8a, 0x92),
            hover: Color::rgba(255, 255, 255, 35),
            pressed: Color::rgba(0, 0, 0, 80),
            close_hover: Color::rgb(0xc4, 0x37, 0x37),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_respects_negotiation() {
        for preference in [None, Some(false), Some(true)] {
            assert!(!TitleBarMode::Off.visible(preference));
            assert!(TitleBarMode::Forced.visible(preference));
            assert_eq!(
                TitleBarMode::Negotiated.visible(preference),
                preference == Some(true)
            );
            assert_eq!(
                TitleBarMode::On.visible(preference),
                preference != Some(false)
            );
        }
    }
}
