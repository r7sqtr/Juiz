use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex, PoisonError};

use juiz_store::TagColor;
use gpui_kit::component::theme::{Theme, ThemeConfig, ThemeMode};
use gpui_kit::*;
use serde_json::{Map, Value};

use crate::settings::{Appearance, Settings};

/// The family name of the bundled code font.
pub const CODE_FONT: &str = "IBM Plex Mono";

/// The identifier of Juiz's own theme, which is in use until another is chosen.
pub const DEFAULT_THEME: &str = "juiz";

/// The colors of a theme in the light or the dark appearance: those Juiz paints with itself, and those its
/// component theme is built from.
#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    pub window: Hsla,
    pub rail: Hsla,
    pub header: Hsla,
    pub content: Hsla,
    pub separator: Hsla,
    pub grid: Hsla,
    pub label: Hsla,
    pub secondary: Hsla,
    pub tertiary: Hsla,
    pub selection: Hsla,
    pub selection_text: Hsla,
    pub cell_range: Hsla,
    pub change_modified: Hsla,
    pub change_added: Hsla,
    pub change_deleted: Hsla,
    pub change_deleted_text: Hsla,
    pub pending_bar: Hsla,
    pub pending_text: Hsla,
    pub pending_dot: Hsla,
    pub warning_text: Hsla,
    pub error_text: Hsla,
    pub destructive_text: Hsla,
    pub find_match: Hsla,
    pub find_current: Hsla,
    pub button: Hsla,
    pub chip: Hsla,
    pub hover: Hsla,
    /// The well of a segmented control (`--seg-bg`).
    pub segment: Hsla,
    /// The selected segment of a segmented control (`--seg-on`).
    pub segment_on: Hsla,
    /// The ground of menus and popover panels (`--menu-bg`).
    pub menu: Hsla,
    pub accent: Hsla,
    pub production_band: Hsla,
    pub production_background: Hsla,
    pub production_text: Hsla,
    pub syntax_keyword: Hsla,
    pub syntax_string: Hsla,
    pub syntax_number: Hsla,
    pub syntax_comment: Hsla,
    /// Type and table names in the SQL editor.
    pub syntax_type: Hsla,
    /// Function calls in the SQL editor.
    pub syntax_function: Hsla,
    /// Text on a ground of the accent, or of the danger, warning, success and info colors of components.
    pub on_accent: Hsla,
    /// The accent of a primary control under the pointer.
    pub accent_hover: Hsla,
    /// The accent of a primary control being pressed.
    pub accent_active: Hsla,
    /// The ground of selected text in fields.
    pub text_selection: Hsla,
    /// The ground of every other row of a component table.
    pub table_stripe: Hsla,
    pub success: Hsla,
    /// Links in components.
    pub link: Hsla,
    /// The underline of errors in the SQL editor.
    pub problem_error: Hsla,
    /// The underline of warnings in the SQL editor.
    pub problem_warning: Hsla,
}

impl Palette {
    /// This palette with the grounds of regions and controls at `opacity`, and everything drawn on them, text,
    /// lines, selections, changed rows and menus, as it is.
    fn see_through(&self, opacity: f32) -> Palette {
        let mut palette = self.clone();
        let grounds = [
            &mut palette.window,
            &mut palette.rail,
            &mut palette.header,
            &mut palette.content,
            &mut palette.table_stripe,
            &mut palette.button,
            &mut palette.chip,
            &mut palette.hover,
            &mut palette.segment,
            &mut palette.segment_on,
        ];
        for ground in grounds {
            *ground = ground.opacity(opacity);
        }
        palette
    }
}

/// A theme that can be chosen in Settings, in its light or its dark appearance.
pub struct ColorTheme {
    /// The identifier kept in Settings. The light and the dark appearance of a theme share it.
    pub id: &'static str,
    /// The name shown in Settings, which the component theme also goes by.
    pub name: &'static str,
    pub dark: bool,
    pub palette: Palette,
}

fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

fn hex_alpha(value: u32, alpha: f32) -> Hsla {
    let mut color: Hsla = rgb(value).into();
    color.a = alpha;
    color
}

/// `color` laid over `ground` with the opacity `amount`, as one opaque color.
fn mix(color: u32, ground: u32, amount: f32) -> Hsla {
    let channel = |shift: u32| (((color >> shift) & 0xFF) as f32 * amount + ((ground >> shift) & 0xFF) as f32 * (1. - amount)) / 255.;
    Rgba { r: channel(16), g: channel(8), b: channel(0), a: 1. }.into()
}

/// `value` with its lightness raised by `amount`, or lowered when `amount` is negative.
fn lightness(value: u32, amount: f32) -> Hsla {
    let mut color = hex(value);
    color.l = (color.l + amount).clamp(0., 1.);
    color
}

/// Every theme, Juiz's light and dark first, in the order Settings lists them.
static THEMES: LazyLock<[ColorTheme; 11]> = LazyLock::new(all_themes);

/// Builds [`THEMES`].
fn all_themes() -> [ColorTheme; 11] {
    [
        juiz_light(),
        juiz_dark(),
        one_light(),
        one_dark(),
        solarized_osaka(),
        everforest_light(),
        everforest_dark(),
        catppuccin_macchiato(),
        ayu_light(),
        ayu_mirage(),
        ayu_dark(),
    ]
}

fn juiz_light() -> ColorTheme {
    ColorTheme {
        id: DEFAULT_THEME,
        name: "Juiz Light",
        dark: false,
        palette: Palette {
            window: hex(0xFBFBFC),
            rail: hex(0xF3F4F8),
            header: hex(0xF6F8FE),
            content: hex(0xFFFFFF),
            separator: hex(0xE6E8EE),
            grid: hex(0xE9EBF0),
            label: hex(0x171A21),
            secondary: hex(0x596172),
            tertiary: hex(0x8A91A0),
            selection: hex(0xE3ECFF),
            selection_text: hex(0x0B3FA8),
            cell_range: hex(0xDCE8FF),
            change_modified: hex(0xFFF3C4),
            change_added: hex(0xDDF4E4),
            change_deleted: hex(0xFDE3E1),
            change_deleted_text: hex(0xB3261E),
            pending_bar: hex(0xFFF4D6),
            pending_text: hex(0x7A4A00),
            pending_dot: hex(0xFF9500),
            warning_text: hex(0x8A5300),
            error_text: hex(0xC4251C),
            destructive_text: hex(0xC4251C),
            find_match: hex(0xFFF1A8),
            find_current: hex(0xFFC94D),
            button: hex(0xFFFFFF),
            chip: hex(0xF0F3FA),
            hover: hex_alpha(0x171A21, 0.05),
            segment: hex(0xEEF0F5),
            segment_on: hex(0xFFFFFF),
            menu: hex(0xFFFFFF),
            accent: hex(0x007AFF),
            production_band: hex(0xD70015),
            production_background: hex(0xFFE5E3),
            production_text: hex(0xC4251C),
            syntax_keyword: hex(0x1A7A48),
            syntax_string: hex(0xB35E00),
            syntax_number: hex(0x1F6FB2),
            syntax_comment: hex(0x6E6E73),
            syntax_type: hex(0x1F6FB2),
            syntax_function: hex(0x171A21),
            on_accent: hex(0xFFFFFF),
            accent_hover: hex(0x1A88FF),
            accent_active: hex(0x006AE0),
            text_selection: hex(0xB3D7FF),
            table_stripe: hex(0xFAFBFD),
            success: hex(0x34C759),
            link: hex(0x0057B8),
            problem_error: hex(0xFF3B30),
            problem_warning: hex(0xFF9500),
        },
    }
}

fn juiz_dark() -> ColorTheme {
    ColorTheme {
        id: DEFAULT_THEME,
        name: "Juiz Dark",
        dark: true,
        palette: Palette {
            window: hex(0x1A1C22),
            rail: hex(0x15171C),
            header: hex(0x1A1D25),
            content: hex(0x13151A),
            separator: hex(0x2A2E38),
            grid: hex(0x262A33),
            label: hex(0xE8EBF2),
            secondary: hex(0x9AA3B5),
            tertiary: hex(0x6B7385),
            selection: hex(0x1D2F55),
            selection_text: hex(0xBCD2FF),
            cell_range: hex(0x1F3358),
            change_modified: hex(0x4D4113),
            change_added: hex(0x1D3F27),
            change_deleted: hex(0x4A1F1D),
            change_deleted_text: hex(0xFF8A80),
            pending_bar: hex(0x3D3014),
            pending_text: hex(0xFFD27A),
            pending_dot: hex(0xFF9F0A),
            warning_text: hex(0xFFCC66),
            error_text: hex(0xFF6961),
            destructive_text: hex(0xFFA39B),
            find_match: hex(0xE9D86A),
            find_current: hex(0xFFB340),
            button: hex(0x262A34),
            chip: hex(0x232733),
            hover: hex_alpha(0xFFFFFF, 0.05),
            segment: hex(0x232733),
            segment_on: hex(0x3A3F4B),
            menu: hex(0x20232B),
            accent: hex(0x0A84FF),
            production_band: hex(0xFF453A),
            production_background: hex(0x4F1A17),
            production_text: hex(0xFF7B72),
            syntax_keyword: hex(0x5AD896),
            syntax_string: hex(0xECC683),
            syntax_number: hex(0x86C9F2),
            syntax_comment: hex(0x8E8E93),
            syntax_type: hex(0x86C9F2),
            syntax_function: hex(0xE8EBF2),
            on_accent: hex(0xFFFFFF),
            accent_hover: hex(0x2A95FF),
            accent_active: hex(0x0070E0),
            text_selection: hex(0x264F78),
            table_stripe: hex(0x16181E),
            success: hex(0x30D158),
            link: hex(0x6CB2FF),
            problem_error: hex(0xFF453A),
            problem_warning: hex(0xFF9F0A),
        },
    }
}

fn one_light() -> ColorTheme {
    ColorTheme {
        id: "one",
        name: "One Light",
        dark: false,
        palette: Palette {
            window: hex(0xEAEAEB),
            rail: hex(0xE3E3E3),
            header: hex(0xF2F2F2),
            content: hex(0xFAFAFA),
            separator: hex(0xDBDBDC),
            grid: mix(0x383A42, 0xFAFAFA, 0.1),
            label: hex(0x383A42),
            secondary: hex(0x696C77),
            tertiary: hex(0xA0A1A7),
            selection: hex(0xDBDBDC),
            selection_text: hex(0x232324),
            cell_range: hex(0xCBD2F9),
            change_modified: mix(0xF2A60D, 0xFAFAFA, 0.15),
            change_added: mix(0x2DB448, 0xFAFAFA, 0.15),
            change_deleted: mix(0xFF1414, 0xFAFAFA, 0.1),
            change_deleted_text: hex(0xCA1243),
            pending_bar: mix(0xC49331, 0xFAFAFA, 0.15),
            pending_text: hex(0xB76B01),
            pending_dot: hex(0xD5880B),
            warning_text: hex(0xB76B01),
            error_text: hex(0xCA1243),
            destructive_text: hex(0xCA1243),
            find_match: mix(0xF2A60D, 0xFFFFFF, 0.35),
            find_current: hex(0xF2A60D),
            button: hex(0xFFFFFF),
            chip: hex(0xE5E5E6),
            hover: hex_alpha(0x383A42, 0.06),
            segment: hex(0xDBDBDC),
            segment_on: hex(0xFFFFFF),
            menu: hex(0xF2F2F2),
            accent: hex(0x5871EF),
            production_band: hex(0xE04B3E),
            production_background: mix(0xE04B3E, 0xFAFAFA, 0.15),
            production_text: hex(0xCA1243),
            syntax_keyword: hex(0xA626A4),
            syntax_string: hex(0x50A14F),
            syntax_number: hex(0xB76B01),
            syntax_comment: hex(0xA0A1A7),
            syntax_type: hex(0xCB7701),
            syntax_function: hex(0x4078F2),
            on_accent: hex(0xFFFFFF),
            accent_hover: lightness(0x5871EF, 0.05),
            accent_active: lightness(0x5871EF, -0.07),
            text_selection: hex(0xE5E5E6),
            table_stripe: mix(0x383A42, 0xFAFAFA, 0.025),
            success: hex(0x2DB448),
            link: hex(0x1492FF),
            problem_error: hex(0xF42A2A),
            problem_warning: hex(0xD5880B),
        },
    }
}

fn one_dark() -> ColorTheme {
    ColorTheme {
        id: "one",
        name: "One Dark",
        dark: true,
        palette: Palette {
            window: hex(0x21252B),
            rail: hex(0x1B1D23),
            header: hex(0x31363F),
            content: hex(0x282C34),
            separator: hex(0x181A1F),
            grid: mix(0xABB2BF, 0x282C34, 0.15),
            label: hex(0xABB2BF),
            secondary: hex(0x828997),
            tertiary: hex(0x636D83),
            selection: hex(0x3A3F4B),
            selection_text: hex(0xD7DAE0),
            cell_range: hex(0x2A3956),
            change_modified: mix(0xE0C285, 0x282C34, 0.2),
            change_added: mix(0x43D08A, 0x282C34, 0.2),
            change_deleted: mix(0xE05252, 0x282C34, 0.2),
            change_deleted_text: hex(0xE06C75),
            pending_bar: mix(0xAD7C0B, 0x282C34, 0.3),
            pending_text: hex(0xE2C08D),
            pending_dot: hex(0xD19A66),
            warning_text: hex(0xE2C08D),
            error_text: hex(0xFF6347),
            destructive_text: hex(0xE06C75),
            find_match: hex(0xE5C07B),
            find_current: hex(0xD19A66),
            button: hex(0x353B45),
            chip: hex(0x31363F),
            hover: hex_alpha(0xABB2BF, 0.06),
            segment: hex(0x1B1D23),
            segment_on: hex(0x353B45),
            menu: hex(0x252830),
            accent: hex(0x4D78CC),
            production_band: hex(0xD13B2E),
            production_background: mix(0xD13B2E, 0x282C34, 0.2),
            production_text: hex(0xFF6347),
            syntax_keyword: hex(0xC678DD),
            syntax_string: hex(0x98C379),
            syntax_number: hex(0xD19A66),
            syntax_comment: hex(0x5C6370),
            syntax_type: hex(0xE5C07B),
            syntax_function: hex(0x61AFEF),
            on_accent: hex(0xFFFFFF),
            accent_hover: lightness(0x4D78CC, 0.05),
            accent_active: lightness(0x4D78CC, -0.07),
            text_selection: hex(0x3E4451),
            table_stripe: mix(0xABB2BF, 0x282C34, 0.025),
            success: hex(0x73C990),
            link: hex(0x6494ED),
            problem_error: hex(0xFF6347),
            problem_warning: hex(0xE2C08D),
        },
    }
}

fn solarized_osaka() -> ColorTheme {
    ColorTheme {
        id: "solarized-osaka",
        name: "Solarized Osaka",
        dark: true,
        palette: Palette {
            window: hex(0x002C38),
            rail: hex(0x001419),
            header: hex(0x002C38),
            content: hex(0x001419),
            separator: hex(0x063540),
            grid: hex(0x063540),
            label: hex(0x9EABAC),
            secondary: hex(0x839395),
            tertiary: hex(0x576D74),
            selection: hex(0x063540),
            selection_text: hex(0xADB7B7),
            cell_range: hex(0x0F3856),
            change_modified: hex(0x332700),
            change_added: hex(0x103A3C),
            change_deleted: hex(0x570F0E),
            change_deleted_text: hex(0xF55350),
            pending_bar: hex(0x3C1403),
            pending_text: hex(0xFED54C),
            pending_dot: hex(0xC94C16),
            warning_text: hex(0xB28500),
            error_text: hex(0xDB302D),
            destructive_text: hex(0xF55350),
            find_match: hex(0xB28500),
            find_current: hex(0xC94C16),
            button: hex(0x063540),
            chip: hex(0x063540),
            hover: hex_alpha(0x9EABAC, 0.06),
            segment: hex(0x001419),
            segment_on: hex(0x063540),
            menu: hex(0x063540),
            accent: hex(0x268BD3),
            production_band: hex(0xDB302D),
            production_background: hex(0x380605),
            production_text: hex(0xF55350),
            syntax_keyword: hex(0x849900),
            syntax_string: hex(0x29A298),
            syntax_number: hex(0x29A298),
            syntax_comment: hex(0x576D74),
            syntax_type: hex(0xB28500),
            syntax_function: hex(0x268BD3),
            on_accent: hex(0xFDF5E2),
            accent_hover: lightness(0x268BD3, 0.05),
            accent_active: lightness(0x268BD3, -0.07),
            text_selection: hex(0x063540),
            table_stripe: mix(0x9EABAC, 0x001419, 0.025),
            success: hex(0x849900),
            link: hex(0x268BD3),
            problem_error: hex(0xDB302D),
            problem_warning: hex(0xB28500),
        },
    }
}

fn everforest_light() -> ColorTheme {
    ColorTheme {
        id: "everforest",
        name: "Everforest Light",
        dark: false,
        palette: Palette {
            window: hex(0xFDF6E3),
            rail: hex(0xEFEBD4),
            header: hex(0xF4F0D9),
            content: hex(0xFDF6E3),
            separator: hex(0xE0DCC7),
            grid: hex(0xE6E2CC),
            label: hex(0x5C6A72),
            secondary: hex(0x829181),
            tertiary: hex(0xA6B0A0),
            selection: hex(0xF0F1D2),
            selection_text: hex(0x5C6A72),
            cell_range: mix(0x3A94C5, 0xFDF6E3, 0.2),
            change_modified: hex(0xFAEDCD),
            change_added: hex(0xF0F1D2),
            change_deleted: hex(0xFDE3DA),
            change_deleted_text: hex(0xF85552),
            pending_bar: hex(0xFAEDCD),
            pending_text: hex(0xF57D26),
            pending_dot: hex(0xF57D26),
            warning_text: hex(0xF57D26),
            error_text: hex(0xF85552),
            destructive_text: hex(0xF85552),
            find_match: mix(0xDFA000, 0xFDF6E3, 0.4),
            find_current: hex(0xF57D26),
            button: hex(0xFDF6E3),
            chip: hex(0xEFEBD4),
            hover: hex_alpha(0x5C6A72, 0.06),
            segment: hex(0xEFEBD4),
            segment_on: hex(0xFDF6E3),
            menu: hex(0xFDF6E3),
            accent: hex(0x93B259),
            production_band: hex(0xF85552),
            production_background: hex(0xFDE3DA),
            production_text: hex(0xF85552),
            syntax_keyword: hex(0xF85552),
            syntax_string: hex(0x8DA101),
            syntax_number: hex(0xDF69BA),
            syntax_comment: hex(0x939F91),
            syntax_type: hex(0xDFA000),
            syntax_function: hex(0x8DA101),
            on_accent: hex(0xFDF6E3),
            accent_hover: lightness(0x93B259, 0.05),
            accent_active: lightness(0x93B259, -0.07),
            text_selection: hex(0xEAEDC8),
            table_stripe: mix(0x5C6A72, 0xFDF6E3, 0.025),
            success: hex(0x8DA101),
            link: hex(0x3A94C5),
            problem_error: hex(0xF85552),
            problem_warning: hex(0xDFA000),
        },
    }
}

fn everforest_dark() -> ColorTheme {
    ColorTheme {
        id: "everforest",
        name: "Everforest Dark",
        dark: true,
        palette: Palette {
            window: hex(0x2D353B),
            rail: hex(0x232A2E),
            header: hex(0x343F44),
            content: hex(0x2D353B),
            separator: hex(0x4F585E),
            grid: hex(0x3D484D),
            label: hex(0xD3C6AA),
            secondary: hex(0x9DA9A0),
            tertiary: hex(0x7A8478),
            selection: hex(0x425047),
            selection_text: hex(0xD3C6AA),
            cell_range: hex(0x3A515D),
            change_modified: hex(0x4D4C43),
            change_added: hex(0x425047),
            change_deleted: hex(0x514045),
            change_deleted_text: hex(0xE67E80),
            pending_bar: hex(0x4D4C43),
            pending_text: hex(0xDBBC7F),
            pending_dot: hex(0xE69875),
            warning_text: hex(0xDBBC7F),
            error_text: hex(0xE67E80),
            destructive_text: hex(0xE67E80),
            find_match: hex(0xDBBC7F),
            find_current: hex(0xE69875),
            button: hex(0x3D484D),
            chip: hex(0x343F44),
            hover: hex_alpha(0xD3C6AA, 0.06),
            segment: hex(0x232A2E),
            segment_on: hex(0x475258),
            menu: hex(0x3D484D),
            accent: hex(0xA7C080),
            production_band: hex(0xE67E80),
            production_background: hex(0x514045),
            production_text: hex(0xE67E80),
            syntax_keyword: hex(0xE67E80),
            syntax_string: hex(0xA7C080),
            syntax_number: hex(0xD699B6),
            syntax_comment: hex(0x859289),
            syntax_type: hex(0xDBBC7F),
            syntax_function: hex(0xA7C080),
            on_accent: hex(0x2D353B),
            accent_hover: lightness(0xA7C080, 0.05),
            accent_active: lightness(0xA7C080, -0.07),
            text_selection: hex(0x543A48),
            table_stripe: mix(0xD3C6AA, 0x2D353B, 0.025),
            success: hex(0xA7C080),
            link: hex(0x7FBBB3),
            problem_error: hex(0xE67E80),
            problem_warning: hex(0xDBBC7F),
        },
    }
}

fn catppuccin_macchiato() -> ColorTheme {
    ColorTheme {
        id: "catppuccin-macchiato",
        name: "Catppuccin Macchiato",
        dark: true,
        palette: Palette {
            window: hex(0x1E2030),
            rail: hex(0x181926),
            header: mix(0xCAD3F5, 0x24273A, 0.1),
            content: hex(0x24273A),
            separator: hex(0x363A4F),
            grid: hex(0x363A4F),
            label: hex(0xCAD3F5),
            secondary: hex(0xA5ADCB),
            tertiary: hex(0x8087A2),
            selection: hex(0x494D64),
            selection_text: hex(0xCAD3F5),
            cell_range: mix(0x939AB7, 0x24273A, 0.3),
            change_modified: mix(0xEED49F, 0x24273A, 0.2),
            change_added: mix(0xA6DA95, 0x24273A, 0.2),
            change_deleted: mix(0xED8796, 0x24273A, 0.2),
            change_deleted_text: hex(0xED8796),
            pending_bar: mix(0xF5A97F, 0x24273A, 0.2),
            pending_text: hex(0xEED49F),
            pending_dot: hex(0xF5A97F),
            warning_text: hex(0xEED49F),
            error_text: hex(0xED8796),
            destructive_text: hex(0xEE99A0),
            find_match: hex(0xEED49F),
            find_current: hex(0xF5A97F),
            button: hex(0x363A4F),
            chip: hex(0x363A4F),
            hover: hex_alpha(0xCAD3F5, 0.06),
            segment: hex(0x181926),
            segment_on: hex(0x494D64),
            menu: hex(0x363A4F),
            accent: hex(0x8AADF4),
            production_band: hex(0xED8796),
            production_background: mix(0xED8796, 0x24273A, 0.2),
            production_text: hex(0xED8796),
            syntax_keyword: hex(0xC6A0F6),
            syntax_string: hex(0xA6DA95),
            syntax_number: hex(0xF5A97F),
            syntax_comment: hex(0x939AB7),
            syntax_type: hex(0xEED49F),
            syntax_function: hex(0x8AADF4),
            on_accent: hex(0x24273A),
            accent_hover: lightness(0x8AADF4, 0.05),
            accent_active: lightness(0x8AADF4, -0.07),
            text_selection: mix(0x939AB7, 0x24273A, 0.25),
            table_stripe: mix(0xCAD3F5, 0x24273A, 0.025),
            success: hex(0xA6DA95),
            link: hex(0x8AADF4),
            problem_error: hex(0xED8796),
            problem_warning: hex(0xEED49F),
        },
    }
}

fn ayu_light() -> ColorTheme {
    ColorTheme {
        id: "ayu",
        name: "Ayu Light",
        dark: false,
        palette: Palette {
            window: hex(0xF8F9FA),
            rail: hex(0xEBEEF0),
            header: mix(0x828E9F, 0xFCFCFC, 0.102),
            content: hex(0xFCFCFC),
            separator: mix(0x6B7D8F, 0xF8F9FA, 0.122),
            grid: mix(0x828E9F, 0xFCFCFC, 0.18),
            label: hex(0x5C6166),
            secondary: hex(0x828E9F),
            tertiary: hex(0xADAEB1),
            selection: mix(0x6B7D8F, 0xF8F9FA, 0.141),
            selection_text: hex(0x5C6166),
            cell_range: mix(0x035BD6, 0xFCFCFC, 0.149),
            change_modified: mix(0xEBA400, 0xFCFCFC, 0.15),
            change_added: mix(0x6CBF43, 0xFCFCFC, 0.15),
            change_deleted: mix(0xFF7383, 0xFCFCFC, 0.15),
            change_deleted_text: hex(0xE65050),
            pending_bar: mix(0xF29718, 0xFCFCFC, 0.15),
            pending_text: hex(0x7E4B01),
            pending_dot: hex(0xF29718),
            warning_text: hex(0x7E4B01),
            error_text: hex(0xE65050),
            destructive_text: hex(0xE65050),
            find_match: hex(0xFFE294),
            find_current: hex(0xEBA400),
            button: hex(0xFFFFFF),
            chip: hex(0xEBEEF0),
            hover: hex_alpha(0x5C6166, 0.06),
            segment: hex(0xEBEEF0),
            segment_on: hex(0xFFFFFF),
            menu: hex(0xFFFFFF),
            accent: hex(0xF29718),
            production_band: hex(0xE65050),
            production_background: mix(0xE65050, 0xFCFCFC, 0.15),
            production_text: hex(0xE65050),
            syntax_keyword: hex(0xFA8532),
            syntax_string: hex(0x86B300),
            syntax_number: hex(0xA37ACC),
            syntax_comment: hex(0xADAEB1),
            syntax_type: hex(0x22A4E6),
            syntax_function: hex(0xEBA400),
            on_accent: hex(0x7E4B01),
            accent_hover: lightness(0xF29718, 0.05),
            accent_active: lightness(0xF29718, -0.07),
            text_selection: mix(0x035BD6, 0xFCFCFC, 0.149),
            table_stripe: mix(0x5C6166, 0xFCFCFC, 0.025),
            success: hex(0x6CBF43),
            link: hex(0x22A4E6),
            problem_error: hex(0xE65050),
            problem_warning: hex(0xF29718),
        },
    }
}

fn ayu_mirage() -> ColorTheme {
    ColorTheme {
        id: "ayu-mirage",
        name: "Ayu Mirage",
        dark: true,
        palette: Palette {
            window: hex(0x1F2430),
            rail: hex(0x181C26),
            header: hex(0x1A1F29),
            content: hex(0x242936),
            separator: hex(0x171B24),
            grid: mix(0x707A8C, 0x242936, 0.231),
            label: hex(0xCCCAC2),
            secondary: hex(0x707A8C),
            tertiary: hex(0x6E7C8F),
            selection: mix(0x637599, 0x1F2430, 0.149),
            selection_text: hex(0xCCCAC2),
            cell_range: mix(0x409FFF, 0x242936, 0.251),
            change_modified: mix(0xFFCD66, 0x242936, 0.2),
            change_added: mix(0x87D96C, 0x242936, 0.2),
            change_deleted: mix(0xF27983, 0x242936, 0.2),
            change_deleted_text: hex(0xF27983),
            pending_bar: mix(0xFFA659, 0x242936, 0.2),
            pending_text: hex(0xFFCC66),
            pending_dot: hex(0xFFA659),
            warning_text: hex(0xFFCC66),
            error_text: hex(0xFF6666),
            destructive_text: hex(0xF28779),
            find_match: hex(0xFFCD66),
            find_current: hex(0xFFA659),
            button: hex(0x282E3B),
            chip: hex(0x282E3B),
            hover: hex_alpha(0xCCCAC2, 0.06),
            segment: hex(0x181C26),
            segment_on: hex(0x282E3B),
            menu: hex(0x1C212C),
            accent: hex(0xFFCC66),
            production_band: hex(0xFF6666),
            production_background: mix(0xFF6666, 0x242936, 0.2),
            production_text: hex(0xF28779),
            syntax_keyword: hex(0xFFA659),
            syntax_string: hex(0xD5FF80),
            syntax_number: hex(0xDFBFFF),
            syntax_comment: hex(0x6E7C8F),
            syntax_type: hex(0x73D0FF),
            syntax_function: hex(0xFFCD66),
            on_accent: hex(0x735923),
            accent_hover: lightness(0xFFCC66, 0.05),
            accent_active: lightness(0xFFCC66, -0.07),
            text_selection: mix(0x409FFF, 0x242936, 0.251),
            table_stripe: mix(0xCCCAC2, 0x242936, 0.025),
            success: hex(0x87D96C),
            link: hex(0x73D0FF),
            problem_error: hex(0xFF6666),
            problem_warning: hex(0xFFCC66),
        },
    }
}

fn ayu_dark() -> ColorTheme {
    ColorTheme {
        id: "ayu",
        name: "Ayu Dark",
        dark: true,
        palette: Palette {
            window: hex(0x0D1017),
            rail: hex(0x010102),
            header: hex(0x161A24),
            content: hex(0x10141C),
            separator: hex(0x1B1F29),
            grid: mix(0x5A6378, 0x10141C, 0.259),
            label: hex(0xBFBDB6),
            secondary: hex(0x5A6378),
            tertiary: hex(0x5A6673),
            selection: mix(0x475266, 0x0D1017, 0.251),
            selection_text: hex(0xBFBDB6),
            cell_range: mix(0x3388FF, 0x10141C, 0.251),
            change_modified: mix(0xFFB454, 0x10141C, 0.2),
            change_added: mix(0x70BF56, 0x10141C, 0.2),
            change_deleted: mix(0xF26D78, 0x10141C, 0.2),
            change_deleted_text: hex(0xF26D78),
            pending_bar: mix(0xFF8F40, 0x10141C, 0.2),
            pending_text: hex(0xE6B450),
            pending_dot: hex(0xFF8F40),
            warning_text: hex(0xE6B450),
            error_text: hex(0xD95757),
            destructive_text: hex(0xF07178),
            find_match: hex(0xFFB454),
            find_current: hex(0xFF8F40),
            button: hex(0x141821),
            chip: hex(0x141821),
            hover: hex_alpha(0xBFBDB6, 0.06),
            segment: hex(0x010102),
            segment_on: hex(0x141821),
            menu: hex(0x0F131A),
            accent: hex(0xE6B450),
            production_band: hex(0xD95757),
            production_background: mix(0xD95757, 0x10141C, 0.2),
            production_text: hex(0xF07178),
            syntax_keyword: hex(0xFF8F40),
            syntax_string: hex(0xAAD94C),
            syntax_number: hex(0xD2A6FF),
            syntax_comment: hex(0x5A6673),
            syntax_type: hex(0x59C2FF),
            syntax_function: hex(0xFFB454),
            on_accent: hex(0x765B24),
            accent_hover: lightness(0xE6B450, 0.05),
            accent_active: lightness(0xE6B450, -0.07),
            text_selection: mix(0x3388FF, 0x10141C, 0.251),
            table_stripe: mix(0xBFBDB6, 0x10141C, 0.025),
            success: hex(0x70BF56),
            link: hex(0x59C2FF),
            problem_error: hex(0xD95757),
            problem_warning: hex(0xE6B450),
        },
    }
}

/// The dot, the label ground and the label text of each tag color, by its saved name.
pub struct TagTone {
    pub dot: Hsla,
    pub background: Hsla,
    pub text: Hsla,
}

/// The tone of a tag color.
pub fn tag_tone(color: TagColor, cx: &App) -> TagTone {
    let dark = is_dark(cx);
    let pick = |light: (u32, u32, u32), night: (u32, u32, u32)| {
        let (dot, background, text) = if dark { night } else { light };
        TagTone { dot: hex(dot), background: hex(background), text: hex(text) }
    };
    match color {
        TagColor::Red => pick((0xD70015, 0xFFE5E3, 0xC4251C), (0xFF453A, 0x4F1A17, 0xFF7B72)),
        TagColor::Orange => pick((0xFF9500, 0xFFF0DC, 0xA85400), (0xFF9F0A, 0x4A2F0C, 0xFFB54D)),
        TagColor::Yellow => pick((0xE6B800, 0xFFF6CC, 0x7A6000), (0xFFD60A, 0x463A0B, 0xFFD84D)),
        TagColor::Green => pick((0x34C759, 0xE3F6E8, 0x1A7F37), (0x30D158, 0x173D22, 0x5BE584)),
        TagColor::Blue => pick((0x007AFF, 0xE1EDFF, 0x0057B8), (0x0A84FF, 0x14304F, 0x6CB2FF)),
        TagColor::Purple => pick((0x8E5BD8, 0xEFE7FB, 0x6A3BB5), (0xB48CF2, 0x2F2147, 0xC9A8FF)),
        TagColor::Gray => pick((0x8A91A0, 0xECEEF2, 0x596172), (0x8E95A3, 0x2A2E38, 0xB4BAC6)),
    }
}

/// Whether the dark appearance is in use.
pub fn is_dark(cx: &App) -> bool {
    Theme::global(cx).mode.is_dark()
}

/// The themes of the light or the dark appearance, Juiz's first, in the order Settings lists them.
pub fn themes(dark: bool) -> impl Iterator<Item = &'static ColorTheme> {
    THEMES.iter().filter(move |theme| theme.dark == dark)
}

/// Juiz's own theme in the light or the dark appearance.
fn juiz(dark: bool) -> &'static ColorTheme {
    &THEMES[usize::from(dark)]
}

/// The theme `id` of the light or the dark appearance, or Juiz's when there is no such theme.
pub fn color_theme(id: &str, dark: bool) -> &'static ColorTheme {
    themes(dark).find(|theme| theme.id == id).unwrap_or_else(|| juiz(dark))
}

/// The theme whose component theme is applied, or Juiz's before one is.
fn current_theme(cx: &App) -> &'static ColorTheme {
    let theme = Theme::global(cx);
    let dark = theme.mode.is_dark();
    let name: &str = theme.theme_name().as_ref();
    themes(dark).find(|candidate| candidate.name == name).unwrap_or_else(|| juiz(dark))
}

/// The palette of the theme and the appearance in use, fully opaque. Text, lines, controls, menus, dialogs and the
/// windows that are never see-through paint with it.
pub fn palette(cx: &App) -> &'static Palette {
    &current_theme(cx).palette
}

/// A window opacity of Settings in whole percent, as the see-through palettes are kept and Settings shows it.
pub fn opacity_percent(opacity: f32) -> u8 {
    if opacity.is_finite() { (opacity.clamp(Settings::MIN_WINDOW_OPACITY, Settings::OPAQUE) * 100.).round() as u8 } else { 100 }
}

/// Whether the main window and the connection list are see-through, as Settings asks.
pub fn is_see_through(cx: &App) -> bool {
    opacity_percent(Settings::get(cx).window_opacity) < 100
}

/// The palette of the theme and the appearance in use for the regions of the main window and the connection list,
/// with their grounds at the window opacity of Settings. At full opacity it is [`palette`] itself.
///
/// In a see-through window each point has one ground: bands, panes, lists and editors paint theirs with this
/// palette, a view that only holds such regions paints none (see [`holder_ground`]), and nothing inside a region
/// paints the region's ground again, since grounds laid over each other let less through than the rest of the window.
pub fn ground_palette(cx: &App) -> &'static Palette {
    palette_at(current_theme(cx), Settings::get(cx).window_opacity)
}

/// The palette of `theme` with its grounds at `opacity`, rounded to whole percent. Each theme, appearance and percent
/// is built once and kept, so the same one comes back every time.
fn palette_at(theme: &'static ColorTheme, opacity: f32) -> &'static Palette {
    static SEE_THROUGH: LazyLock<Mutex<HashMap<(&'static str, bool, u8), &'static Palette>>> = LazyLock::new(Mutex::default);
    let percent = opacity_percent(opacity);
    if percent >= 100 {
        return &theme.palette;
    }
    let mut palettes = SEE_THROUGH.lock().unwrap_or_else(PoisonError::into_inner);
    palettes.entry((theme.id, theme.dark, percent)).or_insert_with(|| Box::leak(Box::new(theme.palette.see_through(f32::from(percent) / 100.))))
}

/// `tint` laid over `ground` as one color as see-through as the ground, for a region that paints its own ground
/// and a tint over it at once, such as a tab under the pointer.
pub fn tinted(ground: Hsla, tint: Hsla) -> Hsla {
    let (under, over) = (Rgba::from(ground), Rgba::from(tint));
    let channel = |under: f32, over_channel: f32| under * (1. - over.a) + over_channel * over.a;
    Rgba { r: channel(under.r, over.r), g: channel(under.g, over.g), b: channel(under.b, over.b), a: under.a }.into()
}

/// The ground of a view that only holds regions painting their own: `color` in an opaque window, nothing in a
/// see-through one, where it would lie under theirs.
pub fn holder_ground(color: Hsla, cx: &App) -> Hsla {
    if is_see_through(cx) { transparent_black() } else { color }
}

/// How the main window and the connection list let what is behind them show: not at all at full opacity, blurred or
/// plain below it, as Settings asks.
pub fn window_background(cx: &App) -> WindowBackgroundAppearance {
    match (is_see_through(cx), Settings::get(cx).window_blur) {
        (false, _) => WindowBackgroundAppearance::Opaque,
        (true, true) => WindowBackgroundAppearance::Blurred,
        (true, false) => WindowBackgroundAppearance::Transparent,
    }
}

/// Makes `window` as see-through as Settings asks, with no ground of the window's root under Juiz's own, and
/// draws it again.
fn apply_window_background(window: &mut Window, cx: &mut App) {
    window.set_background_appearance(window_background(cx));
    let ground: Option<Fill> = is_see_through(cx).then(|| transparent_black().into());
    if let Some(Some(root)) = window.root::<gpui_kit::base::Root>() {
        root.update(cx, |root, _| root.style().background = ground);
    }
    window.refresh();
}

/// Keeps `window`, the main window or the connection list, as see-through as Settings asks, from now on and
/// whenever the window opacity or the blur changes there.
pub fn follow_window_background<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Subscription {
    let look = |cx: &App| (window_background(cx), opacity_percent(Settings::get(cx).window_opacity));
    let mut applied = look(cx);
    window.defer(cx, apply_window_background);
    cx.observe_global_in::<Settings>(window, move |_, window, cx| {
        let wanted = look(cx);
        if wanted != applied {
            applied = wanted;
            apply_window_background(window, cx);
        }
    })
}

/// The component theme of `theme`, each color of which means what it does in Juiz's own. With `see_through`, the
/// gutter of code editors paints no ground of its own, so the see-through ground of the editor shows there once.
fn component_theme(theme: &ColorTheme, see_through: bool) -> serde_json::Result<ThemeConfig> {
    let colors = &theme.palette;
    let translucent = |value: u32| -> Hsla { rgba(value).into() };
    let (overlay, thumb, thumb_hover) = if theme.dark { (0x00000080, 0xFFFFFF33, 0xFFFFFF55) } else { (0x0000004D, 0x00000033, 0x00000055) };
    let entries = [
        ("background", colors.content),
        ("foreground", colors.label),
        ("border", colors.separator),
        ("muted.background", colors.rail),
        ("muted.foreground", colors.secondary),
        ("accent.background", colors.selection),
        ("accent.foreground", colors.selection_text),
        ("primary.background", colors.accent),
        ("primary.foreground", colors.on_accent),
        ("primary.hover.background", colors.accent_hover),
        ("primary.active.background", colors.accent_active),
        ("secondary.background", colors.button),
        ("secondary.foreground", colors.label),
        ("secondary.hover.background", colors.chip),
        ("secondary.active.background", colors.segment),
        ("input.border", colors.separator),
        ("ring", colors.accent.opacity(0.4)),
        ("caret", colors.label),
        ("selection.background", colors.text_selection),
        ("list.background", colors.content),
        ("list.even.background", colors.content),
        ("list.head.background", colors.header),
        ("list.hover.background", colors.hover),
        ("list.active.background", colors.selection),
        ("list.active.border", colors.selection),
        ("list.highlight.foreground", colors.selection_text),
        ("table.background", colors.content),
        ("table.even.background", colors.table_stripe),
        ("table.head.background", colors.header),
        ("table.head.foreground", colors.secondary),
        ("table.hover.background", colors.hover),
        ("table.active.background", colors.cell_range),
        ("table.active.border", colors.accent),
        ("table.row.border", colors.grid),
        ("popover.background", colors.window),
        ("popover.foreground", colors.label),
        ("title_bar.background", colors.window),
        ("title_bar.border", colors.separator),
        ("tab_bar.background", colors.window),
        ("tab_bar.segmented.background", colors.segment),
        ("tab.background", colors.window),
        ("tab.foreground", colors.secondary),
        ("tab.active.background", colors.content),
        ("tab.active.foreground", colors.label),
        ("sidebar.background", colors.window),
        ("sidebar.foreground", colors.label),
        ("sidebar.border", colors.separator),
        ("sidebar.accent.background", colors.selection),
        ("sidebar.accent.foreground", colors.selection_text),
        ("sidebar.primary.background", colors.accent),
        ("sidebar.primary.foreground", colors.on_accent),
        ("status_bar.background", colors.window),
        ("status_bar.border", colors.separator),
        ("danger.background", colors.error_text),
        ("danger.foreground", colors.on_accent),
        ("warning.background", colors.pending_dot),
        ("warning.foreground", colors.on_accent),
        ("success.background", colors.success),
        ("success.foreground", colors.on_accent),
        ("info.background", colors.accent),
        ("info.foreground", colors.on_accent),
        ("link", colors.link),
        ("link.hover", colors.link),
        ("link.active", colors.link),
        ("window.border", colors.separator),
        ("overlay", translucent(overlay)),
        ("scrollbar.background", translucent(0x00000000)),
        ("scrollbar.thumb.background", translucent(thumb)),
        ("scrollbar.thumb.hover.background", translucent(thumb_hover)),
        ("switch.background", colors.segment),
        ("skeleton.background", colors.chip),
        ("progress.bar.background", colors.accent),
        ("group_box.background", colors.rail),
        ("group_box.foreground", colors.label),
    ];
    let syntax = [
        ("keyword", colors.syntax_keyword, Some(600), false),
        ("string", colors.syntax_string, None, false),
        ("string.escape", colors.syntax_string, None, false),
        ("number", colors.syntax_number, None, false),
        ("boolean", colors.syntax_number, None, false),
        ("constant", colors.syntax_number, None, false),
        ("comment", colors.syntax_comment, None, true),
        ("comment_doc", colors.syntax_comment, None, true),
        ("function", colors.syntax_function, None, false),
        ("type", colors.syntax_type, None, false),
        ("operator", colors.secondary, None, false),
        ("punctuation", colors.secondary, None, false),
        ("variable", colors.label, None, false),
        ("property", colors.label, None, false),
    ];
    let mut highlight = vec![
        ("editor.foreground", colors.label),
        ("editor.background", colors.content),
        ("editor.active_line.background", colors.hover),
        ("editor.line_number", colors.tertiary),
        ("editor.active_line_number", colors.label),
        ("editor.invisible", colors.tertiary.opacity(0.4)),
        ("warning", colors.warning_text),
        ("deleted", colors.error_text),
        ("created", colors.success),
        ("modified", colors.warning_text),
    ];
    if see_through {
        highlight.push(("editor.gutter.background", transparent_black()));
    }
    let color_map = |entries: &[(&str, Hsla)]| -> serde_json::Result<Map<String, Value>> {
        entries.iter().map(|(key, color)| Ok((key.to_string(), serde_json::to_value(color)?))).collect()
    };
    let mut styles = Map::new();
    for (name, color, weight, italic) in syntax {
        let mut style = Map::new();
        style.insert("color".into(), serde_json::to_value(color)?);
        if let Some(weight) = weight {
            style.insert("font_weight".into(), Value::from(weight));
        }
        if italic {
            style.insert("font_style".into(), Value::from("italic"));
        }
        styles.insert(name.into(), Value::Object(style));
    }
    let mut highlight = color_map(&highlight)?;
    highlight.insert("syntax".into(), Value::Object(styles));
    let mut config = Map::new();
    config.insert("name".into(), Value::from(theme.name));
    config.insert("mode".into(), Value::from(if theme.dark { "dark" } else { "light" }));
    config.insert("colors".into(), Value::Object(color_map(&entries)?));
    config.insert("highlight".into(), Value::Object(highlight));
    serde_json::from_value(Value::Object(config))
}

/// The appearance and the light and dark themes chosen in `settings`, and whether windows are see-through.
fn chosen_look(settings: &Settings) -> (Appearance, String, String, bool) {
    (settings.appearance, settings.light_theme.clone(), settings.dark_theme.clone(), opacity_percent(settings.window_opacity) < 100)
}

/// The family GPUI draws `.SystemUIFont` with on macOS.
const MAC_SYSTEM_FONT: &str = ".AppleSystemUIFont";

/// Initializes the component library. On macOS the library's theme names the code font from the start, and the
/// family GPUI draws `.SystemUIFont` with while the library sets the theme up (see [`without_font_listing`]), so the
/// library does not list every installed font there, which takes tens of milliseconds. Elsewhere this is
/// `gpui_kit::init`.
pub fn init_components(cx: &mut App) {
    if cfg!(target_os = "macos") && !cx.has_global::<Theme>() {
        let mut theme = Theme::default();
        theme.mono_font_family = CODE_FONT.into();
        cx.set_global(theme);
    }
    without_font_listing(cx, gpui_kit::init);
}

/// Runs `change`, which may switch the component theme, with the theme's UI font named [`MAC_SYSTEM_FONT`] on macOS,
/// then names `.SystemUIFont` again and hands the theme to the library's base layer once more.
///
/// On every switch the library makes sure `.SystemUIFont` stands for an installed family, and the first check lists
/// every installed font. On macOS GPUI draws `.SystemUIFont` with `.AppleSystemUIFont`, so the check finds nothing to
/// change, and naming that family during the switch skips it. Afterwards the theme is as it would be after the check.
fn without_font_listing<R>(cx: &mut App, change: impl FnOnce(&mut App) -> R) -> R {
    if !cfg!(target_os = "macos") {
        return change(cx);
    }
    let family = std::mem::replace(&mut Theme::global_mut(cx).font_family, MAC_SYSTEM_FONT.into());
    let result = change(cx);
    Theme::global_mut(cx).font_family = family;
    Theme::sync_base(cx);
    result
}

/// Registers the bundled fonts, applies the appearance and the themes chosen in Settings, and applies them again
/// whenever they are changed there.
pub fn install(cx: &mut App) {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Bold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Italic.ttf")),
    ];
    let _ = cx.text_system().add_fonts(fonts);
    crate::trace::mark("themes: fonts registered");
    let theme = Theme::global_mut(cx);
    theme.mono_font_family = CODE_FONT.into();
    theme.mono_font_size = px(13.);
    theme.font_size = px(14.);
    theme.radius = px(5.);
    theme.radius_lg = px(8.);
    apply_appearance(None, cx);
    let mut applied = chosen_look(Settings::get(cx));
    cx.observe_global::<Settings>(move |cx| {
        let look = chosen_look(Settings::get(cx));
        if look != applied {
            applied = look;
            apply_appearance(None, cx);
        }
    })
    .detach();
}

/// Uses the light and dark themes chosen in Settings, in the appearance chosen there, or the system's when it
/// follows the system.
pub fn apply_appearance(window: Option<&mut Window>, cx: &mut App) {
    let settings = Settings::get(cx);
    let appearance = settings.appearance;
    let see_through = opacity_percent(settings.window_opacity) < 100;
    let light = component_theme(color_theme(&settings.light_theme, false), see_through);
    let dark = component_theme(color_theme(&settings.dark_theme, true), see_through);
    match (light, dark) {
        (Ok(light), Ok(dark)) => {
            let theme = Theme::global_mut(cx);
            theme.light_theme = Rc::new(light);
            theme.dark_theme = Rc::new(dark);
        }
        (Err(error), _) | (_, Err(error)) => eprintln!("Could not build the component theme: {error}"),
    }
    without_font_listing(cx, |cx| match appearance {
        Appearance::System => Theme::sync_system_appearance(window, cx),
        Appearance::Light => Theme::change(ThemeMode::Light, window, cx),
        Appearance::Dark => Theme::change(ThemeMode::Dark, window, cx),
    });
    cx.refresh_windows();
}

/// Checks of the grounds a see-through window paints, for tests that draw views in a window.
#[cfg(all(test, feature = "snapshot"))]
pub(crate) mod ground_checks {
    use gpui_kit::{Bounds, Hsla, Quad, ScaledPixels, Window};

    /// How far apart, in device pixels, the points checked lie.
    const STEP: usize = 2;

    /// What is wrong with the grounds of a window's last frame, at points a few pixels apart.
    #[derive(Debug, Default)]
    pub(crate) struct GroundFaults {
        /// Points with two grounds or more over each other, with their colors.
        pub(crate) doubled: Vec<(f32, f32, Vec<Hsla>)>,
        /// Points with neither a ground nor anything opaque.
        pub(crate) bare: Vec<(f32, f32)>,
        /// Points where a ground lies over an opaque fill, which hides what is behind the window.
        pub(crate) backed: Vec<(f32, f32, Hsla)>,
        /// How many grounds the frame has.
        pub(crate) grounds: usize,
    }

    impl GroundFaults {
        pub(crate) fn is_empty(&self) -> bool {
            self.doubled.is_empty() && self.bare.is_empty() && self.backed.is_empty()
        }

        /// The first few faults, for a failed assertion.
        pub(crate) fn summary(&self) -> String {
            format!(
                "{} grounds; doubled at {} points {:?}; bare at {} points {:?}; over an opaque fill at {} points {:?}",
                self.grounds,
                self.doubled.len(),
                self.doubled.iter().take(3).collect::<Vec<_>>(),
                self.bare.len(),
                self.bare.iter().take(3).collect::<Vec<_>>(),
                self.backed.len(),
                self.backed.iter().take(3).collect::<Vec<_>>(),
            )
        }
    }

    fn contains(bounds: &Bounds<ScaledPixels>, x: f32, y: f32) -> bool {
        let (left, top) = (bounds.origin.x.0, bounds.origin.y.0);
        x >= left && x < left + bounds.size.width.0 && y >= top && y < top + bounds.size.height.0
    }

    /// Whether the point lies in the border of `quad` rather than inside it.
    fn in_border(quad: &Quad, x: f32, y: f32) -> bool {
        let (bounds, widths) = (&quad.bounds, &quad.border_widths);
        let left = bounds.origin.x.0 + widths.left.0;
        let top = bounds.origin.y.0 + widths.top.0;
        let right = bounds.origin.x.0 + bounds.size.width.0 - widths.right.0;
        let bottom = bounds.origin.y.0 + bounds.size.height.0 - widths.bottom.0;
        !(x >= left && x < right && y >= top && y < bottom)
    }

    /// The faults of the grounds in `window`'s last frame. Grounds are fills whose alpha is `opacity`. The frame's
    /// quads are in the order they are drawn in.
    pub(crate) fn faults(window: &Window, opacity: f32) -> GroundFaults {
        let quads: Vec<(usize, Quad, Bounds<ScaledPixels>)> = window
            .painted_quads()
            .into_iter()
            .enumerate()
            .filter_map(|(drawn, quad)| {
                let visible = quad.bounds.intersect(&quad.content_mask.bounds);
                (visible.size.width.0 > 0. && visible.size.height.0 > 0.).then_some((drawn, quad, visible))
            })
            .collect();
        let fill = |quad: &Quad| quad.background.as_solid().filter(|color| color.a > 0.);
        let is_ground = |quad: &Quad| fill(quad).is_some_and(|color| (color.a - opacity).abs() < 1e-3);
        let is_opaque_fill = |quad: &Quad| fill(quad).is_some_and(|color| color.a > 0.999);
        let scale = window.scale_factor();
        let size = window.viewport_size();
        let (width, height) = ((f32::from(size.width) * scale) as usize, (f32::from(size.height) * scale) as usize);
        let mut faults = GroundFaults { grounds: quads.iter().filter(|(_, quad, _)| is_ground(quad)).count(), ..GroundFaults::default() };
        for y in (0..height).step_by(STEP) {
            for x in (0..width).step_by(STEP) {
                let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
                let covering: Vec<(usize, &Quad)> = quads.iter().filter(|(_, _, visible)| contains(visible, x, y)).map(|(drawn, quad, _)| (*drawn, quad)).collect();
                let grounds: Vec<(usize, &Quad)> = covering.iter().copied().filter(|(_, quad)| is_ground(quad)).collect();
                let opaque = covering.iter().any(|(_, quad)| is_opaque_fill(quad) || (quad.border_color.a > 0.999 && in_border(quad, x, y)));
                if grounds.len() > 1 {
                    faults.doubled.push((x, y, grounds.iter().filter_map(|(_, quad)| fill(quad)).collect()));
                }
                if grounds.is_empty() && !opaque {
                    faults.bare.push((x, y));
                }
                if let Some((ground, _)) = grounds.first()
                    && let Some((_, under)) = covering.iter().find(|(drawn, quad)| is_opaque_fill(quad) && drawn < ground)
                {
                    faults.backed.push((x, y, fill(under).unwrap_or_default()));
                }
            }
        }
        faults
    }
}

#[cfg(all(test, feature = "snapshot"))]
mod component_setup_tests {
    use gpui_kit::component::theme::Theme;
    use gpui_kit::{App, TestAppContext};

    use crate::settings::{Appearance, Settings};

    /// The component theme, and the UI and code fonts of the library's base layer, after setting the library up with
    /// `init` and installing Juiz's themes in `appearance`.
    fn themed(init: fn(&mut App), appearance: Appearance) -> (String, String, String) {
        let cx = TestAppContext::single();
        cx.update(|cx| {
            init(cx);
            cx.set_global(Settings { appearance, ..Settings::default() });
            super::install(cx);
            let typography = &cx.global::<gpui_kit::base::Theme>().tokens.typography;
            (serde_json::to_string(Theme::global(cx)).expect("the theme serializes"), typography.sans.to_string(), typography.mono.to_string())
        })
    }

    #[test]
    fn setting_the_components_up_without_listing_fonts_leaves_the_theme_as_the_library_sets_it_up() {
        for appearance in Appearance::ALL {
            let ours = themed(super::init_components, appearance);
            assert_eq!(ours, themed(gpui_kit::init, appearance), "{appearance:?}");
            assert_eq!((ours.1.as_str(), ours.2.as_str()), (".SystemUIFont", super::CODE_FONT), "{appearance:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use gpui_kit::{Hsla, Rgba};

    use super::{DEFAULT_THEME, THEMES, all_themes, color_theme, component_theme, palette_at, themes};

    /// Builds every theme and the component themes of the pair in use by default, as launch does, and prints how long
    /// that takes (shown with `--nocapture`).
    #[test]
    fn builds_the_themes_and_the_component_themes_in_use() {
        let milliseconds = |started: Instant| started.elapsed().as_secs_f64() * 1_000.;
        let started = Instant::now();
        let built = all_themes();
        let palettes = milliseconds(started);
        let started = Instant::now();
        let light = component_theme(&built[0], false).expect("the light component theme");
        let dark = component_theme(&built[1], false).expect("the dark component theme");
        let components = milliseconds(started);
        eprintln!("juiz-timing  {} themes: {palettes:.3} ms; component themes of {} and {}: {components:.3} ms", built.len(), light.name, dark.name);
        assert_eq!((light.name.as_ref(), dark.name.as_ref()), ("Juiz Light", "Juiz Dark"));
    }

    /// The largest difference between the red, green and blue of `a` and `b`, from 0 to 255.
    fn difference(a: Hsla, b: Hsla) -> f32 {
        let (a, b) = (Rgba::from(a), Rgba::from(b));
        [(a.r - b.r), (a.g - b.g), (a.b - b.b)].into_iter().map(|channel| channel.abs() * 255.).fold(0., f32::max)
    }

    #[test]
    fn each_appearance_lists_juiz_first_and_no_identifier_twice() {
        for dark in [false, true] {
            let ids: Vec<&str> = themes(dark).map(|theme| theme.id).collect();
            assert_eq!(ids.first(), Some(&DEFAULT_THEME));
            let mut unique = ids.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), ids.len());
        }
        let mut names: Vec<&str> = THEMES.iter().map(|theme| theme.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), THEMES.len());
    }

    #[test]
    fn unknown_themes_and_themes_of_the_other_appearance_give_juiz() {
        assert_eq!(color_theme("no-such-theme", false).name, "Juiz Light");
        assert_eq!(color_theme("", true).name, "Juiz Dark");
        assert_eq!(color_theme("solarized-osaka", false).name, "Juiz Light");
        assert_eq!(color_theme("solarized-osaka", true).name, "Solarized Osaka");
        assert_eq!(color_theme("ayu", false).name, "Ayu Light");
        assert_eq!(color_theme("ayu", true).name, "Ayu Dark");
        assert_eq!(color_theme("ayu-mirage", true).name, "Ayu Mirage");
    }

    #[test]
    fn every_theme_gives_a_component_theme_with_all_its_colors() {
        for theme in THEMES.iter() {
            let config = component_theme(theme, false).unwrap_or_else(|error| panic!("{}: {error}", theme.name));
            assert_eq!(config.name.as_ref(), theme.name);
            assert_eq!(config.mode.is_dark(), theme.dark, "{}", theme.name);
            let colors = serde_json::to_value(&config.colors).unwrap();
            let named = colors.as_object().unwrap().values().filter(|value| !value.is_null()).count();
            assert_eq!(named, 74, "{}", theme.name);
            let highlight = config.highlight.unwrap_or_else(|| panic!("{} has no highlight theme", theme.name));
            assert!(highlight.editor_background.is_some() && highlight.editor_foreground.is_some(), "{}", theme.name);
            for capture in ["keyword", "string", "number", "comment", "function", "type"] {
                assert!(highlight.syntax.style(capture).and_then(|style| style.color).is_some(), "{} {capture}", theme.name);
            }
        }
    }

    #[test]
    fn code_editor_gutters_paint_no_ground_only_in_see_through_windows() {
        for theme in THEMES.iter() {
            let gutter = |see_through| component_theme(theme, see_through).ok().and_then(|config| config.highlight).and_then(|highlight| highlight.editor_gutter_background);
            assert_eq!(gutter(false), None, "{}", theme.name);
            assert!(gutter(true).is_some_and(|color| color.a == 0.), "{}", theme.name);
        }
    }

    #[test]
    fn full_opacity_gives_the_theme_palette_itself() {
        for theme in THEMES.iter() {
            assert!(std::ptr::eq(palette_at(theme, 1.), &theme.palette), "{}", theme.name);
            assert!(std::ptr::eq(palette_at(theme, 0.999), &theme.palette), "{}", theme.name);
            assert_eq!(theme.palette.see_through(1.), theme.palette, "{}", theme.name);
        }
    }

    #[test]
    fn each_theme_and_percent_gives_one_kept_palette() {
        let light = color_theme(DEFAULT_THEME, false);
        let dark = color_theme(DEFAULT_THEME, true);
        let first = palette_at(light, 0.8);
        assert!(std::ptr::eq(first, palette_at(light, 0.8)));
        assert!(std::ptr::eq(first, palette_at(light, 0.8004)));
        assert!(!std::ptr::eq(first, palette_at(light, 0.7)));
        assert!(!std::ptr::eq(first, palette_at(dark, 0.8)));
        assert!(!std::ptr::eq(palette_at(color_theme("ayu", true), 0.8), palette_at(color_theme("ayu-mirage", true), 0.8)));
        assert!(std::ptr::eq(palette_at(light, 0.2), palette_at(light, 0.5)));
    }

    #[test]
    fn see_through_palettes_lower_only_the_grounds() {
        for theme in THEMES.iter() {
            let original = &theme.palette;
            let see_through = palette_at(theme, 0.8);
            for (ground, opaque) in [
                (see_through.window, original.window),
                (see_through.rail, original.rail),
                (see_through.header, original.header),
                (see_through.content, original.content),
                (see_through.button, original.button),
                (see_through.chip, original.chip),
                (see_through.segment, original.segment),
                (see_through.hover, original.hover),
            ] {
                assert_eq!((ground.h, ground.s, ground.l), (opaque.h, opaque.s, opaque.l), "{}", theme.name);
                assert!((ground.a - opaque.a * 0.8).abs() < 1e-6, "{}", theme.name);
            }
            let unchanged = [
                (see_through.label, original.label),
                (see_through.separator, original.separator),
                (see_through.grid, original.grid),
                (see_through.selection, original.selection),
                (see_through.change_modified, original.change_modified),
                (see_through.production_band, original.production_band),
                (see_through.menu, original.menu),
                (see_through.accent, original.accent),
            ];
            for (color, opaque) in unchanged {
                assert_eq!(color, opaque, "{}", theme.name);
            }
        }
    }

    #[test]
    fn changed_rows_and_production_stand_apart_from_the_content() {
        for theme in THEMES.iter() {
            let colors = &theme.palette;
            let grounds = [colors.content, colors.change_modified, colors.change_added, colors.change_deleted];
            for (index, first) in grounds.iter().enumerate() {
                for second in &grounds[index + 1..] {
                    assert!(difference(*first, *second) >= 8., "{}", theme.name);
                }
            }
            assert!(difference(colors.production_band, colors.content) >= 40., "{}", theme.name);
            assert!(difference(colors.production_background, colors.content) >= 8., "{}", theme.name);
        }
    }
}
