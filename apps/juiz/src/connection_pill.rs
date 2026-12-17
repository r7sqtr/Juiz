use std::time::Instant;

use juiz_store::{ConnectionProfile, SafeMode};
use gpui_kit::component::button::*;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::assets::icon;
use crate::commands::{Disconnect, EditConnection};
use crate::connections::appearance::{engine_with_version, route, safe_mode_explanation, safe_mode_title, tag_label, tls_summary};
use crate::i18n::{tr, trf};
use crate::shell::chrome::{Segment, SegmentStyle, Trigger, menu_shadow, plain_button, segmented};
use crate::theme::{CODE_FONT, palette};
use crate::workspace::{ConnectionState, Workspace};

/// Widest the connection button grows in the toolbar.
const PILL_MAX_WIDTH: Pixels = px(580.);
/// Narrowest the connection button gets before the toolbar runs out of room.
const PILL_MIN_WIDTH: Pixels = px(300.);
const PANEL_WIDTH: Pixels = px(340.);

/// The connection's tag label, or nothing when it has no tag.
fn environment_label(profile: &ConnectionProfile, cx: &App) -> Option<Div> {
    profile.tag.as_ref().map(|tag| tag_label(tag, profile.is_production, cx))
}

/// The safe mode's shield icon.
fn safe_mode_icon(mode: SafeMode) -> Icon {
    Icon::new(IconName::Frame).path(icon(match mode {
        SafeMode::Off => "shield-off",
        SafeMode::ConfirmWrites => "shield-check",
        SafeMode::ReadOnly => "shield-lock",
    }))
}

/// The toolbar's connection button: environment label, connection and database names, what is running, and safe mode.
/// Clicking it opens the connection panel with details, safe mode, and the connection actions. `running_since` is
/// when the oldest query or transfer of the workspace started.
pub fn connection_pill(workspace: &Entity<Workspace>, running_since: Option<Instant>, cx: &App) -> impl IntoElement {
    let colors = palette(cx);
    let model = workspace.read(cx);
    let profile = model.profile().clone();
    let database = model.database_name();
    let safe_mode = model.safe_mode();
    let overridden = safe_mode != profile.safe_mode;
    let mut help = Vec::new();
    if let Some(tag) = &profile.tag {
        help.push(tag.name.clone());
    }
    if profile.is_production {
        help.push(tr("Production").to_string());
    }
    help.push(profile.name.clone());
    help.push(database.clone());
    let help: SharedString = format!("{} · {}", help.join(" · "), trf("Safe mode: %@", &[&safe_mode_title(safe_mode)])).into();
    let running = running_since.map(|since| format!("{} {}", tr("Running"), trf("%@ s", &[&format!("{:.1}", since.elapsed().as_secs_f64())])));
    let ring: Hsla = hsla(0., 0., 0., 0.16);
    let trigger = Trigger::new("connection-pill")
        .flex()
        .items_center()
        .gap(px(8.))
        .w_full()
        .h(px(24.))
        .pl(px(3.))
        .pr(px(6.))
        .rounded(px(5.))
        .bg(colors.button)
        .shadow(vec![BoxShadow { color: ring, offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(0.5), inset: false }])
        .text_size(px(12.))
        .text_color(colors.label)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .tooltip(move |window, cx| tooltip::Tooltip::new(help.clone()).build(window, cx))
        .when_some(environment_label(&profile, cx), |row, label| row.child(label))
        .child(div().min_w_0().overflow_hidden().text_ellipsis().font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().child(profile.name.clone()))
        .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(colors.secondary).child(database))
        .child(div().flex_1().min_w(px(8.)))
        .when_some(running, |row, running| {
            row.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .text_color(colors.secondary)
                    .whitespace_nowrap()
                    .child(Spinner::new().with_size(px(10.)).color(colors.secondary))
                    .child(running),
            )
        })
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .whitespace_nowrap()
                .text_color(if overridden { colors.warning_text } else { colors.label })
                .child(safe_mode_icon(safe_mode).size(px(11.)))
                .child(safe_mode_title(safe_mode)),
        )
        .child(Icon::new(IconName::ChevronsUpDown).size(px(10.)).text_color(colors.secondary));
    let panel_workspace = workspace.clone();
    Popover::new("connection-panel")
        .appearance(false)
        .anchor(Anchor::TopCenter)
        .offset(px(6.))
        .trigger_style(StyleRefinement::default().w_full().min_w(PILL_MIN_WIDTH).max_w(PILL_MAX_WIDTH))
        .trigger(trigger)
        .content(move |_, _, cx| connection_panel(&panel_workspace, cx))
}

fn detail_row(title: SharedString, value: String, code: bool, cx: &App) -> [AnyElement; 2] {
    let colors = palette(cx);
    [
        div().w(px(72.)).flex_none().whitespace_nowrap().text_color(colors.secondary).child(title).into_any_element(),
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .when(code, |value| value.font_family(CODE_FONT))
            .child(if value.is_empty() { "—".to_string() } else { value })
            .into_any_element(),
    ]
}

fn separator(top: f32, bottom: f32, cx: &App) -> Div {
    div().h(px(1.)).mt(px(top)).mb(px(bottom)).bg(palette(cx).separator)
}

fn connection_panel(workspace: &Entity<Workspace>, cx: &App) -> AnyElement {
    let colors = palette(cx);
    let model = workspace.read(cx);
    let profile = model.profile().clone();
    let safe_mode = model.safe_mode();
    let changing = model.is_changing_safe_mode();
    let state = model.connection_state().clone();
    let engine = engine_with_version(&profile, Some(model.connection().server_version()));
    let modes = SafeMode::ALL;
    let selected = modes.iter().position(|mode| *mode == safe_mode).unwrap_or(0);
    let switching = workspace.clone();
    let reconnecting = workspace.clone();
    let rows = [
        detail_row(tr("Engine"), engine, false, cx),
        detail_row(tr("Host"), format!("{}:{}", profile.host, profile.port), true, cx),
        detail_row(tr("Database"), model.database_name(), true, cx),
        detail_row(tr("User"), profile.username.clone(), true, cx),
        detail_row(tr("Via"), route(&profile), false, cx),
        detail_row("TLS".into(), tls_summary(&profile).to_string(), false, cx),
    ];
    div()
        .flex()
        .flex_col()
        .w(PANEL_WIDTH)
        .p(px(16.))
        .rounded(px(7.))
        .bg(colors.menu)
        .shadow(menu_shadow(cx))
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(colors.label)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .when_some(environment_label(&profile, cx), |row, label| row.child(label))
                .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(profile.name.clone())),
        )
        .child(div().flex().flex_col().gap(px(5.)).mt(px(12.)).children(rows.into_iter().map(|[title, value]| div().flex().gap(px(16.)).child(title).child(value))))
        .when(state != ConnectionState::Connected, |panel| {
            let text = match &state {
                ConnectionState::Lost(reason) => format!("{} — {reason}", tr("Connection lost")),
                ConnectionState::Reconnecting(attempt) => trf("Reconnecting (attempt %lld)…", &[attempt]).to_string(),
                ConnectionState::Connected => String::new(),
            };
            panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .mt(px(10.))
                    .child(div().flex_1().min_w_0().text_color(colors.warning_text).child(text))
                    .child(Button::new("reconnect").outline().small().label(tr("Reconnect")).on_click(move |_, _, cx| reconnecting.update(cx, |workspace, cx| workspace.reconnect_now(cx)))),
            )
        })
        .child(separator(12., 12., cx))
        .child(div().font_weight(FontWeight::SEMIBOLD).mb(px(8.)).child(tr("Safe Mode")))
        .child(segmented(
            "safe-mode",
            modes.iter().map(|mode| Segment::new(safe_mode_title(*mode))).collect(),
            selected,
            SegmentStyle::FULL,
            changing,
            move |index, _, cx| {
                if let Some(mode) = modes.get(index).copied() {
                    switching.update(cx, |workspace, cx| workspace.set_safe_mode(mode, cx));
                }
            },
            cx,
        ))
        .child(div().mt(px(8.)).text_color(colors.secondary).child(safe_mode_explanation(safe_mode)))
        .when(safe_mode != profile.safe_mode, |panel| {
            panel.child(div().mt(px(8.)).text_color(colors.warning_text).child(trf("Only until this workspace closes. The saved setting is “%@”.", &[&safe_mode_title(profile.safe_mode)])))
        })
        .child(separator(12., 12., cx))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(plain_button("edit-connection", tr("Edit Connection"), cx).on_click(|_, window, cx| window.dispatch_action(Box::new(EditConnection), cx)))
                .child(plain_button("disconnect", tr("Disconnect"), cx).on_click(|_, window, cx| window.dispatch_action(Box::new(Disconnect), cx))),
        )
        .into_any_element()
}
