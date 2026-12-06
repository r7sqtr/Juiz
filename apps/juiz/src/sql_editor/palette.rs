//! The syntax colors of the SQL editor for the theme in use.
//!
//! The editor component paints with the highlight theme of the global component theme, so the theme's syntax colors
//! are applied there, and again whenever the theme changes.

use std::sync::Arc;

use gpui_kit::component::highlighter::{LanguageRegistry, StatusColors, SyntaxColors};
use gpui_kit::component::theme::Theme;
use gpui_kit::{App, Global, Hsla};
use serde_json::{Map, Value};

use crate::theme::{Palette, palette};

/// How one kind of token is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TokenStyle {
    pub color: Option<Hsla>,
    /// A CSS font weight such as 600 or 700, or `None` for the regular weight.
    pub weight: Option<u16>,
    pub italic: bool,
}

impl TokenStyle {
    fn plain(color: Hsla) -> Self {
        Self { color: Some(color), weight: None, italic: false }
    }

    fn weighted(color: Hsla, weight: u16) -> Self {
        Self { color: Some(color), weight: Some(weight), italic: false }
    }

    fn italic(color: Hsla) -> Self {
        Self { color: Some(color), weight: None, italic: true }
    }
}

/// The token kinds a palette colors, after the Swift editor's themes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SyntaxRoles {
    pub keyword: TokenStyle,
    /// Function calls.
    pub command: TokenStyle,
    pub type_name: TokenStyle,
    pub attribute: TokenStyle,
    /// Column and other names.
    pub variable: TokenStyle,
    /// Booleans and constants.
    pub value: TokenStyle,
    pub number: TokenStyle,
    pub string: TokenStyle,
    pub comment: TokenStyle,
    /// Operators and punctuation.
    pub punctuation: TokenStyle,
}

/// The weight the Swift editor's bold trait gives IBM Plex Mono.
const BOLD: u16 = 700;

/// Capture names of the SQL grammar's highlight query, renamed to the names whose colors the Swift editor gave
/// those tokens. The component falls back from a dotted name to its first part, so the captures the Swift editor
/// leaves in the text color get a name the theme has no color for.
const SWIFT_CAPTURES: &[(&str, &str)] = &[
    ("conditional", "keyword"),
    ("parameter", "variable"),
    ("keyword.operator", "plain"),
    ("type.builtin", "plain"),
    ("type.qualifier", "plain"),
];

/// The token styles of the theme whose colors are `colors`.
pub fn roles(colors: &Palette) -> SyntaxRoles {
    let keyword = TokenStyle::weighted(colors.syntax_keyword, BOLD);
    SyntaxRoles {
        keyword,
        command: TokenStyle::plain(colors.syntax_function),
        type_name: TokenStyle::plain(colors.syntax_type),
        attribute: TokenStyle::default(),
        variable: TokenStyle::plain(colors.label),
        value: keyword,
        number: TokenStyle::plain(colors.syntax_number),
        string: TokenStyle::plain(colors.syntax_string),
        comment: TokenStyle::italic(colors.syntax_comment),
        punctuation: TokenStyle::default(),
    }
}

/// The component's syntax colors for `roles`, keyed by the capture names the SQL grammar uses.
pub fn syntax_colors(roles: &SyntaxRoles) -> Option<SyntaxColors> {
    let entries = [
        ("keyword", roles.keyword),
        ("function", roles.command),
        ("type", roles.type_name),
        ("type.builtin", roles.type_name),
        ("attribute", roles.attribute),
        ("variable", roles.variable),
        ("property", roles.variable),
        ("boolean", roles.value),
        ("constant", roles.value),
        ("number", roles.number),
        ("string", roles.string),
        ("string.escape", roles.string),
        ("comment", roles.comment),
        ("comment.doc", roles.comment),
        ("operator", roles.punctuation),
        ("punctuation", roles.punctuation),
    ];
    let mut syntax = Map::new();
    for (name, style) in entries {
        if let Some(value) = style_value(style) {
            syntax.insert(name.to_string(), value);
        }
    }
    serde_json::from_value(Value::Object(syntax)).ok()
}

fn style_value(style: TokenStyle) -> Option<Value> {
    let mut value = Map::new();
    if let Some(color) = style.color {
        value.insert("color".into(), serde_json::to_value(color).ok()?);
    }
    if let Some(weight) = style.weight {
        value.insert("font_weight".into(), Value::from(weight));
    }
    if style.italic {
        value.insert("font_style".into(), Value::from("italic"));
    }
    (!value.is_empty()).then_some(Value::Object(value))
}

/// `status` with its error and warning colors, which the editor underlines problems with, replaced.
fn with_problem_colors(status: &StatusColors, error: Hsla, warning: Hsla) -> Option<StatusColors> {
    let Value::Object(mut fields) = serde_json::to_value(status).ok()? else {
        return None;
    };
    fields.insert("error".into(), serde_json::to_value(error).ok()?);
    fields.insert("warning".into(), serde_json::to_value(warning).ok()?);
    serde_json::from_value(Value::Object(fields)).ok()
}

/// Puts the syntax colors and the current line's ground of the theme in use, and the colors it underlines errors and
/// warnings with, into the global highlight theme, unless they are there already.
pub fn sync(cx: &mut App) {
    let colors = palette(cx);
    let Some(syntax) = syntax_colors(&roles(colors)) else {
        return;
    };
    let line = Some(colors.header);
    let current = Theme::global(cx).highlight_theme.clone();
    let Some(status) = with_problem_colors(&current.style.status, colors.problem_error, colors.problem_warning) else {
        return;
    };
    if current.style.syntax == syntax && current.style.status == status && current.style.editor_active_line == line {
        return;
    }
    let mut highlight = (*current).clone();
    highlight.style.syntax = syntax;
    highlight.style.status = status;
    highlight.style.editor_active_line = line;
    Theme::global_mut(cx).highlight_theme = Arc::new(highlight);
}

/// `query` with the captures of [`SWIFT_CAPTURES`] renamed.
fn with_swift_captures(query: &str) -> String {
    let mut renamed = String::with_capacity(query.len());
    let mut rest = query;
    while let Some(at) = rest.find('@') {
        renamed.push_str(&rest[..=at]);
        rest = &rest[at + 1..];
        let length = rest.find(|character: char| !(character.is_alphanumeric() || matches!(character, '.' | '_' | '-'))).unwrap_or(rest.len());
        let name = &rest[..length];
        let swift = SWIFT_CAPTURES.iter().find(|(from, _)| *from == name).map_or(name, |(_, to)| to);
        renamed.push_str(swift);
        rest = &rest[length..];
    }
    renamed.push_str(rest);
    renamed
}

/// Registers the SQL grammar again with the captures renamed as in [`SWIFT_CAPTURES`].
fn register_swift_captures() {
    let registry = LanguageRegistry::singleton();
    let Some(mut config) = registry.language("sql") else {
        return;
    };
    config.highlights = with_swift_captures(&config.highlights).into();
    registry.register("sql", &config);
}

struct PaletteSync;

impl Global for PaletteSync {}

/// Applies the theme's syntax colors now and after every change of the theme. Does nothing after the first call.
pub fn install(cx: &mut App) {
    if cx.has_global::<PaletteSync>() {
        return;
    }
    cx.set_global(PaletteSync);
    register_swift_captures();
    crate::trace::mark("sql editor: grammar registered");
    cx.observe_global::<Theme>(sync).detach();
    sync(cx);
}

#[cfg(test)]
mod tests {
    use gpui_kit::{FontStyle, FontWeight, Hsla, Rgba, rgb};

    use super::{SyntaxRoles, TokenStyle, roles, syntax_colors, with_swift_captures};
    use crate::theme::color_theme;

    fn hex(color: Hsla) -> u32 {
        let rgba = Rgba::from(color);
        let channel = |value: f32| (value * 255.).round() as u32;
        (channel(rgba.r) << 16) | (channel(rgba.g) << 8) | channel(rgba.b)
    }

    #[test]
    fn roles_become_component_syntax_colors() {
        let roles = SyntaxRoles {
            keyword: TokenStyle { color: Some(rgb(0x1A7A48).into()), weight: Some(600), italic: false },
            comment: TokenStyle { color: Some(rgb(0x6E6E73).into()), weight: None, italic: true },
            command: TokenStyle { color: Some(rgb(0x123456).into()), weight: None, italic: false },
            ..SyntaxRoles::default()
        };
        let syntax = syntax_colors(&roles).expect("the roles must deserialize");

        let keyword = syntax.style("keyword").expect("keyword style");
        assert_eq!(keyword.color.map(hex), Some(0x1A7A48));
        assert_eq!(keyword.font_weight, Some(FontWeight::SEMIBOLD));
        assert_eq!(syntax.style("keyword.operator").and_then(|style| style.color).map(hex), Some(0x1A7A48));

        let comment = syntax.style("comment.doc").expect("comment style");
        assert_eq!(comment.color.map(hex), Some(0x6E6E73));
        assert_eq!(comment.font_style, Some(FontStyle::Italic));

        assert_eq!(syntax.style("function").and_then(|style| style.color).map(hex), Some(0x123456));
        assert!(syntax.style("operator").is_none());
    }

    #[test]
    fn roles_take_the_syntax_colors_of_the_theme() {
        let one_dark = roles(&color_theme("one", true).palette);
        assert_eq!(one_dark.keyword.color.map(hex), Some(0xC678DD));
        assert_eq!(one_dark.keyword.weight, Some(700));
        assert_eq!(one_dark.string.color.map(hex), Some(0x98C379));
        assert_eq!(one_dark.number.color.map(hex), Some(0xD19A66));
        assert_eq!(one_dark.type_name.color.map(hex), Some(0xE5C07B));
        assert_eq!(one_dark.command.color.map(hex), Some(0x61AFEF));
        assert!(one_dark.comment.italic);
        let juiz = roles(&color_theme("juiz", false).palette);
        assert_eq!(juiz.keyword.color.map(hex), Some(0x1A7A48));
        assert_eq!(juiz.type_name.color.map(hex), Some(0x1F6FB2));
        assert_eq!(juiz.command.color.map(hex), juiz.variable.color.map(hex));
    }

    #[test]
    fn captures_take_the_names_the_swift_editor_colored_them_by() {
        let query = "[(keyword_and)] @keyword.operator\n[(keyword_case)] @conditional\n(keyword_select) @keyword\n(parameter) @parameter\n((literal) @number (#match? @number \"^[0-9]+$\"))\n[(keyword_int)] @type.builtin\n(object_reference name: (identifier) @type)";
        assert_eq!(
            with_swift_captures(query),
            "[(keyword_and)] @plain\n[(keyword_case)] @keyword\n(keyword_select) @keyword\n(parameter) @variable\n((literal) @number (#match? @number \"^[0-9]+$\"))\n[(keyword_int)] @plain\n(object_reference name: (identifier) @type)"
        );
    }
}
