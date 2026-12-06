use std::sync::LazyLock;

use juiz_store::QueryHistoryEntry;
use gpui_kit::component::input::{InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{WindowExt as _, *};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use uuid::Uuid;

use super::logic;
use super::style::{extra_colors, on_accent};
use crate::app_state::AppState;
use crate::connections::appearance::{default_button, push_button, separator, sheet_field};
use crate::i18n::{tr, trf};
use crate::sql_editor::SqlEditor;
use crate::theme::{CODE_FONT, palette};
use crate::workspace::{Workspace, format_count};

const SHEET_WIDTH: f32 = 760.;
const SHEET_HEIGHT: f32 = 520.;
const PRODUCTION_BAND_HEIGHT: f32 = 3.;
const SQL_LINES: usize = 3;
const LIST_OVERDRAW: f32 = 200.;

/// The local time zone's offset from UTC, read once from `date +%z`; UTC when it cannot be read.
static UTC_OFFSET: LazyLock<i64> = LazyLock::new(|| {
    std::process::Command::new("date")
        .arg("+%z")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| logic::parse_utc_offset(&text))
        .unwrap_or(0)
});

/// Opens the statements run on the workspace's connection, newest first, over `window`. Insert into Editor
/// appends the chosen statement to `editor`. ↑ and ↓ choose a statement, Return inserts it and Escape closes the
/// sheet, as in the Swift app.
pub(super) fn show(workspace: Entity<Workspace>, editor: Entity<SqlEditor>, window: &mut Window, cx: &mut App) {
    let sheet = cx.new(|cx| HistorySheet::new(workspace, editor, window, cx));
    let search = sheet.read(cx).search.clone();
    let shown = sheet.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let inserting = shown.clone();
        dialog
            .w(px(SHEET_WIDTH))
            .p_0()
            .close_button(false)
            .on_ok(move |_, window, cx| {
                inserting.update(cx, |sheet, cx| sheet.insert(window, cx));
                false
            })
            .child(shown.clone())
    });
    search.update(cx, |search, cx| search.focus(window, cx));
}

/// The history sheet: a search field, the matching statements, and what to do with the chosen one.
struct HistorySheet {
    profile_id: Uuid,
    is_production: bool,
    editor: Entity<SqlEditor>,
    entries: Vec<QueryHistoryEntry>,
    /// Positions in `entries` of the statements that match the search.
    matches: Vec<usize>,
    is_loaded: bool,
    error_message: Option<String>,
    search: Entity<InputState>,
    selected: Option<Uuid>,
    list: ListState,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl HistorySheet {
    fn new(workspace: Entity<Workspace>, editor: Entity<SqlEditor>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (profile_id, is_production) = {
            let profile = workspace.read(cx).profile();
            (profile.id, profile.is_production)
        };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search history")));
        let subscriptions = vec![cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.refilter(cx);
                cx.notify();
            }
        })];
        let store = AppState::get(cx).history.clone();
        cx.spawn(async move |this, cx| {
            let loaded = cx.background_executor().spawn(async move { store.load(profile_id).map_err(|error| error.to_string()) }).await;
            let _ = this.update(cx, |this, cx| {
                this.is_loaded = true;
                match loaded {
                    Ok(entries) => this.entries = entries,
                    Err(error) => this.error_message = Some(trf("Could not read the query history: %@", &[&error]).to_string()),
                }
                this.refilter(cx);
                cx.notify();
            });
        })
        .detach();
        Self {
            profile_id,
            is_production,
            editor,
            entries: Vec::new(),
            matches: Vec::new(),
            is_loaded: false,
            error_message: None,
            search,
            selected: None,
            list: ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW)),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    fn refilter(&mut self, cx: &App) {
        let search = self.search.read(cx).value().to_string();
        let matching: Vec<Uuid> = logic::filter_history(&self.entries, &search).into_iter().map(|entry| entry.id).collect();
        self.matches = self.entries.iter().enumerate().filter(|(_, entry)| matching.contains(&entry.id)).map(|(index, _)| index).collect();
        if self.selected.is_some_and(|selected| !matching.contains(&selected)) {
            self.selected = None;
        }
        self.list.reset(self.matches.len());
    }

    fn select(&mut self, id: Uuid) {
        self.selected = Some(id);
    }

    /// Chooses the statement above (`offset` -1) or below (+1) the chosen one and scrolls it into view.
    fn step(&mut self, offset: isize, cx: &mut Context<Self>) {
        let current = self.selected.and_then(|selected| self.matches.iter().position(|index| self.entries.get(*index).is_some_and(|entry| entry.id == selected)));
        let Some(position) = logic::stepped_selection(current, self.matches.len(), offset) else {
            return;
        };
        if let Some(entry) = self.matches.get(position).and_then(|index| self.entries.get(*index)) {
            self.selected = Some(entry.id);
            self.list.scroll_to_reveal_item(position);
            cx.notify();
        }
    }

    fn selected_entry(&self) -> Option<&QueryHistoryEntry> {
        let selected = self.selected?;
        self.entries.iter().find(|entry| entry.id == selected)
    }

    /// Appends the chosen statement to the end of the editor, selects it and closes the sheet.
    fn insert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sql) = self.selected_entry().map(|entry| entry.sql.clone()) else {
            return;
        };
        let current = self.editor.read(cx).text(cx);
        let (insertion, separator) = logic::history_insertion(&current, &sql);
        let end = current.len();
        window.close_dialog(cx);
        self.editor.update(cx, |editor, cx| {
            editor.set_cursor(end, window, cx);
            editor.insert_at_cursor(&insertion, window, cx);
            editor.set_selection(end + separator..end + insertion.len(), window, cx);
            editor.focus(window, cx);
        });
    }

    fn copy(&self, cx: &mut App) {
        if let Some(entry) = self.selected_entry() {
            cx.write_to_clipboard(ClipboardItem::new_string(entry.sql.clone()));
        }
    }

    fn ask_to_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = crate::coordinator::prompt(
            window.window_handle(),
            PromptLevel::Warning,
            tr("Clear the query history of this connection?"),
            Some(tr("This cannot be undone. The SQL editor's text is kept.").to_string()),
            vec![PromptButton::Ok(tr("Clear History")), PromptButton::Cancel(tr("Cancel"))],
            cx,
        );
        let store = AppState::get(cx).history.clone();
        let profile_id = self.profile_id;
        cx.spawn(async move |this, cx| {
            if answer.await != Some(0) {
                return;
            }
            let cleared = cx.background_executor().spawn(async move { store.clear(profile_id).map_err(|error| error.to_string()) }).await;
            let _ = this.update(cx, |this, cx| {
                match cleared {
                    Ok(()) => {
                        this.entries.clear();
                        this.selected = None;
                        this.refilter(cx);
                    }
                    Err(error) => this.error_message = Some(trf("Could not clear the query history: %@", &[&error]).to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// One statement of the list: whether it ran, when, where and how long it took, over the first lines of its SQL.
    fn row(&self, position: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.matches.get(position).and_then(|index| self.entries.get(*index)) else {
            return div().into_any_element();
        };
        let colors = palette(cx);
        let extra = extra_colors(cx);
        let id = entry.id;
        let is_selected = self.selected == Some(id);
        let secondary = if is_selected { on_accent(cx) } else { colors.secondary };
        let failure: Hsla = if is_selected {
            on_accent(cx)
        } else {
            colors.error_text
        };
        let (symbol, symbol_color) = if entry.succeeded { (IconName::CircleCheck, secondary) } else { (IconName::TriangleAlert, failure) };
        let time = entry.duration_milliseconds.map(|milliseconds| trf("%@ ms", &[&format_count(milliseconds)]).to_string());
        let view = cx.entity().downgrade();
        div()
            .px(px(10.))
            .py(px(1.))
            .child(
                div()
                    .id(("history-entry", position))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(5.))
                    .text_color(colors.label)
                    .when(is_selected, |row| row.bg(extra.strong_selection).text_color(on_accent(cx)))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.select(id);
                        if event.click_count() >= 2 {
                            this.insert(window, cx);
                        }
                        cx.notify();
                    }))
                    .context_menu(move |menu, _, _| {
                        let inserting = view.clone();
                        let copying = view.clone();
                        menu.item(PopupMenuItem::new(tr("Insert into Editor")).on_click(move |_, window, cx| {
                            let _ = inserting.update(cx, |this, cx| {
                                this.select(id);
                                this.insert(window, cx);
                            });
                        }))
                        .item(PopupMenuItem::new(tr("Copy SQL")).on_click(move |_, _, cx| {
                            let _ = copying.update(cx, |this, cx| {
                                this.select(id);
                                this.copy(cx);
                                cx.notify();
                            });
                        }))
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(12.))
                            .whitespace_nowrap()
                            .child(Icon::new(symbol).with_size(px(12.)).text_color(symbol_color))
                            .child(logic::date_text(entry.date, *UTC_OFFSET))
                            .when_some(entry.namespace.clone(), |line, namespace| line.child(div().text_color(secondary).child(namespace)))
                            .when_some(time, |line, time| line.child(div().text_color(secondary).child(time))),
                    )
                    .child(div().font_family(CODE_FONT).text_size(px(13.)).line_clamp(SQL_LINES).text_ellipsis().child(entry.sql.clone())),
            )
            .into_any_element()
    }

    fn list(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        if !self.is_loaded {
            return div().size_full().flex().items_center().justify_center().text_size(px(13.)).text_color(colors.secondary).child(tr("Loading…")).into_any_element();
        }
        if self.matches.is_empty() {
            let (title, description) = if self.entries.is_empty() {
                (tr("No History"), tr("Statements you run in the SQL editor appear here."))
            } else {
                (tr("No Matches"), tr("Try a different search."))
            };
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .p(px(24.))
                .child(Icon::new(IconName::Frame).path(crate::assets::icon("clock")).with_size(px(32.)).text_color(colors.secondary))
                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(colors.label).child(title))
                .child(div().text_size(px(13.)).text_color(colors.secondary).text_center().child(description))
                .into_any_element();
        }
        list(self.list.clone(), cx.processor(|this, position: usize, _, cx| this.row(position, cx))).size_full().py(px(5.)).into_any_element()
    }
}

impl Render for HistorySheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let has_selection = self.selected_entry().is_some();
        let has_entries = !self.entries.is_empty();
        let counts = trf("%@ of %@", &[&format_count(self.matches.len() as i64), &format_count(self.entries.len() as i64)]);
        div()
            .track_focus(&self.focus)
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.step(-1, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.step(1, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let offset = match event.keystroke.key.as_str() {
                    "up" => -1,
                    "down" => 1,
                    _ => return,
                };
                if !event.keystroke.modifiers.modified() {
                    cx.stop_propagation();
                    this.step(offset, cx);
                }
            }))
            .flex()
            .flex_col()
            .w_full()
            .h(px(SHEET_HEIGHT))
            .when(self.is_production, |sheet| sheet.child(div().flex_none().h(px(PRODUCTION_BAND_HEIGHT)).bg(colors.production_band)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .p(px(10.))
                    .child(div().flex_none().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(tr("SQL History")))
                    .child(div().flex_1().min_w_0().child(sheet_field(&self.search, cx).cleanable(true)))
                    .child(div().flex_none().text_size(px(12.)).text_color(colors.secondary).whitespace_nowrap().child(counts)),
            )
            .child(separator(cx))
            .child(div().flex_1().min_h_0().bg(colors.content).child(self.list(cx)))
            .when_some(self.error_message.clone(), |sheet, error| sheet.child(div().flex_none().px(px(10.)).py(px(6.)).text_size(px(12.)).text_color(colors.error_text).child(error)))
            .child(separator(cx))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .p(px(10.))
                    .child(
                        push_button("clear-history")
                            .text_color(colors.destructive_text)
                            .label(tr("Clear History"))
                            .disabled(!has_entries)
                            .on_click(cx.listener(|this, _, window, cx| this.ask_to_clear(window, cx))),
                    )
                    .child(div().flex_1())
                    .child(push_button("copy-history-sql").label(tr("Copy SQL")).disabled(!has_selection).on_click(cx.listener(|this, _, _, cx| this.copy(cx))))
                    .child(default_button("insert-history").label(tr("Insert into Editor")).disabled(!has_selection).on_click(cx.listener(|this, _, window, cx| this.insert(window, cx))))
                    .child(push_button("close-history").label(tr("Close")).on_click(|_, window, cx| window.close_dialog(cx))),
            )
    }
}
