mod table_actions;

use std::collections::{BTreeSet, HashSet};

use juiz_core::{DatabaseKind, SchemaObject, SchemaObjectKind};
use juiz_store::SafeMode;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::assets::icon;
use crate::commands::{Dump, ReloadSchema, ShowProcessList};
use crate::i18n::tr;
use crate::shell::chrome::{Trigger, up_down_chevrons};
use crate::theme::{ground_palette, palette};
use crate::workspace::{Workspace, format_count};

/// Width of the sidebar.
pub const SIDEBAR_WIDTH: Pixels = px(228.);
/// The narrowest and widest the sidebar is dragged to.
pub const SIDEBAR_WIDTH_RANGE: std::ops::Range<Pixels> = px(200.)..px(360.);

/// The sidebar: the database and schema menu, the filter, and the schema's objects.
/// Tables are always listed; views, functions and procedures start collapsed with their counts.
pub struct SidebarView {
    workspace: Entity<Workspace>,
    search: Entity<InputState>,
    expanded: HashSet<SchemaObjectKind>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// Whether the next drawing scrolls the list to the selected object, after an arrow key moved the selection.
    reveal_selected: bool,
    _subscriptions: Vec<Subscription>,
}

/// One section of the object list: its header, its rows, and which row is the selected object.
struct Section<T> {
    header: T,
    rows: Vec<T>,
    selected_row: Option<usize>,
}

/// The scrolling list of section headers and object rows. `scroll` scrolls it to an item by its index in `items`.
fn object_list(scroll: &ScrollHandle, items: Vec<AnyElement>) -> Stateful<Div> {
    div().id("sidebar-objects").flex_1().min_h_0().overflow_y_scroll().track_scroll(scroll).px(px(6.)).pb(px(12.)).children(items)
}

/// The sections' headers and rows in list order, and the list index of the selected object's row.
fn list_items<T>(sections: Vec<Section<T>>) -> (Vec<T>, Option<usize>) {
    let mut items = Vec::new();
    let mut selected = None;
    for section in sections {
        items.push(section.header);
        if let Some(row) = section.selected_row {
            selected = Some(items.len() + row);
        }
        items.extend(section.rows);
    }
    (items, selected)
}

/// The objects in list order, with pinned tables moved to the top. Only tables are pinned.
fn pinned_first<'a>(kind: SchemaObjectKind, objects: Vec<&'a SchemaObject>, pinned: &BTreeSet<String>) -> Vec<&'a SchemaObject> {
    if kind != SchemaObjectKind::Table {
        return objects;
    }
    let (mut first, rest): (Vec<&SchemaObject>, Vec<&SchemaObject>) = objects.into_iter().partition(|object| pinned.contains(&object.name));
    first.extend(rest);
    first
}

/// The menu of a table in the list: pin or unpin it, rename it, or drop it. Renaming and dropping are off on
/// read-only connections.
fn table_menu(menu: PopupMenu, workspace: &Entity<Workspace>, object: &SchemaObject, is_pinned: bool, is_read_only: bool) -> PopupMenu {
    let pinning = workspace.clone();
    let pinned_name = object.name.clone();
    let renaming = (workspace.clone(), object.clone());
    let dropping = (workspace.clone(), object.clone());
    menu.item(PopupMenuItem::new(if is_pinned { tr("Unpin") } else { tr("Pin") }).on_click(move |_, _, cx| {
        pinning.update(cx, |workspace, cx| workspace.set_pinned(&pinned_name, !is_pinned, cx));
    }))
    .separator()
    .item(PopupMenuItem::new(tr("Rename")).disabled(is_read_only).on_click(move |_, window, cx| {
        let (workspace, object) = renaming.clone();
        table_actions::open_rename(workspace, object, window, cx);
    }))
    .item(PopupMenuItem::new(tr("Delete")).disabled(is_read_only).on_click(move |_, window, cx| {
        let (workspace, object) = dropping.clone();
        table_actions::open_drop(workspace, object, window, cx);
    }))
}

fn section_title(kind: SchemaObjectKind) -> SharedString {
    match kind {
        SchemaObjectKind::Table => tr("Tables"),
        SchemaObjectKind::View => tr("Views"),
        SchemaObjectKind::Function => tr("Functions"),
        SchemaObjectKind::Procedure => tr("Procedures"),
    }
}

fn kind_icon(kind: SchemaObjectKind) -> &'static str {
    match kind {
        SchemaObjectKind::Table => "table-2",
        SchemaObjectKind::View => "eye",
        SchemaObjectKind::Function => "braces",
        SchemaObjectKind::Procedure => "settings",
    }
}

impl SidebarView {
    pub fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Filter")));
        let subscriptions = vec![
            cx.observe(&workspace, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = search.read(cx).value().to_string();
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.object_search = text;
                        cx.notify();
                    });
                }
            }),
        ];
        Self { workspace, search, expanded: HashSet::from([SchemaObjectKind::Table]), focus: cx.focus_handle(), scroll: ScrollHandle::new(), reveal_selected: false, _subscriptions: subscriptions }
    }

    fn is_expanded(&self, kind: SchemaObjectKind, is_filtering: bool, visible: usize) -> bool {
        kind == SchemaObjectKind::Table || self.expanded.contains(&kind) || (is_filtering && visible > 0)
    }

    /// The objects in the order the list shows them, for arrow-key moves.
    fn visible_order(&self, cx: &App) -> Vec<String> {
        let workspace = self.workspace.read(cx);
        let is_filtering = !workspace.object_search.trim().is_empty();
        let pinned = workspace.pinned_tables(cx);
        SchemaObjectKind::ALL
            .iter()
            .flat_map(|kind| {
                let objects = pinned_first(*kind, workspace.visible_objects(*kind), &pinned);
                if self.is_expanded(*kind, is_filtering, objects.len()) { objects.into_iter().map(SchemaObject::id).collect() } else { Vec::new() }
            })
            .collect()
    }

    fn move_selection(&mut self, step: isize, cx: &mut Context<Self>) {
        let order = self.visible_order(cx);
        if order.is_empty() {
            return;
        }
        let current = self.workspace.read(cx).selected_object_id.as_ref().and_then(|id| order.iter().position(|candidate| candidate == id));
        let next = match current {
            Some(index) => (index as isize + step).clamp(0, order.len() as isize - 1) as usize,
            None if step > 0 => 0,
            None => order.len() - 1,
        };
        let id = order[next].clone();
        self.reveal_selected = true;
        self.workspace.update(cx, |workspace, cx| workspace.open_object(id, cx));
        cx.notify();
    }

    fn database_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.read(cx);
        let database = workspace.current_database().map(str::to_string).unwrap_or_else(|| tr("Loading…").to_string());
        let title = match (workspace.kind(), workspace.current_schema()) {
            (DatabaseKind::PostgreSql, Some(schema)) => format!("{database} / {schema}"),
            _ => database,
        };
        let entity = self.workspace.clone();
        let colors = palette(cx);
        Trigger::new("database-menu")
            .flex()
            .items_center()
            .gap(px(6.))
            .w_full()
            .h(px(22.))
            .px(px(10.))
            .rounded(px(5.))
            .bg(colors.button)
            .shadow(vec![BoxShadow::new(px(0.), px(0.), hsla(0., 0., 0., 0.16)).spread_radius(px(0.5)).inset()])
            .active(|button| button.opacity(0.75))
            .text_size(px(12.))
            .text_color(colors.label)
            .tooltip(|window, cx| tooltip::Tooltip::new(tr("Switch the database or schema, reload the schema, and more")).build(window, cx))
            .child(Icon::new(IconName::Frame).path(icon("database")).size(px(13.)).text_color(colors.secondary))
            .child(div().min_w_0().overflow_hidden().text_ellipsis_middle().whitespace_nowrap().child(title))
            .child(div().flex_1().min_w(px(4.)))
            .child(up_down_chevrons(cx))
            .dropdown_menu(move |menu, _, cx| {
                let workspace = entity.read(cx);
                let mut menu = menu.scrollable(true).max_h(px(480.)).label(tr("Databases"));
                for database in workspace.databases().to_vec() {
                    let target = entity.clone();
                    let checked = workspace.current_database() == Some(database.as_str());
                    let name = database.clone();
                    menu = menu.item(PopupMenuItem::new(database).checked(checked).on_click(move |_, _, cx| {
                        let name = name.clone();
                        target.update(cx, |workspace, cx| workspace.select_database(name, cx));
                    }));
                }
                if workspace.kind() == DatabaseKind::PostgreSql {
                    menu = menu.separator().label(tr("Schemas"));
                    for schema in workspace.schemas().to_vec() {
                        let target = entity.clone();
                        let checked = workspace.current_schema() == Some(schema.as_str());
                        let name = schema.clone();
                        menu = menu.item(PopupMenuItem::new(schema).checked(checked).on_click(move |_, _, cx| {
                            let name = name.clone();
                            target.update(cx, |workspace, cx| workspace.select_schema(name, cx));
                        }));
                    }
                }
                menu.separator()
                    .menu(tr("Reload Schema"), Box::new(ReloadSchema))
                    .menu(tr("Process List"), Box::new(ShowProcessList))
                    .menu(tr("Dump and Restore"), Box::new(Dump))
            })
    }

    fn search_field(&self, cx: &App) -> impl IntoElement {
        let colors = palette(cx);
        Styled::h(
            Input::new(&self.search).bg(crate::theme::palette(cx).content)
                .small()
                .cleanable(true)
                .bordered(false)
                .prefix(Icon::new(IconName::Search).size(px(12.)).text_color(colors.tertiary)),
            px(22.),
        )
        .px(px(7.))
        .gap(px(5.))
        .rounded(px(5.))
        .bg(colors.content)
        .border_1()
        .border_color(colors.separator)
        .text_size(px(12.))
    }

    fn section(&self, kind: SchemaObjectKind, cx: &mut Context<Self>) -> Option<Section<AnyElement>> {
        let colors = palette(cx);
        let workspace = self.workspace.read(cx);
        let is_filtering = !workspace.object_search.trim().is_empty();
        let all = workspace.objects().iter().filter(|object| object.kind == kind).count();
        if kind != SchemaObjectKind::Table && all == 0 {
            return None;
        }
        let pinned = workspace.pinned_tables(cx);
        let objects: Vec<SchemaObject> = pinned_first(kind, workspace.visible_objects(kind), &pinned).into_iter().cloned().collect();
        let expanded = self.is_expanded(kind, is_filtering, objects.len());
        let selected = workspace.selected_object_id.clone();
        let is_read_only = workspace.safe_mode() == SafeMode::ReadOnly;
        let collapsible = kind != SchemaObjectKind::Table;
        let header = div().id(SharedString::from(format!("section-{}", kind.raw_value()))).flex().items_center().gap(px(4.)).h(px(24.)).px(px(6.)).text_color(colors.secondary);
        let title = div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(section_title(kind));
        let header = if collapsible {
            header
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.expanded.remove(&kind) {
                        this.expanded.insert(kind);
                    }
                    cx.notify();
                }))
                .child(div().flex().flex_none().justify_center().w(px(12.)).child(Icon::new(if expanded { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(10.))))
                .child(title.text_size(px(13.)))
        } else {
            header.child(title.text_size(px(12.)).font_weight(FontWeight::SEMIBOLD))
        };
        let header = header.child(
            div().flex_none().whitespace_nowrap().text_size(px(12.)).font_features(FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))).child(format_count(objects.len() as i64)),
        );
        let selected_row = if expanded { objects.iter().position(|object| selected.as_deref() == Some(object.id().as_str())) } else { None };
        let rows: Vec<AnyElement> = if expanded {
            objects
                .into_iter()
                .map(|object| {
                    let id = object.id();
                    let is_selected = selected.as_deref() == Some(id.as_str());
                    let opening = id.clone();
                    let name: SharedString = object.name.clone().into();
                    let tip = name.clone();
                    let is_pinned = kind == SchemaObjectKind::Table && pinned.contains(&object.name);
                    let row = div()
                        .id(SharedString::from(id.clone()))
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .px(px(6.))
                        .h(px(24.))
                        .rounded(px(4.))
                        .when(is_selected, |row| row.bg(colors.selection))
                        .tooltip(move |window, cx| tooltip::Tooltip::new(tip.clone()).build(window, cx))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.focus.focus(window, cx);
                            let id = opening.clone();
                            this.workspace.update(cx, |workspace, cx| workspace.open_object(id, cx));
                        }))
                        .child(Icon::new(IconName::Frame).path(icon(kind_icon(kind))).size(px(14.)).text_color(if is_selected { colors.selection_text } else { colors.accent }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis_middle()
                                .whitespace_nowrap()
                                .text_size(px(13.))
                                .font_weight(if is_selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                .text_color(if is_selected { colors.selection_text } else { colors.label })
                                .child(name),
                        )
                        .when(is_pinned, |row| {
                            row.child(Icon::new(IconName::Frame).path(icon("pin")).size(px(11.)).flex_none().text_color(if is_selected { colors.selection_text } else { colors.tertiary }))
                        });
                    if kind == SchemaObjectKind::Table {
                        let workspace = self.workspace.clone();
                        row.context_menu(move |menu, _, _| table_menu(menu, &workspace, &object, is_pinned, is_read_only)).into_any_element()
                    } else {
                        row.into_any_element()
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        Some(Section { header: div().pt(px(if collapsible { 8. } else { 4. })).child(header).into_any_element(), rows, selected_row })
    }
}

impl Focusable for SidebarView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SidebarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ground = ground_palette(cx).window;
        let sections: Vec<Section<AnyElement>> = SchemaObjectKind::ALL.iter().filter_map(|kind| self.section(*kind, cx)).collect();
        let (items, selected) = list_items(sections);
        if let Some(index) = selected.filter(|_| self.reveal_selected) {
            self.scroll.scroll_to_item(index);
        }
        self.reveal_selected = false;
        div()
            .key_context("Sidebar")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| match event.keystroke.key.as_str() {
                "up" => {
                    this.move_selection(-1, cx);
                    cx.stop_propagation();
                }
                "down" => {
                    this.move_selection(1, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(ground)
            .child(div().flex().flex_col().flex_none().gap(px(6.)).px(px(10.)).pt(px(8.)).pb(px(6.)).child(self.database_menu(cx)).child(self.search_field(cx)))
            .child(object_list(&self.scroll, items))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use juiz_core::{SchemaObject, SchemaObjectKind};

    use super::{Section, list_items, pinned_first};

    #[test]
    fn list_items_put_each_header_before_its_rows_and_find_the_selected_row() {
        let sections = vec![
            Section { header: "Tables", rows: vec!["a", "b", "c"], selected_row: None },
            Section { header: "Views", rows: vec![], selected_row: None },
            Section { header: "Functions", rows: vec!["f", "g"], selected_row: Some(1) },
        ];
        let (items, selected) = list_items(sections);
        assert_eq!(items, vec!["Tables", "a", "b", "c", "Views", "Functions", "f", "g"]);
        assert_eq!(selected, Some(7));
        assert_eq!(items[7], "g");
    }

    #[test]
    fn pinned_tables_come_first_in_list_order_and_other_kinds_stay_as_they_are() {
        let objects: Vec<SchemaObject> = ["a", "b", "c", "d"].iter().map(|name| SchemaObject::new(*name, SchemaObjectKind::Table, "app")).collect();
        let pinned = BTreeSet::from(["d".to_string(), "b".to_string(), "gone".to_string()]);
        let names = |kind| pinned_first(kind, objects.iter().collect(), &pinned).into_iter().map(|object| object.name.as_str()).collect::<Vec<_>>();

        assert_eq!(names(SchemaObjectKind::Table), ["b", "d", "a", "c"]);
        assert_eq!(names(SchemaObjectKind::View), ["a", "b", "c", "d"]);
        assert_eq!(pinned_first(SchemaObjectKind::Table, objects.iter().collect(), &BTreeSet::new()).len(), 4);
    }

    #[test]
    fn list_items_find_no_row_when_nothing_is_selected() {
        let (items, selected) = list_items(vec![Section { header: "Tables", rows: vec!["a"], selected_row: None }]);
        assert_eq!(items, vec!["Tables", "a"]);
        assert_eq!(selected, None);
    }
}

#[cfg(all(test, feature = "snapshot"))]
mod interaction_tests {
    use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Render, ScrollHandle, Styled, TestAppContext, Window, div, px};

    use super::object_list;

    struct List {
        scroll: ScrollHandle,
    }

    impl Render for List {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let items: Vec<AnyElement> = (0..30).map(|row| div().h(px(24.)).child(format!("row {row}")).into_any_element()).collect();
            div().flex().flex_col().h(px(120.)).child(object_list(&self.scroll, items))
        }
    }

    #[test]
    fn scrolling_to_a_row_below_the_visible_ones_brings_it_into_view() {
        let mut cx = TestAppContext::single();
        let (list, cx) = cx.add_window_view(|_, _| List { scroll: ScrollHandle::new() });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let scroll = list.read_with(cx, |list, _| list.scroll.clone());
        let viewport = scroll.bounds();
        let row = scroll.bounds_for_item(20).expect("the row is laid out");
        assert!(row.bottom() > viewport.bottom());
        scroll.scroll_to_item(20);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let offset = scroll.offset();
        assert!(offset.y < px(0.));
        assert!(row.top() + offset.y >= viewport.top() && row.bottom() + offset.y <= viewport.bottom());
    }
}
