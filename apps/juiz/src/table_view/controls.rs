//! The small controls of the table browser's bars, drawn to the design's sizes: push buttons, borderless bar
//! buttons, links, counters and segmented controls.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{is_dark, palette};

/// The ground of a segmented control.
pub(crate) fn segment_background(cx: &App) -> Hsla {
    palette(cx).segment
}

/// The ground of the chosen segment.
fn segment_on(cx: &App) -> Hsla {
    palette(cx).segment_on
}

/// Link text in the theme's link color.
pub(crate) fn link_color(cx: &App) -> Hsla {
    palette(cx).link
}

/// AppKit's `systemPurple`, which the Swift app uses for binary values.
pub(crate) fn system_purple(cx: &App) -> Hsla {
    if is_dark(cx) { rgb(0xBF5AF2).into() } else { rgb(0xAF52DE).into() }
}

/// The theme's green for success, such as "Valid JSON".
pub(crate) fn system_green(cx: &App) -> Hsla {
    palette(cx).success
}

/// The theme's red for errors, such as JSON errors.
pub(crate) fn system_red(cx: &App) -> Hsla {
    palette(cx).error_text
}

/// Digits of equal width, as SwiftUI's `monospacedDigit()`.
pub(crate) fn tabular_digits() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

fn black(alpha: f32) -> Hsla {
    hsla(0., 0., 0., alpha)
}

/// The hairline drawn inside a bar button's edge: black at `alpha`, half a point wide, in light and dark.
fn hairline(alpha: f32) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(0.), black(alpha)).spread_radius(px(0.5)).inset()]
}

fn with_tooltip(element: Stateful<Div>, tooltip: Option<SharedString>) -> Stateful<Div> {
    match tooltip {
        Some(tip) => element.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
        None => element,
    }
}

/// A 22-point push button with a hairline ring: "Add Row", "Discard", "Edit". Add children and a click handler.
pub(crate) fn push_button(id: impl Into<ElementId>, cx: &App) -> Stateful<Div> {
    let colors = palette(cx);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .h(px(22.))
        .px(px(10.))
        .rounded(px(5.))
        .bg(colors.button)
        .shadow(hairline(0.16))
        .text_size(px(12.))
        .text_color(colors.label)
        .whitespace_nowrap()
        .active(|style| style.opacity(0.75))
}

/// The accent-filled push button, such as "Review and Commit".
pub(crate) fn primary_button(id: impl Into<ElementId>, cx: &App) -> Stateful<Div> {
    let colors = palette(cx);
    push_button(id, cx).bg(colors.accent).text_color(gpui_kit::white()).shadow(hairline(0.12))
}

/// Greys out a push button that cannot be used now.
pub(crate) fn disabled_push_button(button: Stateful<Div>) -> Stateful<Div> {
    button.opacity(0.45)
}

/// A borderless bar button at least 22 points square that shows a ground only on hover, such as the pager's chevrons.
pub(crate) fn icon_bar_button(id: impl Into<ElementId>, enabled: bool, cx: &App) -> Stateful<Div> {
    let colors = palette(cx);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .min_w(px(22.))
        .h(px(22.))
        .px(px(6.))
        .rounded(px(4.))
        .text_size(px(12.))
        .text_color(colors.label)
        .whitespace_nowrap()
        .when(enabled, |button| button.hover(|style| style.bg(colors.hover)).active(|style| style.bg(colors.hover)))
        .when(!enabled, |button| button.opacity(0.45))
}

/// Text in the link color that runs `on_click`, such as "Write a condition expression".
pub(crate) fn link_button(id: impl Into<ElementId>, label: SharedString, tooltip: Option<SharedString>, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> Stateful<Div> {
    let color = link_color(cx);
    with_tooltip(
        div().id(id).flex().flex_none().items_center().gap(px(3.)).text_size(px(12.)).text_color(color).whitespace_nowrap().cursor_pointer().hover(|style| style.opacity(0.8)).child(label).on_click(on_click),
        tooltip,
    )
}

/// A link with an icon before its text, such as "+ Condition".
pub(crate) fn icon_link_button(id: impl Into<ElementId>, icon: impl Into<Icon>, label: SharedString, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> Stateful<Div> {
    let color = link_color(cx);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .text_size(px(12.))
        .text_color(color)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(|style| style.opacity(0.8))
        .child(icon.into().size(px(12.)))
        .child(label)
        .on_click(on_click)
}

/// The accent counter on the Filter button.
pub(crate) fn badge(count: usize, cx: &App) -> Div {
    let colors = palette(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .min_w(px(18.))
        .h(px(18.))
        .px(px(4.))
        .rounded(px(3.))
        .bg(colors.accent)
        .text_color(gpui_kit::white())
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(count.to_string())
}

/// A segmented control with 20-point segments, such as Data and Structure. `on_select` gets the chosen value.
pub(crate) fn segmented<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: Vec<(T, SharedString)>,
    selected: T,
    on_select: impl Fn(T, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let colors = palette(cx);
    let on_ground = segment_on(cx);
    let on_select = Rc::new(on_select);
    div().flex().flex_none().items_center().gap(px(1.)).p(px(2.)).rounded(px(6.)).bg(segment_background(cx)).children(options.into_iter().enumerate().map(|(index, (value, title))| {
        let on_select = on_select.clone();
        let is_on = value == selected;
        div()
            .id((id, index))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(20.))
            .px(px(10.))
            .rounded(px(4.))
            .text_size(px(12.))
            .text_color(colors.label)
            .whitespace_nowrap()
            .when(is_on, |segment| {
                segment.bg(on_ground).shadow(vec![BoxShadow::new(px(0.), px(0.5), black(0.2)).blur_radius(px(1.)), BoxShadow::new(px(0.), px(0.), black(0.06)).spread_radius(px(0.5))])
            })
            .child(title)
            .on_click(move |_, window, cx| on_select(value, window, cx))
    }))
}

/// Adds a tooltip to a control.
pub(crate) fn tooltip(element: Stateful<Div>, text: SharedString) -> Stateful<Div> {
    with_tooltip(element, Some(text))
}
