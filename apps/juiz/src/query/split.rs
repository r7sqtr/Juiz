//! The SQL editor over the results, with the bar between them that changes the editor's height when it is dragged
//! anywhere but on its buttons, as `QueryWorkspaceView` does in the Swift app. The height is kept in [`Settings`], so
//! it is the same in every tab and pane and survives a restart. While a drag runs, every query view shows the dragged
//! height; it is saved when the mouse button goes up.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui_kit::*;

use crate::settings::Settings;

/// The lowest the editor gets.
pub const MINIMUM_EDITOR_HEIGHT: f32 = 120.;
/// The least room the editor leaves under the bar for the results.
pub const MINIMUM_RESULTS_HEIGHT: f32 = 160.;
/// The bar between the editor and the results, with the lines above and below it.
pub const BAR_EXTENT: f32 = 46.;

static NEXT_SPLIT_ID: AtomicUsize = AtomicUsize::new(0);

/// The editor height a drag in progress has reached.
struct DraggedEditorHeight(Option<f32>);

impl Global for DraggedEditorHeight {}

/// What a drag of a bar carries: the split it started in.
#[derive(Clone)]
struct ResizeEditor(usize);

impl Render for ResizeEditor {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Where a drag of the bar started: the pointer's height in the window and the editor's height.
#[derive(Clone, Copy)]
struct DragStart {
    pointer: Pixels,
    height: Pixels,
}

/// The layout of one query view's editor, bar and results, and the drag of its bar.
pub struct EditorSplit {
    id: usize,
    /// The split as it was last laid out.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Where the left button last went down on the bar.
    press: Rc<Cell<Option<Pixels>>>,
    start: Rc<Cell<Option<DragStart>>>,
}

impl Default for EditorSplit {
    fn default() -> Self {
        Self {
            id: NEXT_SPLIT_ID.fetch_add(1, Ordering::Relaxed),
            bounds: Rc::default(),
            press: Rc::default(),
            start: Rc::default(),
        }
    }
}

impl EditorSplit {
    /// Redraws the view of `cx` while the bar of any split is dragged, so that every pane follows the drag.
    pub fn observe_drags<V: 'static>(cx: &mut Context<V>) -> Subscription {
        cx.observe_global::<DraggedEditorHeight>(|_, cx| cx.notify())
    }

    /// The editor's height: the dragged one during a drag, otherwise the saved one.
    pub fn editor_height(cx: &App) -> f32 {
        cx.try_global::<DraggedEditorHeight>().and_then(|dragged| dragged.0).unwrap_or_else(|| Settings::get(cx).query_editor_height)
    }

    /// `editor` over `bar` over `results`. The editor keeps its height while the results have
    /// [`MINIMUM_RESULTS_HEIGHT`] under the bar and gives way to them after that, down to [`MINIMUM_EDITOR_HEIGHT`].
    /// Pressing `bar` and moving changes the editor's height; children made with [`own_press`] click instead.
    pub fn render(&self, editor: impl IntoElement, bar: Stateful<Div>, results: impl IntoElement, cx: &App) -> Div {
        let height = Self::editor_height(cx);
        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .child(self.tracker())
            .child(div().w_full().h(px(height)).min_h(px(MINIMUM_EDITOR_HEIGHT)).child(editor))
            .child(self.draggable(bar))
            .child(div().flex().flex_col().flex_1().min_h(px(MINIMUM_RESULTS_HEIGHT)).child(results))
    }

    /// Records where the split lies, and ends a drag when the mouse button goes up anywhere in the window.
    fn tracker(&self) -> impl IntoElement {
        let bounds = self.bounds.clone();
        let press = self.press.clone();
        let start = self.start.clone();
        canvas(
            move |area, _, _| bounds.set(area),
            move |_, _, window, _| {
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    press.set(None);
                    if start.take().is_some() {
                        save_dragged_height(cx);
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn draggable(&self, bar: Stateful<Div>) -> Stateful<Div> {
        let id = self.id;
        let pressing = self.press.clone();
        let press = self.press.clone();
        let bounds = self.bounds.clone();
        let start = self.start.clone();
        bar.on_mouse_down(MouseButton::Left, move |event, _, _| pressing.set(Some(event.position.y)))
            .on_drag(ResizeEditor(id), |drag, _, _, cx| cx.new(|_| drag.clone()))
            .on_drag_move(move |event: &DragMoveEvent<ResizeEditor>, _, cx| {
                if event.drag(cx).0 != id {
                    return;
                }
                let split = bounds.get();
                let origin = start.get().unwrap_or_else(|| {
                    let origin = DragStart { pointer: press.get().unwrap_or(event.event.position.y), height: event.bounds.top() - split.top() };
                    start.set(Some(origin));
                    origin
                });
                let wanted = origin.height + (event.event.position.y - origin.pointer);
                let height = clamped_editor_height(f32::from(wanted), f32::from(split.size.height));
                if cx.try_global::<DraggedEditorHeight>().and_then(|dragged| dragged.0) != Some(height) {
                    cx.set_global(DraggedEditorHeight(Some(height)));
                }
            })
    }
}

/// Keeps a press on `element` to itself, so that a button on the bar clicks instead of starting a drag of the bar.
pub fn own_press<E: InteractiveElement>(element: E) -> E {
    element.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// The editor height `height` comes to in a split `available` high, as the Swift app clamps it: at least
/// [`MINIMUM_EDITOR_HEIGHT`], and low enough to leave the bar and [`MINIMUM_RESULTS_HEIGHT`] under it.
pub fn clamped_editor_height(height: f32, available: f32) -> f32 {
    let maximum = MINIMUM_EDITOR_HEIGHT.max(available - MINIMUM_RESULTS_HEIGHT - BAR_EXTENT);
    height.max(MINIMUM_EDITOR_HEIGHT).min(maximum)
}

fn save_dragged_height(cx: &mut App) {
    let Some(height) = cx.try_global::<DraggedEditorHeight>().and_then(|dragged| dragged.0) else {
        return;
    };
    Settings::update(cx, |settings| settings.query_editor_height = height);
    cx.set_global(DraggedEditorHeight(None));
}

#[cfg(test)]
mod tests {
    use super::clamped_editor_height;

    #[test]
    fn the_editor_height_leaves_room_for_the_bar_and_the_results() {
        assert_eq!(clamped_editor_height(280., 800.), 280.);
        assert_eq!(clamped_editor_height(700., 800.), 800. - 160. - 46.);
        assert_eq!(clamped_editor_height(40., 800.), 120.);
        assert_eq!(clamped_editor_height(280., 200.), 120.);
    }
}

#[cfg(all(test, feature = "snapshot"))]
mod interaction_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::{
        Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton, ParentElement as _, Pixels, Point, Render, StatefulInteractiveElement as _,
        Styled as _, Subscription, TestAppContext, VisualTestContext, Window, div, point, px,
    };

    use super::{EditorSplit, own_press};
    use crate::settings::Settings;

    /// Two splits side by side, as the panes of a split workspace, each with a button on its bar. The panes have ids
    /// of their own, as the query views of the two panes have.
    struct Panes {
        left: EditorSplit,
        right: EditorSplit,
        clicks: Rc<Cell<usize>>,
        _subscription: Subscription,
    }

    impl Panes {
        fn pane(&self, split: &EditorSplit, side: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            let button = own_press(div().id("button").w(px(60.)).h(px(22.)).debug_selector(move || format!("{side}-button")))
                .on_click(move |_, _, _| clicks.set(clicks.get() + 1));
            let bar = div().id("bar").flex().justify_end().h(px(46.)).debug_selector(move || format!("{side}-bar")).child(button);
            div().id(side).w(px(400.)).h_full().debug_selector(move || format!("{side}-pane")).child(split.render(
                div().size_full().debug_selector(move || format!("{side}-editor")),
                bar,
                div().size_full(),
                cx,
            ))
        }
    }

    impl Render for Panes {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().flex().size_full().child(self.pane(&self.left, "left", cx)).child(self.pane(&self.right, "right", cx))
        }
    }

    fn panes_on_screen(cx: &mut TestAppContext) -> (&mut VisualTestContext, Rc<Cell<usize>>) {
        cx.update(|cx| {
            gpui_kit::component::init(cx);
            cx.set_global(Settings::default());
        });
        let clicks = Rc::new(Cell::new(0));
        let counted = clicks.clone();
        let (_, cx) = cx.add_window_view(move |_, cx| Panes {
            left: EditorSplit::default(),
            right: EditorSplit::default(),
            clicks: counted,
            _subscription: EditorSplit::observe_drags(cx),
        });
        draw(cx);
        draw(cx);
        (cx, clicks)
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn height(cx: &mut VisualTestContext, selector: &'static str) -> Pixels {
        cx.debug_bounds(selector).expect("laid out").size.height
    }

    fn saved(cx: &mut VisualTestContext) -> f32 {
        cx.update(|_, cx| Settings::get(cx).query_editor_height)
    }

    fn drag(cx: &mut VisualTestContext, from: Point<Pixels>, by: Pixels) {
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(from + point(px(0.), px(4.)), MouseButton::Left, Modifiers::none());
        draw(cx);
        cx.simulate_mouse_move(from + point(px(0.), by), MouseButton::Left, Modifiers::none());
        draw(cx);
    }

    #[test]
    fn dragging_a_bar_resizes_every_editor_and_saves_the_height_on_release() {
        let mut cx = TestAppContext::single();
        let (cx, _) = panes_on_screen(&mut cx);
        assert_eq!(height(cx, "left-editor"), px(280.));
        let bar = cx.debug_bounds("left-bar").unwrap();
        let from = point(bar.left() + px(20.), bar.center().y);

        drag(cx, from, px(60.));
        assert_eq!(height(cx, "left-editor"), px(340.));
        assert_eq!(height(cx, "right-editor"), px(340.));
        assert_eq!(saved(cx), 280.);

        cx.simulate_mouse_up(from + point(px(0.), px(60.)), MouseButton::Left, Modifiers::none());
        draw(cx);
        assert_eq!(saved(cx), 340.);
        assert_eq!(height(cx, "left-editor"), px(340.));
        assert_eq!(height(cx, "right-editor"), px(340.));
    }

    #[test]
    fn the_dragged_height_stops_at_the_limits() {
        let mut cx = TestAppContext::single();
        let (cx, _) = panes_on_screen(&mut cx);
        let pane = height(cx, "right-pane");
        let bar = cx.debug_bounds("right-bar").unwrap();
        let from = point(bar.left() + px(20.), bar.center().y);

        drag(cx, from, pane);
        cx.simulate_mouse_up(from + point(px(0.), pane), MouseButton::Left, Modifiers::none());
        draw(cx);
        assert_eq!(height(cx, "right-editor"), pane - px(160. + 46.));
        assert_eq!(saved(cx), f32::from(pane) - 206.);

        let bar = cx.debug_bounds("right-bar").unwrap();
        let from = point(bar.left() + px(20.), bar.center().y);
        drag(cx, from, -pane);
        cx.simulate_mouse_up(from - point(px(0.), pane), MouseButton::Left, Modifiers::none());
        draw(cx);
        assert_eq!(height(cx, "right-editor"), px(120.));
        assert_eq!(saved(cx), 120.);
    }

    #[test]
    fn a_press_on_a_button_of_the_bar_clicks_without_dragging() {
        let mut cx = TestAppContext::single();
        let (cx, clicks) = panes_on_screen(&mut cx);
        let button = cx.debug_bounds("left-button").unwrap().center();

        drag(cx, button, px(60.));
        cx.simulate_mouse_up(button + point(px(0.), px(60.)), MouseButton::Left, Modifiers::none());
        draw(cx);
        assert_eq!(height(cx, "left-editor"), px(280.));
        assert_eq!(saved(cx), 280.);

        cx.simulate_click(button, Modifiers::none());
        assert_eq!(clicks.get(), 1);
        assert_eq!(height(cx, "left-editor"), px(280.));
    }
}
