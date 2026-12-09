use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use juiz_core::change_set::EditedValue;
use juiz_core::{CellValue, QueryResult, ResultColumn};
use gpui_kit::{Entity, Focusable, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, point, px};

use super::{ContextTarget, DataGrid, GridData, GridDrag, GridEvent, GridPoint, HEADER_HEIGHT, MenuState, key_bindings};
use crate::settings::Settings;
use crate::table_editor::{GridCell, GridOverlay, GridRowState};

fn column(name: &str) -> ResultColumn {
    ResultColumn { name: name.into(), type_name: "int".into(), type_oid: None, source: None, source_table_oid: None, source_column_number: None }
}

fn sample() -> GridData {
    let mut data = GridData::default();
    data.snapshot.result = QueryResult {
        columns: vec![column("id"), column("name")],
        rows: (0..5).map(|row| vec![CellValue::Text(row.to_string()), CellValue::Text(format!("name {row}"))]).collect(),
        summary: Default::default(),
    };
    data
}

fn editable_sample() -> GridData {
    let mut data = sample();
    data.snapshot.overlay = Some(GridOverlay {
        row_states: vec![GridRowState::Normal; 5],
        edited_cells: Default::default(),
        default_cells: Default::default(),
        read_only_columns: Default::default(),
    });
    data.editable = true;
    data
}

/// A grid showing `data` in a test window, laid out and painted, and the window position of the first column's
/// cell in the second row.
fn grid_showing(data: GridData, cx: &mut TestAppContext) -> (Entity<DataGrid>, &mut VisualTestContext, Point<Pixels>) {
    cx.update(|cx| {
        gpui_kit::component::init(cx);
        cx.bind_keys(key_bindings());
        cx.set_global(Settings::default());
    });
    let (grid, cx) = cx.add_window_view(|window, cx| DataGrid::new(window, cx));
    grid.update(cx, |grid, cx| grid.set_data(data, true, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let target = grid.read_with(cx, |grid, _| {
        let body = grid.body_bounds.get();
        point(body.origin.x + px(grid.frame.row_number_width + 10.), body.origin.y + px(grid.frame.row_height * 1.5))
    });
    (grid, cx, target)
}

fn grid_on_screen(cx: &mut TestAppContext) -> (Entity<DataGrid>, &mut VisualTestContext, Point<Pixels>) {
    grid_showing(sample(), cx)
}

/// The position `rows` rows down and in the column `columns` columns right of `target`.
fn offset(grid: &Entity<DataGrid>, cx: &mut VisualTestContext, target: Point<Pixels>, rows: f32, columns: usize) -> Point<Pixels> {
    grid.read_with(cx, |grid, _| {
        let left: f32 = grid.frame.spans.iter().take(columns).map(|span| span.width).sum();
        point(target.x + px(left), target.y + px(grid.frame.row_height * rows))
    })
}

fn double_click(cx: &mut VisualTestContext, position: Point<Pixels>) {
    cx.simulate_click(position, Modifiers::none());
    cx.simulate_event(MouseDownEvent { position, modifiers: Modifiers::none(), button: MouseButton::Left, click_count: 2, first_mouse: false });
    cx.simulate_event(MouseUpEvent { position, modifiers: Modifiers::none(), button: MouseButton::Left, click_count: 2 });
}

fn record_events(grid: &Entity<DataGrid>, cx: &mut VisualTestContext) -> Rc<RefCell<Vec<GridEvent>>> {
    let events = Rc::new(RefCell::new(Vec::new()));
    let recorded = events.clone();
    cx.update(|_, cx| cx.subscribe(grid, move |_, event: &GridEvent, _| recorded.borrow_mut().push(event.clone())).detach());
    events
}

fn editor_has_focus(grid: &Entity<DataGrid>, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| grid.read(cx).editor_input.read(cx).focus_handle(cx).is_focused(window))
}

fn editing_cell(grid: &Entity<DataGrid>, cx: &mut VisualTestContext) -> Option<GridCell> {
    grid.read_with(cx, |grid, _| grid.editing.as_ref().map(|editing| editing.cell))
}

fn editor_text(grid: &Entity<DataGrid>, cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| grid.read(cx).editor_input.read(cx).value().to_string())
}

#[test]
fn a_click_on_a_cell_selects_it() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_on_screen(&mut cx);
    cx.simulate_click(target, Modifiers::none());
    assert_eq!(grid.read_with(cx, |grid, _| grid.selection.focus()), Some(GridPoint::new(1, 0)));
}

#[test]
fn a_right_click_on_a_cell_targets_its_menu_at_it() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_on_screen(&mut cx);
    cx.simulate_mouse_down(target, MouseButton::Right, Modifiers::none());
    assert_eq!(grid.read_with(cx, |grid, _| grid.context_target), Some(ContextTarget::Cell(GridPoint::new(1, 0))));
}

#[test]
fn a_double_click_puts_the_keyboard_in_the_cell_editor() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_showing(editable_sample(), &mut cx);
    double_click(cx, target);
    assert_eq!(editing_cell(&grid, cx), Some(GridCell::new(1, 0)));
    assert!(editor_has_focus(&grid, cx), "the editor should have the keyboard after a double-click");
    cx.simulate_keystrokes("right");
    cx.simulate_input("z");
    assert_eq!(editing_cell(&grid, cx), Some(GridCell::new(1, 0)));
    assert_eq!(editor_text(&grid, cx), "1z");
}

#[test]
fn a_header_press_released_before_the_next_frame_sorts() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_on_screen(&mut cx);
    let events = record_events(&grid, cx);
    let header = point(target.x, target.y - px(HEADER_HEIGHT + 20.));
    grid.update(cx, |grid, _| grid.drag = Some(GridDrag::Header { position: 0, origin: header, moving: false, gap: None }));
    cx.simulate_mouse_up(header, MouseButton::Left, Modifiers::none());
    assert!(grid.read_with(cx, |grid, _| grid.drag.is_none()), "the release should end the press");
    assert!(events.borrow().iter().any(|event| matches!(event, GridEvent::SortRequested(name) if name == "id")), "the click should sort");
}

#[test]
fn moving_without_the_button_held_ends_a_cell_drag() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_on_screen(&mut cx);
    cx.simulate_mouse_down(target, MouseButton::Left, Modifiers::none());
    let elsewhere = offset(&grid, cx, target, 2., 1);
    cx.simulate_mouse_move(elsewhere, None::<MouseButton>, Modifiers::none());
    assert!(grid.read_with(cx, |grid, _| grid.drag.is_none()), "a move with no button held should end the drag");
    assert_eq!(grid.read_with(cx, |grid, _| grid.selection.range().map(|range| range.focus)), Some(GridPoint::new(1, 0)));
}

#[test]
fn a_drag_with_the_button_held_extends_the_selection() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_on_screen(&mut cx);
    cx.simulate_mouse_down(target, MouseButton::Left, Modifiers::none());
    let elsewhere = offset(&grid, cx, target, 2., 1);
    cx.simulate_mouse_move(elsewhere, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(elsewhere, MouseButton::Left, Modifiers::none());
    assert_eq!(grid.read_with(cx, |grid, _| grid.selection.focus()), Some(GridPoint::new(3, 1)));
    assert!(grid.read_with(cx, |grid, _| grid.drag.is_none()));
}

#[test]
fn a_click_below_the_rows_clears_the_selection() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_on_screen(&mut cx);
    cx.simulate_click(target, Modifiers::none());
    let below = offset(&grid, cx, target, 6., 0);
    cx.simulate_click(below, Modifiers::none());
    assert_eq!(grid.read_with(cx, |grid, _| grid.selection.focus()), None);
    assert!(grid.read_with(cx, |grid, _| grid.selected_rows().is_empty()));
}

#[test]
fn a_right_click_above_the_row_numbers_targets_the_column_menu() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_on_screen(&mut cx);
    cx.simulate_mouse_down(target, MouseButton::Right, Modifiers::none());
    let corner = grid.read_with(cx, |grid, _| {
        let body = grid.body_bounds.get();
        point(body.origin.x + px(grid.frame.row_number_width / 2.), body.origin.y - px(HEADER_HEIGHT / 2.))
    });
    cx.simulate_mouse_down(corner, MouseButton::Right, Modifiers::none());
    assert_eq!(grid.read_with(cx, |grid, _| grid.context_target), Some(ContextTarget::Columns));
}

#[test]
fn a_right_click_on_a_column_header_targets_that_column() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_on_screen(&mut cx);
    let header = grid.read_with(cx, |grid, _| point(target.x, grid.body_bounds.get().origin.y - px(HEADER_HEIGHT / 2.)));
    cx.simulate_mouse_down(header, MouseButton::Right, Modifiers::none());
    assert_eq!(grid.read_with(cx, |grid, _| grid.context_target), Some(ContextTarget::Header(0)));
}

#[test]
fn the_cell_menu_copies_whole_rows_of_a_cell_range_and_sets_only_the_clicked_cell() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_showing(editable_sample(), &mut cx);
    cx.simulate_click(target, Modifiers::none());
    let below = offset(&grid, cx, target, 1., 0);
    cx.simulate_click(below, Modifiers::shift());
    cx.simulate_mouse_down(below, MouseButton::Right, Modifiers::none());
    let (copies_range, editable_cell, rows) = grid.read_with(cx, |grid, _| {
        let state = MenuState::new(grid);
        (state.copies_range, state.editable_cell, state.rows)
    });
    assert!(copies_range);
    assert_eq!(editable_cell, Some(GridCell::new(2, 0)));
    assert_eq!(rows, BTreeSet::from([1, 2]));
    grid.update(cx, |grid, cx| grid.copy_rows(false, cx));
    assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()).as_deref(), Some("1\tname 1\n2\tname 2"));
    let events = record_events(&grid, cx);
    grid.update(cx, |grid, cx| grid.set_cell(GridCell::new(2, 0), EditedValue::Null, cx));
    assert!(events.borrow().iter().any(|event| matches!(event, GridEvent::Edit { cell, value: EditedValue::Null } if *cell == GridCell::new(2, 0))));
    assert!(!events.borrow().iter().any(|event| matches!(event, GridEvent::SetCells(_))));
}

#[test]
fn the_cell_menu_offers_no_set_items_for_a_cell_that_cannot_change() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_on_screen(&mut cx);
    cx.simulate_mouse_down(target, MouseButton::Right, Modifiers::none());
    let (copies_range, editable_cell, clicked_value) = grid.read_with(cx, |grid, _| {
        let state = MenuState::new(grid);
        (state.copies_range, state.editable_cell, state.clicked_value)
    });
    assert!(!copies_range);
    assert_eq!(editable_cell, None);
    assert_eq!(clicked_value.as_deref(), Some("1"));
}

#[test]
fn tab_while_editing_edits_the_next_cell() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_showing(editable_sample(), &mut cx);
    cx.simulate_click(target, Modifiers::none());
    cx.simulate_keystrokes("enter");
    assert_eq!(editing_cell(&grid, cx), Some(GridCell::new(1, 0)));
    cx.simulate_keystrokes("tab");
    assert_eq!(editing_cell(&grid, cx), Some(GridCell::new(1, 1)));
    assert!(editor_has_focus(&grid, cx));
    assert_eq!(editor_text(&grid, cx), "name 1");
}

#[test]
fn return_after_a_command_click_edits_the_clicked_column() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_showing(editable_sample(), &mut cx);
    cx.simulate_click(target, Modifiers::command());
    cx.simulate_keystrokes("enter");
    assert_eq!(editing_cell(&grid, cx), Some(GridCell::new(1, 0)));
}

#[test]
fn return_with_rows_picked_apart_edits_the_last_clicked_cell() {
    let mut cx = TestAppContext::single();
    let (grid, cx, target) = grid_showing(editable_sample(), &mut cx);
    cx.simulate_click(target, Modifiers::command());
    let third = offset(&grid, cx, target, 2., 1);
    cx.simulate_click(third, Modifiers::command());
    assert_eq!(grid.read_with(cx, |grid, _| grid.selection.range()), None, "rows 1 and 3 are picked apart");
    cx.simulate_keystrokes("enter");
    assert_eq!(editing_cell(&grid, cx), Some(GridCell::new(3, 1)));
}

/// The faults of the grounds at `checked` of a grid showing `data`, with the find bar open and a cell selected, in a
/// window whose grounds are at `opacity`.
fn ground_faults(data: GridData, opacity: f32, checked: f32, cx: &mut TestAppContext) -> crate::theme::ground_checks::GroundFaults {
    cx.update(|cx| {
        gpui_kit::component::init(cx);
        cx.bind_keys(key_bindings());
        cx.set_global(Settings { window_opacity: opacity, ..Settings::default() });
    });
    let (grid, cx) = cx.add_window_view(|window, cx| DataGrid::new(window, cx));
    grid.update(cx, |grid, cx| grid.set_data(data, true, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let target = grid.read_with(cx, |grid, _| {
        let body = grid.body_bounds.get();
        point(body.origin.x + px(grid.frame.row_number_width + 10.), body.origin.y + px(grid.frame.row_height * 0.5))
    });
    cx.simulate_click(target, Modifiers::none());
    cx.update(|window, cx| grid.update(cx, |grid, cx| grid.show_find(window, cx)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, _| crate::theme::ground_checks::faults(window, checked))
}

#[test]
fn a_see_through_grid_paints_one_ground_at_every_point() {
    let mut data = editable_sample();
    if let Some(overlay) = data.snapshot.overlay.as_mut() {
        overlay.row_states[2] = GridRowState::Inserted;
        overlay.row_states[3] = GridRowState::Deleted;
    }
    let mut cx = TestAppContext::single();
    let faults = ground_faults(data, 0.8, 0.8, &mut cx);
    assert!(faults.grounds > 0, "the grid paints no see-through ground");
    assert!(faults.is_empty(), "{}", faults.summary());
}

#[test]
fn an_opaque_grid_paints_no_see_through_ground() {
    let mut cx = TestAppContext::single();
    let faults = ground_faults(editable_sample(), 1., 0.8, &mut cx);
    assert_eq!(faults.grounds, 0, "{}", faults.summary());
}

#[test]
fn a_see_through_grid_scrolled_past_its_rows_leaves_no_point_bare() {
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::component::init(cx);
        cx.bind_keys(key_bindings());
        cx.set_global(Settings { window_opacity: 0.8, ..Settings::default() });
    });
    let (grid, cx) = cx.add_window_view(|window, cx| DataGrid::new(window, cx));
    grid.update(cx, |grid, cx| grid.set_data(sample(), true, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let inside = grid.read_with(cx, |grid, _| grid.body_bounds.get().center());
    cx.simulate_mouse_move(inside, None, Modifiers::none());
    cx.simulate_event(ScrollEvent { position: inside, delta: ScrollDelta::Lines(point(0., 6.)), ..Default::default() });
    let faults = cx.update(|window, _| crate::theme::ground_checks::faults(window, 0.8));
    assert!(faults.is_empty(), "{}", faults.summary());
}
