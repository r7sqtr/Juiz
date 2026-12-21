use std::fmt::{Display, Write as _};

use juiz_core::TlsMode;
use juiz_store::{ConnectionDraft, ConnectionProfile, ConnectionTag, SafeMode, TagColor, TunnelKind};
use chrono::TimeZone;
use gpui_kit::component::button::*;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::theme::{holder_ground, is_dark, palette, tag_tone};

/// The size of ordinary text in the connection list and form.
pub const TEXT: Pixels = px(13.);
/// The size of secondary text; nothing in these windows is smaller.
pub const SMALL_TEXT: Pixels = px(12.);
/// The height of the compact push buttons, pop-up buttons and fields in sheets and lists.
pub const CONTROL_HEIGHT: Pixels = px(22.);
/// The height of the text fields in the connection form and the list's search field.
pub const FIELD_HEIGHT: Pixels = px(26.);

fn light_or_dark(cx: &App, light: u32, dark: u32) -> Hsla {
    rgb(if is_dark(cx) { dark } else { light }).into()
}

/// The ground of a segmented control.
pub fn segment_background(cx: &App) -> Hsla {
    light_or_dark(cx, 0xEEF0F5, 0x232733)
}

/// The ground of a segmented control's chosen segment.
pub fn segment_selected(cx: &App) -> Hsla {
    light_or_dark(cx, 0xFFFFFF, 0x3A3F4B)
}

/// The ground of a group of labelled rows in a sheet.
pub fn group_background(cx: &App) -> Hsla {
    light_or_dark(cx, 0xF6F7FA, 0x1D2027)
}

/// The ground of a selected list row as macOS draws it: the selection color while the list has focus in the
/// active window (`emphasized`), gray otherwise.
pub fn row_selection(emphasized: bool, cx: &App) -> Hsla {
    if emphasized { light_or_dark(cx, 0x0063E1, 0x0059D1) } else { light_or_dark(cx, 0xDCDCDC, 0x464646) }
}

/// The width of one line of text in the window's font at `size` and `weight`.
pub fn text_width(text: &str, size: Pixels, weight: FontWeight, window: &Window) -> Pixels {
    if text.is_empty() {
        return px(0.);
    }
    let style = window.text_style();
    let mut font = style.font();
    font.weight = weight;
    let run = TextRun { len: text.len(), font, color: style.color, background_color: None, underline: None, strikethrough: None };
    window.text_system().shape_line(SharedString::from(text.to_string()), size, &[run], None).width()
}

/// A moment, `seconds` since 1970, written with the strftime `pattern` as the clock in `zone` reads.
/// `None` when the moment is out of range or the pattern is not valid.
pub fn time_text<Tz: TimeZone>(seconds: i64, pattern: &str, zone: &Tz) -> Option<String>
where
    Tz::Offset: Display,
{
    let moment = zone.timestamp_opt(seconds, 0).single()?;
    let mut text = String::new();
    write!(text, "{}", moment.format(pattern)).ok()?;
    Some(text)
}

/// A compact push button: 22pt tall with 12pt text.
pub fn push_button(id: impl Into<ElementId>) -> Button {
    Button::new(id).outline().small().h(CONTROL_HEIGHT).px(px(12.)).rounded(px(5.))
}

/// The compact default button of a sheet or form, filled with the accent color.
pub fn default_button(id: impl Into<ElementId>) -> Button {
    Button::new(id).primary().small().h(CONTROL_HEIGHT).px(px(12.)).rounded(px(5.))
}

/// A compact button for a destructive action.
pub fn danger_button(id: impl Into<ElementId>) -> Button {
    Button::new(id).danger().small().h(CONTROL_HEIGHT).px(px(12.)).rounded(px(5.))
}

/// A compact pop-up button: the current choice with a caret, opening a menu.
pub fn popup_button(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Button {
    Button::new(id).outline().small().h(CONTROL_HEIGHT).pl(px(8.)).pr(px(6.)).rounded(px(5.)).justify_between().label(title).dropdown_caret(true)
}

/// A small borderless icon button, 26 by 22pt.
pub fn icon_button(id: impl Into<ElementId>, icon: impl Into<Icon>) -> Button {
    Button::new(id).ghost().small().w(px(26.)).h(CONTROL_HEIGHT).rounded(px(5.)).icon(icon.into().size(px(15.)))
}

/// A text field of the connection form: 26pt tall with 13pt text.
pub fn form_field(state: &Entity<InputState>, cx: &App) -> Input {
    Styled::h(Input::new(state).small().bg(crate::theme::palette(cx).content), FIELD_HEIGHT).px(px(8.)).text_size(TEXT).rounded(px(5.))
}

/// A compact text field of a sheet: 22pt tall with 12pt text.
pub fn sheet_field(state: &Entity<InputState>, cx: &App) -> Input {
    Styled::h(Input::new(state).small().bg(crate::theme::palette(cx).content), CONTROL_HEIGHT).px(px(7.)).text_size(SMALL_TEXT).rounded(px(4.))
}

/// A segmented control: one choice of a few, on a gray ground with the chosen segment raised.
/// `on_click` receives the index of the clicked segment. With `full`, the segments share the whole width.
pub fn segmented(
    id: &'static str,
    titles: Vec<SharedString>,
    selected: usize,
    height: Pixels,
    full: bool,
    disabled: bool,
    on_click: impl Fn(&usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> ButtonGroup {
    let colors = palette(cx);
    let raised = segment_selected(cx);
    let buttons = titles.into_iter().enumerate().map(|(index, title)| {
        let is_selected = index == selected;
        Button::new((id, index))
            .ghost()
            .small()
            .h(height)
            .px(px(11.))
            .rounded(px(4.))
            .text_color(colors.label)
            .label(title)
            .selected(is_selected)
            .disabled(disabled)
            .when(full, |button| button.flex_1())
            .when(is_selected, |button| {
                button.bg(raised).font_weight(FontWeight::MEDIUM).shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., 0.2),
                    offset: point(px(0.), px(0.5)),
                    blur_radius: px(1.),
                    spread_radius: px(0.),
                    inset: false,
                }])
            })
            .when(!is_selected, |button| button.bg(transparent_black()))
    });
    ButtonGroup::new(id)
        .p(px(2.))
        .gap(px(1.))
        .rounded(px(6.))
        .bg(segment_background(cx))
        .when(full, |group| group.w_full())
        .when(!full, |group| group.flex_none())
        .children(buttons)
        .on_click(move |clicked: &Vec<usize>, window, cx| {
            if let Some(index) = clicked.first() {
                on_click(index, window, cx);
            }
        })
}

/// A box of labelled rows in a sheet, on a light gray ground.
pub fn group_box(cx: &App) -> Div {
    div().flex().flex_col().gap(px(10.)).px(px(14.)).py(px(12.)).rounded(px(6.)).border_1().border_color(palette(cx).separator).bg(group_background(cx))
}

/// One row of a sheet's group: the label right-aligned in a column of `label_width`, then the control.
pub fn labeled_row(label: impl Into<SharedString>, label_width: Pixels, control: impl IntoElement) -> Div {
    let label: SharedString = label.into();
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .min_h(CONTROL_HEIGHT)
        .child(div().w(label_width).flex_none().text_right().text_size(SMALL_TEXT).child(label))
        .child(div().flex().items_center().flex_1().min_w_0().child(control))
}

/// Explanatory text under a control, in the secondary color.
pub fn help_text(text: impl Into<SharedString>, cx: &App) -> Div {
    let text: SharedString = text.into();
    div().text_size(SMALL_TEXT).line_height(px(15.)).text_color(palette(cx).secondary).child(text)
}

/// The name of a tag color, for tooltips.
pub fn tag_color_title(color: TagColor) -> SharedString {
    tr(match color {
        TagColor::Red => "Red",
        TagColor::Orange => "Orange",
        TagColor::Yellow => "Yellow",
        TagColor::Green => "Green",
        TagColor::Blue => "Blue",
        TagColor::Purple => "Purple",
        TagColor::Gray => "Gray",
    })
}

/// The short name of a safe mode.
pub fn safe_mode_title(mode: SafeMode) -> SharedString {
    tr(match mode {
        SafeMode::Off => "Off",
        SafeMode::ConfirmWrites => "Confirm writes",
        SafeMode::ReadOnly => "Read-only",
    })
}

/// What a safe mode does, in a sentence.
pub fn safe_mode_explanation(mode: SafeMode) -> SharedString {
    tr(match mode {
        SafeMode::Off => "Writes run without asking.",
        SafeMode::ConfirmWrites => "Shows the SQL and asks before anything is written. Production connections also ask for the database name.",
        SafeMode::ReadOnly => "Every write is turned off, and the server session is read-only.",
    })
}

/// The name of a TLS mode, as the form's menu shows it.
pub fn tls_title(mode: TlsMode) -> SharedString {
    tr(match mode {
        TlsMode::Disabled => "Off",
        TlsMode::Required => "Encrypt only (server not verified)",
        TlsMode::VerifyFull => "Encrypt and verify the server",
    })
}

/// The TLS mode of a saved connection, saying so when its traffic is readable on the network.
pub fn tls_summary(profile: &ConnectionProfile) -> SharedString {
    if profile.is_exposed() { tr("Off: traffic and password are not encrypted") } else { tls_title(profile.tls_mode) }
}

/// What a TLS mode leaves open on a direct connection to another computer, or `None` when it verifies the server.
pub fn tls_caution(draft: &ConnectionDraft) -> Option<SharedString> {
    if draft.is_exposed() {
        return Some(tr("Not encrypted: the password and the data can be read on the network. Choose “Encrypt and verify the server”."));
    }
    (draft.tls_mode() == TlsMode::Required && draft.tunnel == TunnelKind::None)
        .then(|| tr("Encrypted, but another server could pose as this one and, on MySQL, receive the password. Choose “Encrypt and verify the server” when its certificate can be checked."))
}

/// "Direct", "SSH bastion", "SSH (2 hops) bastion → jump-db" or "AWS SSM i-0123".
pub fn route(profile: &ConnectionProfile) -> String {
    if let Some(ssh) = &profile.ssh {
        let hosts: Vec<&str> = ssh.jump_hosts.iter().chain([ssh]).map(|hop| hop.host.as_str()).collect();
        if hosts.len() > 1 {
            return trf("SSH (%lld hops) %@", &[&hosts.len(), &hosts.join(" → ")]).to_string();
        }
        return format!("SSH {}", ssh.host);
    }
    if let Some(ssm) = &profile.ssm {
        return format!("AWS SSM {}", ssm.target);
    }
    tr("Direct").to_string()
}

/// "Direct", "SSH", "SSH (2 hops)" or "AWS SSM", for the list's second line.
pub fn short_route(profile: &ConnectionProfile) -> String {
    if let Some(ssh) = &profile.ssh {
        return if ssh.jump_hosts.is_empty() { "SSH".to_string() } else { trf("SSH (%lld hops)", &[&(ssh.jump_hosts.len() + 1)]).to_string() };
    }
    if profile.ssm.is_some() {
        return "AWS SSM".to_string();
    }
    tr("Direct").to_string()
}

/// "PostgreSQL 16.4": the engine with the version the server reported, without its build suffix.
pub fn engine_with_version(profile: &ConnectionProfile, version: Option<&str>) -> String {
    match version.map(str::trim).filter(|version| !version.is_empty()) {
        Some(version) => format!("{} {}", profile.engine_name(), version.split('-').next().unwrap_or(version)),
        None => profile.engine_name().to_string(),
    }
}

/// A connection's tag: a dot and the name on a tint of its color. Production fills it with the color.
pub fn tag_label(tag: &ConnectionTag, is_production: bool, cx: &App) -> Div {
    let tone = tag_tone(tag.color, cx);
    let (background, text, dot) = if is_production { (tone.dot, gpui_kit::white(), gpui_kit::white()) } else { (tone.background, tone.text, tone.dot) };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .px(px(7.))
        .h(px(18.))
        .rounded(px(3.))
        .bg(background)
        .text_color(text)
        .text_size(SMALL_TEXT)
        .font_weight(FontWeight::SEMIBOLD)
        .whitespace_nowrap()
        .child(div().size(px(7.)).rounded_full().bg(dot))
        .child(tag.name.clone())
}

/// The engine's two letters ("PG", "My", "Ma") on a gray square, with a green dot while connected.
pub fn engine_mark(mark: &'static str, size: Pixels, is_connected: bool, cx: &App) -> Div {
    let colors = palette(cx);
    let connected_dot = tag_tone(TagColor::Green, cx).dot;
    let text_size = px((f32::from(size) * 0.36).max(12.));
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .rounded(px(4.))
        .bg(colors.chip)
        .text_color(colors.secondary)
        .text_size(text_size)
        .font_weight(FontWeight::BOLD)
        .child(mark)
        .when(is_connected, |mark| {
            mark.child(div().absolute().right(px(-2.)).bottom(px(-2.)).size(px(8.)).rounded_full().bg(connected_dot).border(px(1.5)).border_color(colors.content))
        })
}

/// A message in the middle of an empty area, with an optional second line.
pub fn empty_state(icon: impl Into<Icon>, message: SharedString, detail: Option<SharedString>, cx: &App) -> Div {
    let colors = palette(cx);
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .p(px(24.))
        .bg(holder_ground(colors.content, cx))
        .child(Icon::new(icon).size(px(28.)).text_color(colors.tertiary))
        .child(div().text_size(TEXT).text_color(colors.secondary).child(message))
        .when_some(detail, |state, detail| state.child(div().text_size(SMALL_TEXT).text_color(colors.secondary).text_center().max_w(px(320.)).child(detail)))
}

/// A thin line between areas.
pub fn separator(cx: &App) -> Div {
    div().h(px(1.)).w_full().flex_none().bg(palette(cx).separator)
}

/// A menu entry whose text is drawn at the list's text size.
pub fn menu_entry(label: impl Into<SharedString>) -> PopupMenuItem {
    let label: SharedString = label.into();
    PopupMenuItem::element(move |_, _| div().text_size(TEXT).child(label.clone()))
}

#[cfg(test)]
mod tests {
    use juiz_core::DatabaseKind;
    use juiz_store::ConnectionProfile;

    use super::engine_with_version;

    #[test]
    fn engine_versions_drop_build_suffixes() {
        let profile = ConnectionProfile::new("shop", DatabaseKind::PostgreSql, "db", "app");
        assert_eq!(engine_with_version(&profile, Some("16.4-1.pgdg")), "PostgreSQL 16.4");
        assert_eq!(engine_with_version(&profile, Some("")), "PostgreSQL");
        assert_eq!(engine_with_version(&profile, None), "PostgreSQL");
    }
}
