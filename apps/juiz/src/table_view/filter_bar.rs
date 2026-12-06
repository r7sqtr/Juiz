//! The filter bar: conditions as chips, each edited in a popover, or a condition expression typed as SQL.

use std::collections::HashMap;

use juiz_core::{ColumnFilter, FilterOperator};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{caption, controls};
use crate::connections::appearance::{default_button, popup_button, push_button, sheet_field};
use crate::i18n::tr;
use crate::shell::chrome::Trigger;
use crate::theme::{CODE_FONT, ground_palette, palette};
use crate::workspace::{FilterMode, Workspace};

/// An operator as the filter bar shows it: a symbol, or words in the user's language.
pub fn operator_title(operator: FilterOperator) -> SharedString {
    if let Some(symbol) = operator.symbol() {
        return symbol.into();
    }
    match operator {
        FilterOperator::Contains => tr("contains"),
        FilterOperator::BeginsWith => tr("begins with"),
        FilterOperator::IsIn => tr("in"),
        FilterOperator::IsNull => tr("is NULL"),
        _ => tr("is not NULL"),
    }
}

/// The two parts of a chip: the column, and the comparison with its value, such as `status` and `= paid`.
pub fn condition_summary(condition: &ColumnFilter) -> (SharedString, SharedString) {
    let column: SharedString = if condition.column.is_empty() { tr("Column") } else { condition.column.clone().into() };
    let title = operator_title(condition.comparison);
    let summary = if condition.comparison.needs_value() { format!("{title} {}", condition.value).into() } else { title };
    (column, summary)
}

/// Whether a condition narrows anything down: it names a column and has the value its operator needs.
pub fn is_usable(condition: &ColumnFilter) -> bool {
    !condition.column.is_empty() && (!condition.comparison.needs_value() || !condition.value.is_empty())
}

/// The placeholder of a condition's value field.
fn value_placeholder(operator: FilterOperator) -> SharedString {
    if operator == FilterOperator::IsIn { "a, b, c".into() } else { tr("Value") }
}

/// A condition's value field and the subscription that writes it back to the workspace.
struct ValueField {
    input: Entity<InputState>,
    _subscription: Subscription,
}

/// The filter bar of the open table. Shown while the workspace asks for it or a filter applies.
pub struct FilterBar {
    workspace: Entity<Workspace>,
    expression: Entity<InputState>,
    values: HashMap<u64, ValueField>,
    /// The condition whose popover is open.
    editing: Option<u64>,
    /// The condition just added with "+ Condition"; dropped when its popover closes without a usable value.
    adding: Option<u64>,
    _subscriptions: Vec<Subscription>,
}

impl FilterBar {
    pub fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let expression = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Condition expression, such as status = 'paid' AND total > 1000")));
        let subscriptions = vec![
            cx.subscribe(&expression, |this, input, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.workspace.update(cx, |workspace, _| workspace.raw_where = text);
                }
                InputEvent::PressEnter { .. } => this.apply(cx),
                _ => {}
            }),
            cx.observe_in(&workspace, window, |this, _, window, cx| this.sync(window, cx)),
        ];
        let mut bar = Self { workspace, expression, values: HashMap::new(), editing: None, adding: None, _subscriptions: subscriptions };
        bar.sync(window, cx);
        bar
    }

    /// Follows the workspace: the typed expression, and a value field for every condition.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (raw_where, conditions) = {
            let workspace = self.workspace.read(cx);
            (workspace.raw_where.clone(), workspace.filter_conditions.clone())
        };
        if self.expression.read(cx).value().as_ref() != raw_where {
            self.expression.update(cx, |input, cx| input.set_value(raw_where, window, cx));
        }
        self.values.retain(|id, _| conditions.iter().any(|condition| condition.id == *id));
        for condition in &conditions {
            if !self.values.contains_key(&condition.id) {
                let field = self.value_field(condition, window, cx);
                self.values.insert(condition.id, field);
            }
        }
        if self.editing.is_some_and(|id| !self.values.contains_key(&id)) {
            self.editing = None;
        }
        if self.adding.is_some_and(|id| !self.values.contains_key(&id)) {
            self.adding = None;
        }
        cx.notify();
    }

    fn value_field(&mut self, condition: &ColumnFilter, window: &mut Window, cx: &mut Context<Self>) -> ValueField {
        let id = condition.id;
        let value = condition.value.clone();
        let placeholder = value_placeholder(condition.comparison);
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(placeholder);
            state.set_value(value, window, cx);
            state
        });
        let subscription = cx.subscribe(&input, move |this, input, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                this.workspace.update(cx, |workspace, _| {
                    if let Some(condition) = workspace.filter_conditions.iter_mut().find(|condition| condition.id == id) {
                        condition.value = text;
                    }
                });
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.apply(cx),
            _ => {}
        });
        ValueField { input, _subscription: subscription }
    }

    /// Applies the conditions or the expression and closes the open popover.
    pub fn apply(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        self.adding = None;
        self.workspace.update(cx, |workspace, cx| workspace.apply_filter(cx));
        cx.notify();
    }

    fn add_condition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| workspace.add_condition(cx));
        let Some(id) = self.workspace.read(cx).filter_conditions.last().map(|condition| condition.id) else {
            return;
        };
        self.sync(window, cx);
        self.editing = Some(id);
        self.adding = Some(id);
        cx.notify();
    }

    /// Removes a condition; the filter is applied again unless the condition was still being added.
    fn remove_condition(&mut self, id: u64, cx: &mut Context<Self>) {
        let was_adding = self.adding == Some(id);
        if self.editing == Some(id) {
            self.editing = None;
        }
        if was_adding {
            self.adding = None;
        }
        self.workspace.update(cx, |workspace, cx| workspace.remove_condition(id, cx));
        if !was_adding {
            self.workspace.update(cx, |workspace, cx| workspace.apply_filter(cx));
        }
        cx.notify();
    }

    fn set_editing(&mut self, id: u64, open: bool, cx: &mut Context<Self>) {
        if open {
            self.editing = Some(id);
        } else if self.editing == Some(id) {
            self.editing = None;
            if self.adding == Some(id) {
                self.adding = None;
                let unusable = self.workspace.read(cx).filter_conditions.iter().find(|condition| condition.id == id).is_some_and(|condition| !is_usable(condition));
                if unusable {
                    self.workspace.update(cx, |workspace, cx| workspace.remove_condition(id, cx));
                }
            }
        }
        cx.notify();
    }

    fn set_mode(&mut self, mode: FilterMode, cx: &mut Context<Self>) {
        self.editing = None;
        self.workspace.update(cx, |workspace, cx| {
            workspace.filter_mode = mode;
            cx.notify();
        });
    }

    fn chip(&self, condition: &ColumnFilter, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let id = condition.id;
        let (column, summary) = condition_summary(condition);
        let bar = cx.entity().downgrade();
        let value = self.values.get(&id).map(|field| field.input.clone());
        let value_focus = value.as_ref().filter(|_| condition.comparison.needs_value()).map(|input| input.read(cx).focus_handle(cx));
        let editor = condition_editor(self.workspace.clone(), bar.clone(), id, value);
        let popover = Popover::new(("filter-condition", id))
            .anchor(Anchor::TopLeft)
            .p(px(14.))
            .open(self.editing == Some(id))
            .when_some(value_focus, |popover, focus| popover.track_focus(&focus))
            .trigger(
                Trigger::new(("filter-chip", id))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(22.))
                    .text_size(px(12.))
                    .text_color(colors.label)
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .tooltip(|window, cx| Tooltip::new(tr("Edit this condition")).build(window, cx))
                    .child(column)
                    .child(div().font_weight(FontWeight::MEDIUM).child(summary)),
            )
            .on_open_change(move |open, _, cx| {
                let open = *open;
                let _ = bar.update(cx, |bar, cx| bar.set_editing(id, open, cx));
            })
            .content(editor);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .pl(px(8.))
            .pr(px(4.))
            .h(px(22.))
            .rounded(px(3.))
            .bg(colors.chip)
            .child(popover)
            .child(
                controls::tooltip(
                    div()
                        .id(("filter-chip-remove", id))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(16.))
                        .text_color(colors.secondary)
                        .cursor_pointer()
                        .child(Icon::new(IconName::Close).size(px(12.))),
                    tr("Remove this condition"),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.remove_condition(id, cx))),
            )
            .into_any_element()
    }

    fn conditions_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let conditions = self.workspace.read(cx).filter_conditions.clone();
        let chips: Vec<AnyElement> = conditions.iter().map(|condition| self.chip(condition, cx)).collect();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .id("filter-chips")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .overflow_x_scroll()
                    .children(chips)
                    .child(
                        controls::icon_link_button("filter-add-condition", IconName::Plus, tr("Condition"), cx.listener(|this, _, window, cx| this.add_condition(window, cx)), cx)
                            .ml(px(4.)),
                    ),
            )
            .child(div().flex_1().min_w(px(8.)))
            .child(controls::link_button(
                "filter-write-expression",
                tr("Write a condition expression"),
                Some(tr("Type the condition yourself, such as status = 'paid' AND total > 1000")),
                cx.listener(|this, _, _, cx| this.set_mode(FilterMode::WhereClause, cx)),
                cx,
            ))
            .into_any_element()
    }

    fn expression_row(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .flex_1()
            .min_w_0()
            .child(div().flex_1().min_w_0().child(Input::new(&self.expression).bg(crate::theme::palette(cx).content).small().font_family(CODE_FONT).text_size(px(12.))))
            .child(controls::push_button("filter-apply", cx).child(tr("Apply")).on_click(cx.listener(|this, _, _, cx| this.apply(cx))))
            .child(controls::push_button("filter-clear", cx).child(tr("Clear")).on_click(cx.listener(|this, _, _, cx| {
                this.editing = None;
                this.adding = None;
                this.workspace.update(cx, |workspace, cx| workspace.clear_filter(cx));
            })))
            .child(controls::link_button("filter-use-conditions", tr("Use conditions"), None, cx.listener(|this, _, _, cx| this.set_mode(FilterMode::Conditions, cx)), cx))
            .into_any_element()
    }
}

/// The popover that edits one condition: its column, operator and value, with Remove and Apply.
fn condition_editor(
    workspace: Entity<Workspace>,
    bar: WeakEntity<FilterBar>,
    id: u64,
    value: Option<Entity<InputState>>,
) -> impl Fn(&mut PopoverState, &mut Window, &mut Context<PopoverState>) -> AnyElement + 'static {
    move |_, _, cx| {
        let colors = palette(cx);
        let state = workspace.read(cx);
        let Some(condition) = state.filter_conditions.iter().find(|condition| condition.id == id).cloned() else {
            return div().into_any_element();
        };
        let mut columns: Vec<String> = state.columns().iter().map(|column| column.name.clone()).collect();
        if columns.is_empty() {
            columns = state.page().columns.iter().map(|column| column.name.clone()).collect();
        }
        let column_title: SharedString = if condition.column.is_empty() { tr("Column") } else { condition.column.clone().into() };
        let current_column = condition.column.clone();
        let current_operator = condition.comparison;
        let choosing_column = workspace.clone();
        let choosing_operator = workspace.clone();
        let operator_value = value.clone();
        let label = |text: SharedString| div().flex_none().text_size(px(13.)).text_color(colors.label).child(text);
        let removing = bar.clone();
        let applying = bar.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w(px(292.))
            .child(
                div().flex().items_center().gap(px(8.)).child(label(tr("Column"))).child(
                    popup_button(("condition-column", id), column_title)
                        .flex_1()
                        .dropdown_menu(move |mut menu, _, _| {
                            menu = menu.scrollable(true).max_h(px(360.));
                            for name in columns.clone() {
                                let workspace = choosing_column.clone();
                                let chosen = name.clone();
                                menu = menu.item(PopupMenuItem::new(name.clone()).checked(name == current_column).on_click(move |_, _, cx| {
                                    let chosen = chosen.clone();
                                    workspace.update(cx, |workspace, cx| {
                                        if let Some(condition) = workspace.filter_conditions.iter_mut().find(|condition| condition.id == id) {
                                            condition.column = chosen;
                                        }
                                        cx.notify();
                                    });
                                }));
                            }
                            menu
                        }),
                ),
            )
            .child(
                div().flex().items_center().gap(px(8.)).child(label(tr("Operator"))).child(
                    popup_button(("condition-operator", id), operator_title(current_operator))
                        .flex_1()
                        .dropdown_menu(move |mut menu, _, _| {
                            for operator in FilterOperator::ALL {
                                let workspace = choosing_operator.clone();
                                let value = operator_value.clone();
                                menu = menu.item(PopupMenuItem::new(operator_title(operator)).checked(operator == current_operator).on_click(move |_, window, cx| {
                                    workspace.update(cx, |workspace, cx| {
                                        if let Some(condition) = workspace.filter_conditions.iter_mut().find(|condition| condition.id == id) {
                                            condition.comparison = operator;
                                        }
                                        cx.notify();
                                    });
                                    if let Some(value) = &value {
                                        value.update(cx, |input, cx| input.set_placeholder(value_placeholder(operator), window, cx));
                                    }
                                }));
                            }
                            menu
                        }),
                ),
            )
            .when_some(value.clone().filter(|_| current_operator.needs_value()), |editor, value| {
                editor.child(sheet_field(&value, cx).text_size(px(13.)))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(push_button(("condition-remove", id)).child(caption(tr("Remove")).text_color(colors.destructive_text)).on_click(move |_, _, cx| {
                        let _ = removing.update(cx, |bar, cx| bar.remove_condition(id, cx));
                    }))
                    .child(div().flex_1())
                    .child(default_button(("condition-apply", id)).child(caption(tr("Apply"))).on_click(move |_, _, cx| {
                        let _ = applying.update(cx, |bar, cx| bar.apply(cx));
                    })),
            )
            .into_any_element()
    }
}

impl Render for FilterBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ground = ground_palette(cx).window;
        let mode = self.workspace.read(cx).filter_mode;
        let content = match mode {
            FilterMode::Conditions => self.conditions_row(cx),
            FilterMode::WhereClause => self.expression_row(cx),
        };
        div().flex().flex_none().items_center().gap(px(6.)).pl(px(14.)).pr(px(10.)).h(px(34.)).bg(ground).text_size(px(12.)).child(content)
    }
}

#[cfg(test)]
mod tests {
    use juiz_core::{ColumnFilter, FilterOperator};

    use super::{condition_summary, is_usable, operator_title};

    #[test]
    fn names_operators_with_symbols_or_words() {
        assert_eq!(operator_title(FilterOperator::GreaterThanOrEqual).to_string(), "≥");
        assert_eq!(operator_title(FilterOperator::Contains).to_string(), "contains");
        assert_eq!(operator_title(FilterOperator::IsNotNull).to_string(), "is not NULL");
    }

    #[test]
    fn summarizes_conditions_for_chips() {
        let (column, summary) = condition_summary(&ColumnFilter::new("status", FilterOperator::Equals, "paid"));
        assert_eq!((column.to_string(), summary.to_string()), ("status".to_string(), "= paid".to_string()));
        let (column, summary) = condition_summary(&ColumnFilter::new("", FilterOperator::IsNull, "ignored"));
        assert_eq!((column.to_string(), summary.to_string()), ("Column".to_string(), "is NULL".to_string()));
    }

    #[test]
    fn needs_a_column_and_the_value_its_operator_asks_for() {
        assert!(is_usable(&ColumnFilter::new("note", FilterOperator::IsNull, "")));
        assert!(!is_usable(&ColumnFilter::new("note", FilterOperator::Equals, "")));
        assert!(!is_usable(&ColumnFilter::new("", FilterOperator::Equals, "x")));
    }
}
