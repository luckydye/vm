//! The look of `vm ui`, from the tokens of Shade's gpui theme: layered
//! surfaces separated by 1px borders instead of shadows, 13px text. Views take
//! every color, radius and spacing from here, in the light or dark palette of
//! the chosen appearance.
//!
//! Sizes are in rems, which gpui-component's root sets to the text size of the
//! [`Settings`], so the window scales with it. A rem of the default 13px text
//! is 13px.

use super::settings::Settings;
use gpui::{App, Pixels, Rems, SharedString, WindowAppearance, px, rems, rgb};
use gpui_component::{ActiveTheme, Theme, ThemeMode};

/// The colors of one appearance.
#[derive(Clone, Copy)]
pub struct Palette {
    /// Behind everything: the main pane and the gaps around the sidebar.
    pub window: u32,
    /// The sidebar panel floating above the window.
    pub panel: u32,
    /// Cards in the main pane.
    pub card: u32,
    /// A hovered row.
    pub hover: u32,
    /// The selected row.
    pub selected: u32,
    pub border: u32,
    /// The faint line between rows of a card.
    pub divider: u32,
    pub text: u32,
    pub muted: u32,
    pub faint: u32,
    pub running: u32,
    pub suspended: u32,
    pub danger: u32,
    /// The terminal's text and background.
    pub terminal_text: u32,
    pub terminal: u32,
    /// The terminal's 16 base ANSI colors, where Ghostty's built-in ones don't
    /// suit the appearance; `None` keeps Ghostty's.
    pub ansi: Option<[u32; 16]>,
}

pub const DARK: Palette = Palette {
    window: 0x111111,
    panel: 0x1b1b1b,
    card: 0x1e1e21,
    hover: 0x262626,
    selected: 0x2f2f32,
    border: 0x29292b,
    divider: 0x252527,
    text: 0xf5f5f4,
    muted: 0xa3a3a3,
    faint: 0x6b6b6b,
    running: 0x34d399,
    suspended: 0xfbbf24,
    danger: 0xf87171,
    terminal_text: 0xffffff,
    terminal: 0x0b0b0b,
    ansi: None,
};

pub const LIGHT: Palette = Palette {
    window: 0xf2f2f3,
    panel: 0xfbfbfb,
    card: 0xffffff,
    hover: 0xe9e9ea,
    selected: 0xe2e2e5,
    border: 0xdedee1,
    divider: 0xe8e8ea,
    text: 0x1b1b1e,
    muted: 0x6b6b70,
    faint: 0x9a9aa0,
    running: 0x16a34a,
    suspended: 0xb45309,
    danger: 0xdc2626,
    terminal_text: 0x24292f,
    terminal: 0xffffff,
    ansi: Some(LIGHT_ANSI),
};

/// GitHub Light's ANSI colors, whose dark text and saturated accents stay
/// readable on the light terminal.
const LIGHT_ANSI: [u32; 16] = [
    0x24292f, 0xcf222e, 0x116329, 0x4d2d00, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781, 0x57606a, 0xa40e26,
    0x1a7f37, 0x633c01, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
];

impl Palette {
    /// The palette of a window appearance.
    pub fn of(appearance: WindowAppearance) -> Self {
        match ThemeMode::from(appearance) {
            ThemeMode::Dark => DARK,
            ThemeMode::Light => LIGHT,
        }
    }
}

pub const PANEL_RADIUS: Pixels = px(12.);
pub const CARD_RADIUS: Pixels = px(8.);
pub const ROW_RADIUS: Pixels = px(6.);

/// `pixels` at the default 13px text size, scaled with the chosen one.
const fn scaled(pixels: f32) -> Rems {
    rems(pixels / 13.)
}

pub const SIDEBAR_WIDTH: Rems = scaled(232.);
/// Space between the window edge, the sidebar and the main pane.
pub const GAP: Pixels = px(8.);
/// Room for the traffic lights above the sidebar's content.
pub const TITLEBAR_HEIGHT: Pixels = px(30.);

pub const TEXT_SIZE: Rems = scaled(13.);
/// Secondary text: hardware, states, hints, pills.
pub const SMALL_TEXT_SIZE: Rems = scaled(12.);
/// Section labels.
pub const LABEL_SIZE: Rems = scaled(11.);
pub const HEADING_SIZE: Rems = scaled(13.);
/// Page and dialog titles.
pub const TITLE_SIZE: Rems = scaled(16.);
pub const ICON_SIZE: Rems = scaled(14.);
/// Icons inside pills and labels.
pub const SMALL_ICON_SIZE: Rems = scaled(12.);
/// A row of the sidebar.
pub const ROW_HEIGHT: Rems = scaled(28.);
/// Inputs, pills and buttons.
pub const CONTROL_HEIGHT: Rems = scaled(26.);
/// The buttons of port rows and host headers.
pub const SMALL_CONTROL_HEIGHT: Rems = scaled(22.);
/// A segment inside a segmented control's track.
pub const SEGMENT_HEIGHT: Rems = scaled(20.);

/// The fonts gpui-component picked for this host, which settings without a
/// font of their own keep.
#[derive(Clone)]
pub struct DefaultFonts {
    pub ui: SharedString,
    pub mono: SharedString,
}

impl DefaultFonts {
    pub fn of(cx: &App) -> Self {
        Self { ui: cx.theme().font_family.clone(), mono: cx.theme().mono_font_family.clone() }
    }
}

/// Sets the light or dark theme of `appearance` with the fonts and text size
/// of `settings`, and gives gpui-component's controls, such as text inputs,
/// the same surfaces.
pub fn apply(appearance: WindowAppearance, settings: &Settings, defaults: &DefaultFonts, cx: &mut App) {
    let palette = Palette::of(appearance);
    Theme::change(ThemeMode::from(appearance), None, cx);
    Theme::update(cx, |theme| {
        theme.font_size = px(settings.text_size.into());
        theme.font_family = settings.ui_font.clone().map_or(defaults.ui.clone(), SharedString::from);
        theme.mono_font_family = settings.terminal_font.clone().map_or(defaults.mono.clone(), SharedString::from);
        theme.radius = ROW_RADIUS;
        theme.radius_lg = CARD_RADIUS;
        theme.shadow = false;
        theme.focus_ring = false;
        theme.background = rgb(palette.window).into();
        theme.foreground = rgb(palette.text).into();
        theme.muted_foreground = rgb(palette.muted).into();
        theme.border = rgb(palette.border).into();
        theme.input = rgb(palette.border).into();
        theme.ring = rgb(palette.faint).into();
        theme.caret = rgb(palette.text).into();
        theme.popover = rgb(palette.panel).into();
    });
}
