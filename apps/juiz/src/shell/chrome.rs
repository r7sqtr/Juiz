//! Small pieces of the main window's own look, measured from `design/mockups` (`MainWindow`): the toolbar's
//! icon buttons, segmented controls, plain buttons, and the triggers of the menus and panels it opens.

use gpui_kit::base::Selectable;
use gpui_kit::component::menu::DropdownMenu;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{is_dark, palette};

/// Height of the top band of the main window: the title bar row over the rail, the sidebar, and the center.
pub const TOP_BAR_HEIGHT: Pixels = px(52.);

fn shadow(color: Hsla, y: f32, blur: f32, spread: f32, inset: bool) -> BoxShadow {
    BoxShadow { color, offset: point(px(0.), px(y)), blur_radius: px(blur), spread_radius: px(spread), inset }
}

/// The hairline ring and soft drop under a plain button (`--btn-ring`).
pub fn button_ring(cx: &App) -> Vec<BoxShadow> {
    if is_dark(cx) {
        vec![shadow(hsla(0., 0., 0., 0.5), 0., 0., 0.5, false), shadow(hsla(0., 0., 1., 0.08), 0.5, 0., 0., true)]
    } else {
        let ink = palette(cx).label;
        vec![shadow(ink.opacity(0.16), 0., 0., 0.5, false), shadow(ink.opacity(0.05), 1., 1., 0., false)]
    }
}

/// The shadow of a menu or panel (`--menu-shadow`).
pub fn menu_shadow(cx: &App) -> Vec<BoxShadow> {
    if is_dark(cx) {
        vec![shadow(hsla(0., 0., 0., 0.5), 8., 28., 0., false), shadow(hsla(0., 0., 1., 0.14), 0., 0., 0.5, false)]
    } else {
        vec![shadow(hsla(0., 0., 0., 0.18), 8., 28., 0., false), shadow(hsla(0., 0., 0., 0.18), 0., 0., 0.5, false)]
    }
}

/// The lift of the selected segment of a segmented control.
fn segment_lift() -> Vec<BoxShadow> {
    vec![shadow(hsla(0., 0., 0., 0.2), 0.5, 1., 0., false), shadow(hsla(0., 0., 0., 0.06), 0., 0., 0.5, false)]
}

/// A 28 pt square toolbar button holding a 16 pt icon (`.ib`). `active` tints the icon with the accent color.
/// Like every control in the title bar row, it keeps a press from turning into a window move.
pub fn icon_button(id: impl Into<ElementId>, icon: impl Into<Icon>, active: bool, cx: &App) -> Stateful<Div> {
    let colors = palette(cx);
    let tint = if active { colors.accent } else { colors.secondary };
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(28.))
        .rounded(px(5.))
        .text_color(tint)
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .hover(|button| button.bg(colors.hover).text_color(if active { colors.accent } else { colors.label }))
        .child(icon.into().size(px(16.)))
}

/// A plain push button 22 pt tall with 12 pt text (`.btn`).
pub fn plain_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let colors = palette(cx);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(22.))
        .px(px(10.))
        .rounded(px(5.))
        .bg(colors.button)
        .shadow(button_ring(cx))
        .text_size(px(12.))
        .text_color(colors.label)
        .whitespace_nowrap()
        .active(|button| button.bg(colors.hover))
        .child(label.into())
}

/// One segment of a segmented control.
pub struct Segment {
    pub label: SharedString,
    pub icon: Option<Icon>,
    pub tooltip: Option<SharedString>,
}

impl Segment {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self { label: label.into(), icon: None, tooltip: None }
    }

    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }
}

/// Measurements of a segmented control: `.seg` is 20 pt segments with 12 pt text, `.seg.lg` 24 pt with 13 pt.
#[derive(Clone, Copy)]
pub struct SegmentStyle {
    pub height: Pixels,
    pub padding: Pixels,
    pub text: Pixels,
    pub full_width: bool,
}

impl SegmentStyle {
    /// The toolbar's Table / SQL switch.
    pub const LARGE: Self = Self { height: px(24.), padding: px(12.), text: px(13.), full_width: false };
    /// A control that fills its row, such as the safe mode switch.
    pub const FULL: Self = Self { height: px(20.), padding: px(10.), text: px(12.), full_width: true };
}

/// A segmented control: segments on a gray well, the selected one raised on white.
pub fn segmented(
    id: impl Into<SharedString>,
    segments: Vec<Segment>,
    selected: usize,
    style: SegmentStyle,
    disabled: bool,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let colors = palette(cx);
    let on_select = std::rc::Rc::new(on_select);
    let id: SharedString = id.into();
    let items: Vec<AnyElement> = segments
        .into_iter()
        .enumerate()
        .map(|(index, segment)| {
            let is_selected = index == selected;
            let on_select = on_select.clone();
            let tooltip = segment.tooltip.clone();
            div()
                .id((id.clone(), index))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .h(style.height)
                .px(style.padding)
                .rounded(px(4.))
                .text_size(style.text)
                .text_color(colors.label)
                .whitespace_nowrap()
                .when(style.full_width, |segment| segment.flex_1())
                .when(is_selected, |segment| segment.bg(colors.segment_on).shadow(segment_lift()))
                .when(!is_selected && !disabled, |segment| segment.hover(|segment| segment.bg(colors.hover)))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .when(!disabled, |segment| segment.on_click(move |_, window, cx| on_select(index, window, cx)))
                .when_some(tooltip, |segment, tooltip| segment.tooltip(move |window, cx| tooltip::Tooltip::new(tooltip.clone()).build(window, cx)))
                .when_some(segment.icon, |row, icon| row.child(icon.size(px(13.))))
                .child(segment.label)
                .into_any_element()
        })
        .collect();
    div()
        .id(id.clone())
        .flex()
        .flex_none()
        .p(px(2.))
        .gap(px(1.))
        .rounded(px(6.))
        .bg(colors.segment)
        .when(style.full_width, |control| control.w_full())
        .when(disabled, |control| control.opacity(0.5))
        .children(items)
}

/// A styled element that opens a menu or a panel: it can stand in for a `Button` as a popover or dropdown trigger,
/// and takes `open_background` while its popup is open.
#[derive(IntoElement)]
pub struct Trigger {
    base: Stateful<Div>,
    open: bool,
    open_background: Option<Hsla>,
}

impl Trigger {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self { base: div().id(id), open: false, open_background: None }
    }

    /// The ground while the popup is open.
    pub fn open_background(mut self, color: Hsla) -> Self {
        self.open_background = Some(color);
        self
    }
}

impl Styled for Trigger {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for Trigger {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for Trigger {}

impl ParentElement for Trigger {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.base.extend(elements);
    }
}

impl Selectable for Trigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl DropdownMenu for Trigger {}

impl RenderOnce for Trigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let background = self.open_background.filter(|_| self.open);
        self.base.when_some(background, |base, color| base.bg(color))
    }
}

/// The up and down chevrons at the end of a pop-up button.
pub fn up_down_chevrons(cx: &App) -> Icon {
    Icon::new(IconName::ChevronsUpDown).size(px(12.)).text_color(palette(cx).secondary)
}
