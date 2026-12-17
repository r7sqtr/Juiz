use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use juiz_core::CellValue;
use juiz_core::change_set::EditedValue;
use juiz_core::json_document::{JsonNode, pretty_text};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{WindowExt as _, *};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::connections::appearance::{default_button, push_button};
use crate::i18n::{tr, trf};
use crate::table_view::caption;
use crate::table_view::controls::{link_button, push_button as bar_push_button, segmented, system_green, system_purple, system_red, tooltip as tooltip_on};
use crate::table_editor::GridCell;
use crate::theme::{CODE_FONT, ground_palette, palette};
use crate::workspace::format_count;

const MAXIMUM_BINARY_BYTES: usize = 4_096;

/// One column of the row shown in the inspector.
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedField {
    pub index: usize,
    pub name: String,
    pub type_name: String,
    pub value: CellValue,
    /// Where the value is in the grid, so an edit can be applied to it.
    pub cell: Option<GridCell>,
    pub is_editable: bool,
}

impl InspectedField {
    /// JSON-typed columns (also when NULL, if they can be edited), and text that looks like a JSON object or array.
    pub fn can_show_json(&self) -> bool {
        if self.value.is_null() {
            return self.is_editable && is_json_type(&self.type_name);
        }
        looks_like_json(&self.value, &self.type_name)
    }
}

/// A JSON value laid out for reading, by its field's index. `None` when the field does not hold JSON.
fn formatted_json(field: &InspectedField) -> Option<(usize, SharedString)> {
    let text = field.value.text().filter(|_| field.can_show_json())?;
    Some((field.index, pretty_text(&text).into_owned().into()))
}

fn is_json_type(type_name: &str) -> bool {
    type_name.to_lowercase().contains("json")
}

/// Whether a value should open in the JSON viewer.
pub fn looks_like_json(value: &CellValue, type_name: &str) -> bool {
    let Some(text) = value.text() else {
        return false;
    };
    if is_json_type(type_name) {
        return true;
    }
    let trimmed = text.trim();
    (trimmed.starts_with('{') && trimmed.ends_with('}')) || (trimmed.starts_with('[') && trimmed.ends_with(']'))
}

/// Bytes as `0x…` hex, cut after 4,096 bytes.
pub fn hex_text(data: &[u8]) -> String {
    let shown: String = data.iter().take(MAXIMUM_BINARY_BYTES).map(|byte| format!("{byte:02X}")).collect();
    if data.len() > MAXIMUM_BINARY_BYTES { format!("0x{shown}… {}", trf("(%@ bytes)", &[&format_count(data.len() as i64)])) } else { format!("0x{shown}") }
}

/// What the inspector shows: the selected row's title, a subtitle such as the table and key, and its fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InspectorContent {
    pub title: String,
    pub subtitle: Option<String>,
    pub fields: Vec<InspectedField>,
    /// The field "Edit" opens: the focused cell's column when it can be edited, otherwise the first editable field.
    pub edit_target: Option<usize>,
}

/// Something the user did in the inspector that the grid's owner applies.
#[derive(Clone, Debug)]
pub enum InspectorEvent {
    Edit { cell: GridCell, value: EditedValue },
}

/// The inspector: every column of the selected row, with long values shown in full.
pub struct InspectorView {
    content: Option<InspectorContent>,
    formatted_json: HashMap<usize, SharedString>,
    scroll: ScrollHandle,
    is_production: bool,
}

impl EventEmitter<InspectorEvent> for InspectorView {}

impl InspectorView {
    pub fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        Self { content: None, formatted_json: HashMap::new(), scroll: ScrollHandle::new(), is_production: false }
    }

    /// Whether the workspace's connection is production, which puts the production band on the JSON viewer.
    pub fn set_production(&mut self, is_production: bool) {
        self.is_production = is_production;
    }

    /// Shows a row, or the empty state for `None`.
    pub fn set_content(&mut self, content: Option<InspectorContent>, cx: &mut Context<Self>) {
        if self.content != content {
            self.formatted_json = content.iter().flat_map(|content| &content.fields).filter_map(formatted_json).collect();
            self.content = content;
            cx.notify();
        }
    }

    fn open_editor(&self, field: InspectedField, window: &mut Window, cx: &mut Context<Self>) {
        let inspector = cx.entity().downgrade();
        open_field_editor(field, window, cx, move |cell, value, cx| {
            let _ = inspector.update(cx, |_, cx| cx.emit(InspectorEvent::Edit { cell, value }));
        });
    }

    fn open_json(&self, field: InspectedField, window: &mut Window, cx: &mut Context<Self>) {
        let inspector = cx.entity().downgrade();
        open_json_viewer(field, self.is_production, window, cx, move |cell, value, cx| {
            let _ = inspector.update(cx, |_, cx| cx.emit(InspectorEvent::Edit { cell, value }));
        });
    }

    fn value_element(&self, field: &InspectedField, cx: &App) -> AnyElement {
        let colors = palette(cx);
        match &field.value {
            CellValue::Null => div().text_size(px(12.)).italic().text_color(colors.secondary).child("NULL").into_any_element(),
            CellValue::Text(text) if text.is_empty() => div().text_size(px(12.)).text_color(colors.secondary).child(tr("(empty)")).into_any_element(),
            CellValue::Text(text) if field.can_show_json() => {
                let shown = self.formatted_json.get(&field.index).cloned().unwrap_or_else(|| text.clone().into());
                div().text_size(px(12.)).line_height(px(16.)).font_family(CODE_FONT).whitespace_normal().child(shown).into_any_element()
            }
            CellValue::Text(text) => div().text_size(px(12.)).line_height(px(16.)).whitespace_normal().child(text.clone()).into_any_element(),
            CellValue::Binary(data) => div().text_size(px(12.)).font_family(CODE_FONT).text_color(system_purple(cx)).whitespace_normal().child(hex_text(data)).into_any_element(),
        }
    }
}

impl Render for InspectorView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let Some(content) = self.content.clone() else {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p(px(24.))
                .bg(ground_palette(cx).content)
                .child(Icon::new(IconName::PanelRight).size(px(28.)).text_color(colors.tertiary))
                .child(div().text_center().text_size(px(13.)).text_color(colors.secondary).child(tr("Select a row to see all of its values.")))
                .into_any_element();
        };
        let edit_target = content.edit_target.and_then(|index| content.fields.iter().find(|field| field.index == index)).cloned();
        let json_fields: Vec<InspectedField> = content.fields.iter().filter(|field| field.can_show_json()).cloned().collect();
        let rows: Vec<AnyElement> = content
            .fields
            .iter()
            .map(|field| {
                let menu_field = field.clone();
                let inspector = cx.entity().downgrade();
                let type_name: SharedString = field.type_name.clone().into();
                div()
                    .id(("field", field.index))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(colors.separator)
                    .child(
                        div()
                            .id(("field-name", field.index))
                            .text_size(px(12.))
                            .text_color(colors.secondary)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(field.name.clone())
                            .when(!type_name.is_empty(), |name| name.tooltip(move |window, cx| Tooltip::new(type_name.clone()).build(window, cx))),
                    )
                    .child(self.value_element(field, cx))
                    .context_menu(move |menu, _, _| {
                        let mut menu = menu;
                        if menu_field.is_editable {
                            let field = menu_field.clone();
                            let inspector = inspector.clone();
                            menu = menu.item(PopupMenuItem::new(tr("Edit")).on_click(move |_, window, cx| {
                                let field = field.clone();
                                let _ = inspector.update(cx, |inspector, cx| inspector.open_editor(field, window, cx));
                            }));
                        }
                        if menu_field.can_show_json() {
                            let field = menu_field.clone();
                            let inspector = inspector.clone();
                            menu = menu.item(PopupMenuItem::new(tr("View as JSON")).on_click(move |_, window, cx| {
                                let field = field.clone();
                                let _ = inspector.update(cx, |inspector, cx| inspector.open_json(field, window, cx));
                            }));
                        }
                        let text = menu_field.value.display_string();
                        menu.item(PopupMenuItem::new(tr("Copy Value")).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))))
                    })
                    .into_any_element()
            })
            .collect();
        let json_links: Vec<AnyElement> = json_fields
            .into_iter()
            .map(|field| {
                let label = trf("View %@ as JSON", &[&field.name]);
                div()
                    .flex()
                    .mt(px(10.))
                    .child(link_button(("json-link", field.index), label, None, cx.listener(move |this, _, window, cx| this.open_json(field.clone(), window, cx)), cx))
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(ground_palette(cx).window)
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(13.)).line_height(px(16.)).font_weight(FontWeight::SEMIBOLD).child(content.title.clone()))
                            .when_some(content.subtitle.clone(), |header, subtitle| {
                                header.child(div().mt(px(2.)).text_size(px(12.)).text_color(colors.secondary).overflow_hidden().text_ellipsis_middle().whitespace_nowrap().child(subtitle))
                            }),
                    )
                    .when_some(edit_target, |header, field| {
                        let tooltip = trf("Edit %@", &[&field.name]);
                        header.child(tooltip_on(bar_push_button("edit-field", cx), tooltip).child(tr("Edit")).on_click(cx.listener(move |this, _, window, cx| this.open_editor(field.clone(), window, cx))))
                    }),
            )
            .child(div().id("inspector-fields").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.scroll).px(px(14.)).pb_4().children(rows).children(json_links))
            .into_any_element()
    }
}

/// The text the value editor starts with.
fn editable_text(value: &CellValue) -> String {
    value.text().unwrap_or_default()
}

/// Opens a dialog that edits one value in full, including line breaks and NULL. `apply` receives the new value.
pub fn open_field_editor(field: InspectedField, window: &mut Window, cx: &mut App, apply: impl Fn(GridCell, EditedValue, &mut App) + 'static) {
    let Some(cell) = field.cell else {
        return;
    };
    let text = cx.new(|cx| {
        let mut state = TextareaState::new(window, cx).rows(12);
        state.set_value(editable_text(&field.value), window, cx);
        state
    });
    let starts_null = field.value.is_null();
    let is_null = cx.new(|_| starts_null);
    let content_focus = cx.focus_handle();
    let save: Rc<dyn Fn(&mut Window, &mut App)> = {
        let text = text.clone();
        let is_null = is_null.clone();
        Rc::new(move |window, cx| {
            let value = if *is_null.read(cx) { EditedValue::Null } else { EditedValue::Text(text.read(cx).value().to_string()) };
            apply(cell, value, cx);
            window.close_dialog(cx);
        })
    };
    let focused_text = text.clone();
    let focused_content = content_focus.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let colors = palette(cx);
        let null = *is_null.read(cx);
        let toggle = is_null.clone();
        let save_on_key = save.clone();
        let save_on_click = save.clone();
        dialog.w(px(560.)).p(px(20.)).close_button(false).overlay_closable(false).on_ok(|_, _, _| false).child(
            div()
                .track_focus(&content_focus)
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if is_command_return(&event.keystroke, cx) {
                        cx.stop_propagation();
                        save_on_key(window, cx);
                    }
                })
                .flex()
                .flex_col()
                .gap(px(12.))
                .h(px(340.))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(8.))
                        .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(tr("Edit Value")))
                        .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child(field.name.clone()))
                        .child(div().text_size(px(12.)).font_family(CODE_FONT).text_color(colors.secondary).child(field.type_name.clone()))
                        .child(div().flex_1())
                        .child(Checkbox::new("set-null").label(tr("Set to NULL")).checked(null).on_click(move |checked, _, cx| {
                            let checked = *checked;
                            toggle.update(cx, |value, cx| {
                                *value = checked;
                                cx.notify();
                            });
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .p(px(6.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(colors.separator)
                        .bg(colors.content)
                        .when(null, |area| area.opacity(0.4))
                        .child(Textarea::new(&text).appearance(false).disabled(null).font_family(CODE_FONT).text_size(px(13.)).h_full()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().text_size(px(12.)).text_color(colors.secondary).child(tr("The change is kept until you commit.")))
                        .child(div().flex_1())
                        .child(push_button("value-cancel").child(caption(tr("Cancel"))).on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(default_button("value-apply").child(caption(tr("Apply"))).tooltip(tr("Apply (⌘↩)")).on_click(move |_, window, cx| save_on_click(window, cx))),
                ),
        )
    });
    if starts_null {
        focused_content.focus(window, cx);
    } else {
        focused_text.update(cx, |text, cx| text.focus(window, cx));
    }
}

/// Whether a keystroke is ⌘↩, which applies the value and JSON editors as their Apply buttons do.
fn is_command_return(keystroke: &Keystroke, cx: &App) -> bool {
    keystroke.key == "enter" && keystroke.modifiers == Modifiers::secondary_key(cx)
}

/// The JSON viewer's parse result for the current text.
struct JsonViewerState {
    tree_mode: bool,
    parsed: Result<JsonNode, String>,
    save_compact: bool,
    collapsed: HashSet<String>,
    text: Entity<TextareaState>,
    _subscription: Subscription,
}

fn parse(text: &str) -> Result<JsonNode, String> {
    JsonNode::parse(text).map_err(|error| trf("%@ (line %lld, column %lld)", &[&error.message, &error.line, &error.column]).to_string())
}

fn tree_rows(node: &JsonNode, path: &str, label: &str, depth: usize, state: &JsonViewerState, viewer: &Entity<JsonViewerState>, rows: &mut Vec<AnyElement>, cx: &App) {
    let colors = palette(cx);
    let children = node.children();
    let is_open = !state.collapsed.contains(path);
    let toggling_path = path.to_string();
    let toggling = viewer.clone();
    let disclosure = children.as_ref().map(|_| Icon::new(if is_open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)));
    rows.push(
        div()
            .id(SharedString::from(format!("json-{path}")))
            .flex()
            .items_start()
            .gap(px(4.))
            .min_h(px(24.))
            .py(px(4.))
            .pr(px(8.))
            .pl(px(8. + depth as f32 * 16.))
            .text_size(px(13.))
            .line_height(px(16.))
            .font_family(CODE_FONT)
            .when(children.is_some(), |row| {
                row.cursor_pointer().on_click(move |_, _, cx| {
                    let path = toggling_path.clone();
                    toggling.update(cx, |state, cx| {
                        if !state.collapsed.remove(&path) {
                            state.collapsed.insert(path);
                        }
                        cx.notify();
                    });
                })
            })
            .child(div().flex().flex_none().items_center().justify_center().w(px(12.)).h(px(16.)).text_color(colors.secondary).children(disclosure))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .flex_1()
                    .min_w_0()
                    .child(div().flex_none().whitespace_nowrap().font_weight(FontWeight::SEMIBOLD).child(label.to_string()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .line_clamp(3)
                            .text_ellipsis()
                            .text_color(if children.is_none() { colors.label } else { colors.secondary })
                            .child(node.summary()),
                    ),
            )
            .into_any_element(),
    );
    if let Some(children) = children
        && is_open
    {
        for (offset, (child_label, child)) in children.into_iter().enumerate() {
            tree_rows(child, &format!("{path}/{offset}"), &child_label, depth + 1, state, viewer, rows, cx);
        }
    }
}

/// Shows a JSON value as a tree or as formatted text, and edits it with validation when the field is editable. The
/// 3-point production band goes on top when the connection `is_production`.
pub fn open_json_viewer(field: InspectedField, is_production: bool, window: &mut Window, cx: &mut App, apply: impl Fn(GridCell, EditedValue, &mut App) + 'static) {
    let original = field.value.text().unwrap_or_else(|| if field.value.is_null() { "{}".into() } else { String::new() });
    let parsed = parse(&original);
    let shown = parsed.as_ref().map(JsonNode::pretty_printed).unwrap_or_else(|_| original.clone());
    let text = cx.new(|cx| {
        let mut state = TextareaState::new(window, cx).rows(18);
        state.set_value(shown, window, cx);
        state
    });
    let viewer = cx.new(|cx| {
        let subscription = cx.subscribe(&text, |state: &mut JsonViewerState, text, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                state.parsed = parse(&text.read(cx).value());
                cx.notify();
            }
        });
        JsonViewerState { tree_mode: parsed.is_ok(), parsed, save_compact: !original.contains('\n'), collapsed: HashSet::new(), text: text.clone(), _subscription: subscription }
    });
    let editable = field.is_editable && field.cell.is_some();
    let save: Rc<dyn Fn(&mut Window, &mut App)> = {
        let viewer = viewer.clone();
        let cell = field.cell;
        Rc::new(move |window, cx| {
            let state = viewer.read(cx);
            let Ok(node) = &state.parsed else {
                return;
            };
            let text = if state.save_compact { node.compact() } else { state.text.read(cx).value().to_string() };
            if let Some(cell) = cell {
                apply(cell, EditedValue::Text(text), cx);
            }
            window.close_dialog(cx);
        })
    };
    let content_focus = cx.focus_handle();
    let focused_content = content_focus.clone();
    let opens_in_text = viewer.read(cx).parsed.is_err();
    window.open_dialog(cx, move |dialog, _, cx| {
        let colors = palette(cx);
        let state = viewer.read(cx);
        let body: AnyElement = if state.tree_mode {
            match &state.parsed {
                Ok(node) => {
                    let mut rows = Vec::new();
                    match node.children() {
                        Some(children) => {
                            for (offset, (label, child)) in children.into_iter().enumerate() {
                                tree_rows(child, &format!("$/{offset}"), &label, 0, state, &viewer, &mut rows, cx);
                            }
                        }
                        None => tree_rows(node, "$", "value", 0, state, &viewer, &mut rows, cx),
                    }
                    div().id("json-tree").flex_1().min_h_0().overflow_y_scroll().py(px(4.)).border_1().border_color(colors.separator).bg(colors.content).children(rows).into_any_element()
                }
                Err(_) => div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(Icon::new(IconName::TriangleAlert).size(px(36.)).text_color(colors.secondary))
                    .child(div().text_size(px(17.)).font_weight(FontWeight::BOLD).child(tr("Not Valid JSON")))
                    .child(div().text_size(px(13.)).text_color(colors.secondary).child(tr("Fix it in the Text view.")))
                    .into_any_element(),
            }
        } else {
            let can_format = state.parsed.is_ok() && field.is_editable;
            let formatting = viewer.clone();
            let compacting = viewer.clone();
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(px(6.))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .p(px(4.))
                        .border_1()
                        .border_color(colors.separator)
                        .bg(colors.content)
                        .child(Textarea::new(&state.text).appearance(false).disabled(!field.is_editable).font_family(CODE_FONT).text_size(px(13.)).h_full()),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(push_button("json-format").child(caption(tr("Format"))).disabled(!can_format).on_click(move |_, window, cx| {
                            let pretty = formatting.read(cx).parsed.as_ref().map(JsonNode::pretty_printed).ok();
                            if let Some(pretty) = pretty {
                                let text = formatting.read(cx).text.clone();
                                text.update(cx, |text, cx| text.set_value(pretty, window, cx));
                            }
                        }))
                        .child(push_button("json-compact").child(caption(tr("Compact"))).disabled(!can_format).on_click(move |_, window, cx| {
                            let compact = compacting.read(cx).parsed.as_ref().map(JsonNode::compact).ok();
                            if let Some(compact) = compact {
                                let text = compacting.read(cx).text.clone();
                                text.update(cx, |text, cx| text.set_value(compact, window, cx));
                            }
                        })),
                )
                .into_any_element()
        };
        let validation = match &state.parsed {
            Ok(_) => div()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_size(px(12.))
                .text_color(system_green(cx))
                .child(Icon::new(IconName::CircleCheck).size(px(13.)))
                .child(tr("Valid JSON")),
            Err(error) => div()
                .flex()
                .items_start()
                .gap(px(4.))
                .min_w_0()
                .text_size(px(12.))
                .text_color(system_red(cx))
                .child(Icon::new(IconName::TriangleAlert).size(px(13.)).flex_none())
                .child(div().min_w_0().line_clamp(2).text_ellipsis().child(error.clone())),
        };
        let switching = viewer.clone();
        let copying = viewer.clone();
        let compact_toggle = viewer.clone();
        let save_on_key = save.clone();
        let save_on_click = save.clone();
        let valid = state.parsed.is_ok();
        let save_compact = state.save_compact;
        let band_radius = cx.theme().radius_lg;
        dialog
            .w(px(680.))
            .px(px(0.))
            .pt(px(0.))
            .pb(px(0.))
            .close_button(false)
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .child(
                div()
                    .track_focus(&content_focus)
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        if editable && is_command_return(&event.keystroke, cx) {
                            cx.stop_propagation();
                            save_on_key(window, cx);
                        }
                    })
                    .flex()
                    .flex_col()
                    .when(is_production, |sheet| sheet.child(div().flex_none().h(px(3.)).rounded_t(band_radius).bg(colors.production_band)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .h(px(560.))
                            .p(px(20.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(field.name.clone()))
                                    .child(div().text_size(px(13.)).text_color(colors.secondary).child(field.type_name.clone()))
                                    .child(div().flex_1())
                                    .child(segmented(
                                        "json-mode",
                                        vec![(true, tr("Tree")), (false, tr("Text"))],
                                        state.tree_mode,
                                        move |tree, _, cx| {
                                            switching.update(cx, |state, cx| {
                                                state.tree_mode = tree;
                                                cx.notify();
                                            });
                                        },
                                        cx,
                                    )),
                            )
                            .child(body)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(div().flex_1().min_w_0().child(validation))
                                    .child(push_button("json-copy").child(caption(tr("Copy"))).on_click(move |_, _, cx| {
                                        let text = copying.read(cx).text.read(cx).value().to_string();
                                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                                    }))
                                    .when(editable, |footer| {
                                        footer
                                            .child(
                                                div().id("save-compact").flex_none().tooltip(|window, cx| Tooltip::new(tr("Write the JSON on one line without spaces")).build(window, cx)).child(
                                                    Checkbox::new("save-compact-toggle").label(tr("Save compact")).checked(save_compact).on_click(move |checked, _, cx| {
                                                        let checked = *checked;
                                                        compact_toggle.update(cx, |state, cx| {
                                                            state.save_compact = checked;
                                                            cx.notify();
                                                        });
                                                    }),
                                                ),
                                            )
                                            .child(push_button("json-cancel").child(caption(tr("Cancel"))).on_click(|_, window, cx| window.close_dialog(cx)))
                                            .child(
                                                default_button("json-apply")
                                                    .child(caption(tr("Apply")))
                                                    .disabled(!valid)
                                                    .tooltip(tr("Keep the change until you commit (⌘↩)"))
                                                    .on_click(move |_, window, cx| save_on_click(window, cx)),
                                            )
                                    })
                                    .when(!editable, |footer| footer.child(push_button("json-close").child(caption(tr("Close"))).on_click(|_, window, cx| window.close_dialog(cx)))),
                            ),
                    ),
            )
    });
    if opens_in_text {
        text.update(cx, |text, cx| text.focus(window, cx));
    } else {
        focused_content.focus(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use juiz_core::CellValue;

    use super::{InspectedField, hex_text, looks_like_json};

    fn field(value: CellValue, type_name: &str, editable: bool) -> InspectedField {
        InspectedField { index: 0, name: "payload".into(), type_name: type_name.into(), value, cell: None, is_editable: editable }
    }

    #[test]
    fn recognizes_json_values() {
        assert!(looks_like_json(&CellValue::Text(" {\"a\": 1} ".into()), "text"));
        assert!(looks_like_json(&CellValue::Text("[1, 2]".into()), "varchar"));
        assert!(looks_like_json(&CellValue::Text("plain".into()), "jsonb"));
        assert!(!looks_like_json(&CellValue::Text("{oops".into()), "text"));
        assert!(field(CellValue::Null, "json", true).can_show_json());
        assert!(!field(CellValue::Null, "json", false).can_show_json());
    }

    #[test]
    fn shows_bytes_as_hex() {
        assert_eq!(hex_text(&[0x01, 0xAB]), "0x01AB");
        assert!(hex_text(&vec![0u8; 5_000]).ends_with("(5,000 bytes)"));
    }
}
