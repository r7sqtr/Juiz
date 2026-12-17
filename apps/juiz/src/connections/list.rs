use std::collections::HashMap;
use std::time::Duration;

use juiz_store::{ConnectionProfile, ImportSummary};
use chrono::Local;
use gpui_kit::component::button::*;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use gpui_kit::component::{WindowExt as _, *};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use uuid::Uuid;

use super::LibraryEvent;
use super::appearance::{
    CONTROL_HEIGHT, FIELD_HEIGHT, SMALL_TEXT, TEXT, default_button, empty_state, engine_mark, engine_with_version, icon_button, menu_entry, push_button, route, row_selection, safe_mode_title,
    separator, short_route, tag_label, text_width, tls_summary,
};
use super::library::{Category, ConnectionLibrary, LibraryError, ProfileSection, connected_at_text, display_order, now_seconds, recent_text, sections, store_error_message};
use crate::app_state::AppState;
use crate::assets::icon;
use crate::commands::{CloseTab, CloseWindow, Find};
use crate::i18n::{tr, trf};
use crate::settings::{Settings, WindowFrame};
use crate::theme::{CODE_FONT, ground_palette, holder_ground, palette, tag_tone};

const HEADER_HEIGHT: Pixels = px(52.);
const CATEGORY_WIDTH: Pixels = px(200.);
const DETAIL_WIDTH: Pixels = px(260.);
const DEFAULT_SIZE: gpui_kit::Size<Pixels> = size(px(960.), px(640.));
const MIN_SIZE: gpui_kit::Size<Pixels> = size(px(860.), px(480.));
/// How long the window stays put after moving or resizing before its frame is saved.
const FRAME_SAVE_DELAY: Duration = Duration::from_millis(500);

/// A borderless icon button of a bar: 22pt tall, 6pt beside a 12pt symbol, with 4pt corners.
fn bar_icon_button(id: impl Into<ElementId>, icon: impl Into<Icon>) -> Button {
    Button::new(id).ghost().small().w(px(24.)).h(CONTROL_HEIGHT).rounded(px(4.)).icon(icon.into().size(px(13.)))
}

/// A connection being dragged to another place in the list or onto a folder.
#[derive(Clone)]
pub struct DraggedProfile {
    id: Uuid,
    name: SharedString,
    mark: &'static str,
}

impl Render for DraggedProfile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(px(4.))
            .bg(colors.content)
            .border_1()
            .border_color(colors.separator)
            .shadow_md()
            .text_size(TEXT)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.label)
            .child(engine_mark(self.mark, px(22.), false, cx))
            .child(self.name.clone())
    }
}

/// The connection list: categories on the left, the connections in the middle, and the selected connection's
/// details with a Connect button on the right.
pub struct ConnectionListView {
    library: Entity<ConnectionLibrary>,
    category: Category,
    search: Entity<InputState>,
    query: String,
    selection: Option<Uuid>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    row_positions: HashMap<Uuid, usize>,
    importing: bool,
    swift_list_exists: bool,
    unsaved_frame: Option<WindowFrame>,
    _saving_frame: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ConnectionListView {
    pub fn new(library: Entity<ConnectionLibrary>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search names and hosts")));
        let subscriptions = vec![
            cx.observe(&library, |_, _, cx| cx.notify()),
            cx.subscribe(&library, |this, _, event: &LibraryEvent, cx| match event {
                LibraryEvent::Saved(id) => {
                    this.selection = Some(*id);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&search, window, |this, search, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.query = search.read(cx).value().to_string();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if this.selected_profile(cx).is_none() {
                        this.move_selection(1, cx);
                    }
                    this.focus.focus(window, cx);
                    if let Some(id) = this.selection {
                        this.connect(id, window, cx);
                    }
                }
                _ => {}
            }),
            cx.observe_window_activation(window, |_, _, cx| cx.notify()),
            cx.observe_window_bounds(window, |this, window, cx| this.remember_frame(window, cx)),
            cx.on_release(|this, cx| this.save_frame(cx)),
            crate::theme::follow_window_background(window, cx),
        ];
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            library,
            category: Category::All,
            search,
            query: String::new(),
            selection: None,
            focus,
            scroll: ScrollHandle::new(),
            row_positions: HashMap::new(),
            importing: false,
            swift_list_exists: juiz_store::swift_app_connections_file().exists(),
            unsaved_frame: None,
            _saving_frame: None,
            _subscriptions: subscriptions,
        }
    }

    /// The window where it was last, or centered on the main display the first time and when that display is gone.
    pub fn window_options(cx: &App) -> WindowOptions {
        let saved = saved_window_bounds(cx);
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(saved.map_or_else(|| Bounds::centered(None, DEFAULT_SIZE, cx), |(bounds, _)| bounds))),
            display_id: saved.map(|(_, display)| display),
            window_min_size: Some(MIN_SIZE),
            titlebar: Some(TitlebarOptions { title: Some(tr("Connections")), appears_transparent: true, traffic_light_position: None }),
            window_background: crate::theme::window_background(cx),
            ..TitleBar::window_options()
        }
    }

    /// Saves where the window is once it has stayed there for a moment, so it opens there next time.
    fn remember_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(frame) = window_frame(window, cx) else {
            return;
        };
        self.unsaved_frame = Some(frame);
        self._saving_frame = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FRAME_SAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| this.save_frame(cx));
        }));
    }

    fn save_frame(&mut self, cx: &mut App) {
        if let Some(frame) = self.unsaved_frame.take() {
            Settings::update(cx, |settings| settings.connection_list_frame = Some(frame));
        }
    }

    fn sections(&self, cx: &App) -> Vec<ProfileSection> {
        let library = self.library.read(cx);
        sections(library.profiles(), library.recents(), library.added_folders(), &self.category, &self.query)
    }

    fn selected_profile(&self, cx: &App) -> Option<ConnectionProfile> {
        self.selection.and_then(|id| self.library.read(cx).profile(id).cloned())
    }

    fn select(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.selection = Some(id);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn move_selection(&mut self, step: isize, cx: &mut Context<Self>) {
        let order = display_order(&self.sections(cx));
        if order.is_empty() {
            return;
        }
        let current = self.selection.and_then(|id| order.iter().position(|candidate| *candidate == id));
        let next = match current {
            Some(index) => (index as isize + step).clamp(0, order.len() as isize - 1) as usize,
            None if step > 0 => 0,
            None => order.len() - 1,
        };
        let id = order[next];
        self.selection = Some(id);
        if let Some(position) = self.row_positions.get(&id) {
            self.scroll.scroll_to_item(*position);
        }
        cx.notify();
    }

    fn set_category(&mut self, category: Category, cx: &mut Context<Self>) {
        self.category = category;
        cx.notify();
    }

    fn connect(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(profile) = self.library.read(cx).profile(id).cloned() {
            crate::coordinator::connect(profile, window, cx);
        }
    }

    /// Runs a change on the library and shows what went wrong, if anything.
    fn perform<T>(&mut self, window: &mut Window, cx: &mut Context<Self>, change: impl FnOnce(&mut ConnectionLibrary) -> Result<T, LibraryError>) -> Option<T> {
        let result = self.library.update(cx, |library, cx| {
            let result = change(library);
            cx.notify();
            result
        });
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                let detail = error.message();
                let _ = window.prompt(PromptLevel::Warning, &tr("Something went wrong"), Some(detail.as_str()), &[PromptButton::Ok(tr("OK"))], cx);
                None
            }
        }
    }

    fn duplicate(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Some(copy)) = self.perform(window, cx, |library| library.duplicate(id)) {
            self.selection = Some(copy);
        }
    }

    fn move_to_folder(&mut self, id: Uuid, folder: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.perform(window, cx, |library| library.move_to_folder(id, folder.as_deref()));
    }

    fn move_before(&mut self, id: Uuid, target: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.perform(window, cx, |library| library.move_before(id, target));
    }

    fn remove_folder(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.category == Category::Folder(name.clone()) {
            self.category = Category::All;
        }
        self.perform(window, cx, |library| library.remove_folder(&name));
    }

    fn confirm_delete(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.library.read(cx).profile(id).cloned() else {
            return;
        };
        let message = trf("Delete %@?", &[&profile.name]);
        let detail = tr("The saved password, query history and query tabs of this connection are removed as well.");
        let answer = window.prompt(PromptLevel::Warning, &message, Some(detail.as_ref()), &[PromptButton::Ok(tr("Delete")), PromptButton::Cancel(tr("Cancel"))], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                cx.default_global::<super::DeletedConnections>().0.insert(id);
                if this.perform(window, cx, |library| library.delete(id)).is_none() {
                    cx.default_global::<super::DeletedConnections>().0.remove(&id);
                } else if this.selection == Some(id) {
                    this.selection = None;
                }
            });
        })
        .detach();
    }

    /// Asks for a folder name and adds the folder; with `moving`, moves that connection into it.
    fn ask_for_folder(&mut self, moving: Option<Uuid>, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Folder name")));
        let view = cx.entity().downgrade();
        let focused = input.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let add_input = input.clone();
            let add_view = view.clone();
            let return_input = input.clone();
            let return_view = view.clone();
            dialog
                .overlay_closable(false)
                .on_ok(move |_, window, cx| {
                    let name = return_input.read(cx).value().to_string();
                    let _ = return_view.update(cx, |this, cx| this.add_folder(name, moving, window, cx));
                    true
                })
                .w(px(360.))
                .title(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(tr("Add Folder")))
                .child(Input::new(&input).bg(crate::theme::palette(cx).content).text_size(TEXT))
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("folder-cancel").outline().large().label(tr("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("folder-add").primary().large().label(tr("Add")).on_click(move |_, window, cx| {
                            let name = add_input.read(cx).value().to_string();
                            let _ = add_view.update(cx, |this, cx| this.add_folder(name, moving, window, cx));
                            window.close_dialog(cx);
                        })),
                )
        });
        focused.update(cx, |state, cx| state.focus(window, cx));
    }

    fn add_folder(&mut self, name: String, moving: Option<Uuid>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Some(folder)) = self.perform(window, cx, |library| library.add_folder(&name))
            && let Some(id) = moving
        {
            self.move_to_folder(id, Some(folder), window, cx);
        }
    }

    fn import_from_swift(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.importing {
            return;
        }
        self.importing = true;
        cx.notify();
        let state = AppState::get(cx);
        let store = state.connection_store.clone();
        let passwords = state.passwords.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = crate::runtime::spawn(async move { tokio::task::spawn_blocking(move || juiz_store::import_from_swift_app(&store, passwords.as_ref())).await }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.importing = false;
                this.swift_list_exists = juiz_store::swift_app_connections_file().exists();
                this.library.update(cx, |library, cx| {
                    library.reload();
                    cx.notify();
                });
                let (level, title, detail) = match outcome {
                    Some(Ok(Ok(summary))) => (PromptLevel::Info, tr("Import finished"), import_summary_text(&summary)),
                    Some(Ok(Err(error))) => (PromptLevel::Warning, tr("Import failed"), store_error_message(&error)),
                    _ => (PromptLevel::Warning, tr("Import failed"), tr("The import stopped unexpectedly.").to_string()),
                };
                let _ = window.prompt(level, &title, Some(detail.as_str()), &[PromptButton::Ok(tr("OK"))], cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// The actions on one connection, for its context menu and the details' "More" menu.
    fn profile_menu(menu: PopupMenu, view: WeakEntity<Self>, id: Uuid, with_open: bool, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
        let Some(entity) = view.upgrade() else {
            return menu;
        };
        let (profile, folders) = {
            let library = entity.read(cx).library.read(cx);
            (library.profile(id).cloned(), library.folders())
        };
        let Some(profile) = profile else {
            return menu;
        };
        let mut menu = menu;
        if with_open {
            let connect_view = view.clone();
            menu = menu
                .item(menu_entry(tr("Connect")).on_click(move |_, window, cx| {
                    let _ = connect_view.update(cx, |this, cx| this.connect(id, window, cx));
                }))
                .item(menu_entry(tr("Edit")).on_click(move |_, _, cx| super::edit_connection(id, cx)));
        }
        let duplicate_view = view.clone();
        let url = profile.connection_url();
        menu = menu
            .item(menu_entry(tr("Duplicate")).on_click(move |_, window, cx| {
                let _ = duplicate_view.update(cx, |this, cx| this.duplicate(id, window, cx));
            }))
            .item(menu_entry(tr("Copy URL")).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(url.clone()))));
        let folder_view = view.clone();
        let current = profile.group.clone();
        menu = menu.submenu(tr("Move to Folder"), window, cx, move |submenu, _, _| {
            let no_folder_view = folder_view.clone();
            let mut submenu = submenu
                .item(menu_entry(tr("No Folder")).disabled(current.is_none()).on_click(move |_, window, cx| {
                    let _ = no_folder_view.update(cx, |this, cx| this.move_to_folder(id, None, window, cx));
                }))
                .separator();
            for folder in folders.clone() {
                let target_view = folder_view.clone();
                let is_current = current.as_deref() == Some(folder.as_str());
                let target = folder.clone();
                submenu = submenu.item(menu_entry(folder).disabled(is_current).on_click(move |_, window, cx| {
                    let target = target.clone();
                    let _ = target_view.update(cx, |this, cx| this.move_to_folder(id, Some(target), window, cx));
                }));
            }
            let new_folder_view = folder_view.clone();
            submenu.separator().item(menu_entry(tr("New Folder")).on_click(move |_, window, cx| {
                let _ = new_folder_view.update(cx, |this, cx| this.ask_for_folder(Some(id), window, cx));
            }))
        });
        let delete_view = view;
        menu.separator().item(menu_entry(tr("Delete")).on_click(move |_, window, cx| {
            let _ = delete_view.update(cx, |this, cx| this.confirm_delete(id, window, cx));
        }))
    }

    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let grounds = ground_palette(cx);
        let title: SharedString = match &self.category {
            Category::Recent => tr("Recent"),
            Category::All => tr("All Connections"),
            Category::Folder(name) | Category::Tag(name) => name.clone().into(),
        };
        let selected = self.selected_profile(cx);
        let view = cx.entity().downgrade();
        let list_view = view.clone();
        let importing = self.importing;
        let list_menu = icon_button("list-more", IconName::Ellipsis)
            .tooltip(tr("More"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let view = list_view.clone();
                menu.item(menu_entry(tr("Import Connections from Cervus (Swift)")).disabled(importing).on_click(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.import_from_swift(window, cx));
                }))
            });
        let search = div()
            .w(px(210.))
            .flex_none()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .child(
                Styled::h(Input::new(&self.search).bg(colors.content).small(), FIELD_HEIGHT)
                    .px(px(8.))
                    .gap(px(6.))
                    .rounded(px(5.))
                    .border_color(colors.separator)
                    .text_size(SMALL_TEXT)
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).size(px(11.)).text_color(colors.tertiary))
                    .suffix(div().text_size(SMALL_TEXT).text_color(colors.tertiary).child("⌘F")),
            );
        TitleBar::new()
            .h(HEADER_HEIGHT)
            .pl(px(0.))
            .border_b(px(0.))
            .bg(holder_ground(colors.content, cx))
            .child(
                div()
                    .flex()
                    .w_full()
                    .h_full()
                    .child(div().w(CATEGORY_WIDTH).h_full().flex_none().flex().items_center().justify_end().pr(px(8.)).bg(grounds.rail).border_r_1().border_color(colors.separator).child(list_menu))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .items_center()
                            .gap(px(12.))
                            .px(px(20.))
                            .bg(grounds.content)
                            .border_r_1()
                            .border_b_1()
                            .border_color(colors.separator)
                            .child(div().flex_1().min_w_0().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().overflow_hidden().text_ellipsis().child(title))
                            .child(search),
                    )
                    .child(
                        div()
                            .w(DETAIL_WIDTH)
                            .h_full()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(4.))
                            .px(px(12.))
                            .bg(grounds.window)
                            .when_some(selected, |bar, profile| {
                                let id = profile.id;
                                bar.child(
                                    bar_icon_button("edit-connection", Icon::new(IconName::Frame).path(icon("pencil")))
                                        .tooltip(tr("Edit Connection"))
                                        .on_click(move |_, _, cx| super::edit_connection(id, cx)),
                                )
                                .child(
                                    bar_icon_button("connection-more", IconName::Ellipsis)
                                        .tooltip(tr("More"))
                                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| Self::profile_menu(menu, view.clone(), id, false, window, cx)),
                                )
                            }),
                    ),
            )
    }

    fn category_row(&self, id: impl Into<ElementId>, title: SharedString, leading: AnyElement, count: Option<usize>, category: Category, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = palette(cx);
        let is_selected = self.category == category;
        let foreground = if is_selected { colors.selection_text } else { colors.label };
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .h(px(26.))
            .rounded(px(4.))
            .cursor_pointer()
            .text_size(TEXT)
            .text_color(foreground)
            .when(is_selected, |row| row.bg(colors.selection))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_category(category.clone(), cx)))
            .child(div().w(px(16.)).flex().flex_none().justify_center().text_color(foreground).child(leading))
            .child(div().flex_1().min_w_0().font_weight(if is_selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL }).whitespace_nowrap().overflow_hidden().text_ellipsis_middle().child(title))
            .when_some(count, |row, count| row.child(div().flex_none().ml(px(12.)).text_size(SMALL_TEXT).font_weight(FontWeight::NORMAL).text_color(colors.secondary).child(count.to_string())))
    }

    fn section_title(&self, title: SharedString, cx: &App) -> Div {
        div().px(px(8.)).pt(px(14.)).pb(px(4.)).text_size(SMALL_TEXT).font_weight(FontWeight::SEMIBOLD).text_color(palette(cx).secondary).child(title)
    }

    fn category_column(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let library = self.library.read(cx);
        let total = library.profiles().len();
        let folders: Vec<(String, usize)> = library.folders().into_iter().map(|folder| {
            let count = library.count_in_folder(&folder);
            (folder, count)
        }).collect();
        let tags = library.tags();
        let icon_of = |path: &'static str| Icon::new(IconName::Frame).path(icon(path)).size(px(14.)).into_any_element();
        let mut rows = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(self.category_row("category-recent", tr("Recent"), icon_of("clock"), None, Category::Recent, cx))
            .child(self.category_row("category-all", tr("All Connections"), icon_of("server"), Some(total), Category::All, cx));
        if !folders.is_empty() {
            rows = rows.child(self.section_title(tr("Folders"), cx));
            for (index, (folder, count)) in folders.into_iter().enumerate() {
                let accent = colors.selection;
                let drop_folder = folder.clone();
                let menu_folder = folder.clone();
                let view = cx.entity().downgrade();
                let row = self
                    .category_row(("folder", index), folder.clone().into(), Icon::new(IconName::Folder).size(px(14.)).into_any_element(), Some(count), Category::Folder(folder), cx)
                    .drag_over::<DraggedProfile>(move |style, _, _, _| style.bg(accent))
                    .on_drop(cx.listener(move |this, dragged: &DraggedProfile, window, cx| this.move_to_folder(dragged.id, Some(drop_folder.clone()), window, cx)));
                let row: AnyElement = if count == 0 {
                    row.context_menu(move |menu, _, _| {
                        let view = view.clone();
                        let name = menu_folder.clone();
                        menu.item(menu_entry(tr("Delete Folder")).on_click(move |_, window, cx| {
                            let name = name.clone();
                            let _ = view.update(cx, |this, cx| this.remove_folder(name, window, cx));
                        }))
                    })
                    .into_any_element()
                } else {
                    row.into_any_element()
                };
                rows = rows.child(row);
            }
        }
        if !tags.is_empty() {
            rows = rows.child(self.section_title(tr("Tags"), cx));
            for (index, (tag, count)) in tags.into_iter().enumerate() {
                let dot = div().size(px(9.)).rounded_full().bg(tag_tone(tag.color, cx).dot).into_any_element();
                rows = rows.child(self.category_row(("tag", index), tag.name.clone().into(), dot, Some(count), Category::Tag(tag.name), cx));
            }
        }
        div()
            .w(CATEGORY_WIDTH)
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(ground_palette(cx).rail)
            .border_r_1()
            .border_color(colors.separator)
            .child(div().id("connection-categories").flex_1().min_h_0().overflow_y_scroll().px(px(8.)).pb(px(12.)).child(rows))
            .child(separator(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .p(px(10.))
                    .child(
                        push_button("new-connection")
                            .px(px(10.))
                            .flex_1()
                            .icon(Icon::new(IconName::Plus).size(px(11.)))
                            .label(tr("New Connection"))
                            .tooltip(tr("New Connection (⌘N)"))
                            .on_click(|_, _, cx| super::new_connection(cx)),
                    )
                    .child(
                        push_button("add-folder")
                            .w(px(34.))
                            .px(px(0.))
                            .icon(Icon::new(IconName::Frame).path(icon("folder-plus")).size(px(14.)))
                            .tooltip(tr("Add Folder"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.ask_for_folder(None, window, cx))),
                    )
            )
    }

    fn profile_row(&self, profile: &ConnectionProfile, is_connected: bool, now: u64, emphasized: bool, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let id = profile.id;
        let is_selected = self.selection == Some(id);
        let selection = row_selection(emphasized, cx);
        let name_color = if is_selected && emphasized { gpui_kit::white() } else { colors.label };
        let accent = colors.accent;
        let last = self.library.read(cx).recent(id).map(|entry| recent_text(entry.connected_at, now, &Local));
        let view = cx.entity().downgrade();
        let dragged = DraggedProfile { id, name: profile.name.clone().into(), mark: profile.engine_mark() };
        div()
            .id(ElementId::Uuid(id))
            .flex()
            .items_center()
            .gap(px(12.))
            .h(px(52.))
            .mx(px(10.))
            .px(px(10.))
            .rounded(px(4.))
            .border_t_2()
            .border_color(transparent_black())
            .when(is_selected, |row| row.bg(selection))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.select(id, window, cx);
                if event.click_count() >= 2 {
                    this.connect(id, window, cx);
                }
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                this.selection = Some(id);
                cx.notify();
            }))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<DraggedProfile>(move |style, _, _, _| style.border_color(accent))
            .on_drop(cx.listener(move |this, dragged: &DraggedProfile, window, cx| this.move_before(dragged.id, id, window, cx)))
            .child(engine_mark(profile.engine_mark(), px(32.), is_connected, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(TEXT)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(name_color)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis_middle()
                                    .child(profile.name.clone()),
                            )
                            .when_some(profile.tag.as_ref(), |line, tag| line.child(tag_label(tag, profile.is_production, cx))),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .font_family(CODE_FONT)
                            .text_size(SMALL_TEXT)
                            .text_color(colors.secondary)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis_middle()
                            .child(format!("{}:{} · {}", profile.host, profile.port, short_route(profile))),
                    ),
            )
            .child(div().flex_none().text_size(SMALL_TEXT).text_color(colors.secondary).whitespace_nowrap().children(last))
            .context_menu(move |menu, window, cx| Self::profile_menu(menu, view.clone(), id, true, window, cx))
            .into_any_element()
    }

    fn section_header(&self, folder: &str, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let highlight = colors.selection;
        let target = folder.to_string();
        div()
            .id(SharedString::from(format!("section-{folder}")))
            .flex()
            .items_center()
            .gap(px(6.))
            .mx(px(10.))
            .px(px(10.))
            .pt(px(16.))
            .pb(px(6.))
            .rounded(px(4.))
            .text_size(SMALL_TEXT)
            .text_color(colors.tertiary)
            .drag_over::<DraggedProfile>(move |style, _, _, _| style.bg(highlight))
            .on_drop(cx.listener(move |this, dragged: &DraggedProfile, window, cx| this.move_to_folder(dragged.id, Some(target.clone()), window, cx)))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(folder.to_string()))
            .child(div().text_color(colors.secondary).child(count.to_string()))
            .into_any_element()
    }

    fn import_offer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .max_w(px(360.))
            .child(
                Button::new("import-swift")
                    .primary()
                    .large()
                    .label(tr("Import Connections from Cervus (Swift)"))
                    .loading(self.importing)
                    .disabled(self.importing)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.import_from_swift(window, cx))),
            )
            .child(div().text_size(SMALL_TEXT).text_color(colors.secondary).text_center().child(tr(
                "Copies the connections and saved passwords of the Swift version of Cervus. Its file and keychain items are only read, never changed. macOS may ask you to allow access to the keychain.",
            )))
    }

    fn profile_column(&mut self, emphasized: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let library = self.library.read(cx);
        let load_error = library.load_error().map(str::to_string);
        let has_profiles = !library.profiles().is_empty();
        let shown = self.sections(cx);
        let has_rows = shown.iter().any(|section| !section.profiles.is_empty());
        let has_headers = self.category == Category::All && shown.iter().any(|section| section.group.is_some());
        let open: Vec<Uuid> = crate::shell::open_profile_ids(cx);
        let now = now_seconds();
        let content: AnyElement = if let Some(error) = load_error {
            empty_state(IconName::TriangleAlert, tr("Something went wrong"), Some(error.into()), cx).into_any_element()
        } else if !has_rows && !has_headers {
            if has_profiles {
                empty_state(IconName::Search, tr("Nothing matches."), None, cx).into_any_element()
            } else {
                let offer = self.swift_list_exists;
                empty_state(Icon::new(IconName::Frame).path(icon("database")), tr("No connections yet."), Some(tr("Create one with “New Connection” at the bottom left.")), cx)
                    .when(offer, |state| state.child(div().pt_3().child(self.import_offer(cx))))
                    .into_any_element()
            }
        } else {
            let mut children: Vec<AnyElement> = Vec::new();
            let mut positions = HashMap::new();
            for section in &shown {
                if self.category == Category::All
                    && let Some(folder) = &section.group
                {
                    children.push(self.section_header(folder, section.profiles.len(), cx));
                }
                for profile in &section.profiles {
                    positions.insert(profile.id, children.len());
                    children.push(self.profile_row(profile, open.contains(&profile.id), now, emphasized, cx));
                }
            }
            self.row_positions = positions;
            div().id("connection-rows").size_full().overflow_y_scroll().track_scroll(&self.scroll).pb(px(10.)).children(children).into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(ground_palette(cx).content)
            .border_r_1()
            .border_color(colors.separator)
            .child(div().flex().flex_col().flex_1().min_h_0().child(content))
            .child(separator(cx))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(28.))
                    .px(px(20.))
                    .text_size(SMALL_TEXT)
                    .text_color(colors.secondary)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(tr("Double-click to connect · Drag to reorder or move into a folder")),
            )
    }

    fn detail_row(&self, title: SharedString, value: String, code: bool, title_width: Pixels, cx: &App) -> Div {
        let colors = palette(cx);
        let value = if value.is_empty() { "—".to_string() } else { value };
        div()
            .flex()
            .items_start()
            .gap(px(12.))
            .text_size(SMALL_TEXT)
            .line_height(px(15.))
            .child(div().w(title_width).flex_none().text_color(colors.secondary).whitespace_nowrap().child(title))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(code, |value| value.font_family(CODE_FONT).whitespace_nowrap().overflow_hidden().text_ellipsis_middle())
                    .when(!code, |value| value.line_clamp(4))
                    .child(value),
            )
    }

    fn detail_column(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let grounds = ground_palette(cx);
        let selected = self.selected_profile(cx);
        let ground = if selected.is_some() { grounds.window } else { grounds.content };
        let content: AnyElement = match selected {
            None => empty_state(Icon::new(IconName::Frame).path(icon("columns-2")), tr("Choose a connection."), None, cx).into_any_element(),
            Some(profile) => {
                let id = profile.id;
                let is_connected = crate::shell::open_profile_ids(cx).contains(&id);
                let recent = self.library.read(cx).recent(id).cloned();
                let version = recent.as_ref().map(|entry| entry.server_version.clone());
                let last = recent.as_ref().map_or_else(|| tr("Never").to_string(), |entry| connected_at_text(entry.connected_at, &Local));
                let mut rows: Vec<(SharedString, String, bool)> = vec![
                    (tr("Host"), format!("{}:{}", profile.host, profile.port), true),
                    (tr("Database"), profile.database.clone().unwrap_or_default(), true),
                    (tr("User"), profile.username.clone(), true),
                    (tr("Via"), route(&profile), false),
                    ("TLS".into(), tls_summary(&profile).to_string(), false),
                    (tr("Safe Mode"), safe_mode_title(profile.safe_mode).to_string(), false),
                    (tr("Last connected"), last, false),
                ];
                if let Some(notes) = profile.notes.clone() {
                    rows.push((tr("Notes"), notes, false));
                }
                let title_width = rows.iter().map(|(title, _, _)| f32::from(text_width(title, SMALL_TEXT, FontWeight::NORMAL, window))).fold(0., f32::max);
                let title_width = px(title_width.ceil());
                div()
                    .id("connection-detail")
                    .size_full()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(12.))
                            .px(px(20.))
                            .pb(px(20.))
                            .child(engine_mark(profile.engine_mark(), px(56.), false, cx))
                            .child(div().text_size(px(17.)).line_height(px(22.)).font_weight(FontWeight::SEMIBOLD).text_center().child(profile.name.clone()))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .when_some(profile.tag.as_ref(), |line, tag| line.child(tag_label(tag, profile.is_production, cx)))
                                    .child(div().text_size(SMALL_TEXT).text_color(colors.secondary).child(engine_with_version(&profile, version.as_deref()))),
                            )
                            .child(
                                default_button("connect")
                                    .w_full()
                                    .h(px(28.))
                                    .px(px(14.))
                                    .accessibility_label(tr("Connect"))
                                    .child(div().text_size(TEXT).child("↩"))
                                    .child(div().text_size(TEXT).child(tr("Connect")))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.connect(id, window, cx))),
                            )
                            .when(is_connected, |details| {
                                details.child(div().text_size(SMALL_TEXT).text_color(colors.secondary).text_center().child(tr("Connected · Click to go to its workspace")))
                            })
                            .child(div().w_full().py(px(4.)).child(separator(cx)))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.))
                                    .children(rows.into_iter().map(|(title, value, code)| self.detail_row(title, value, code, title_width, cx))),
                            ),
                    )
                    .into_any_element()
            }
        };
        div().w(DETAIL_WIDTH).flex_none().h_full().flex().flex_col().bg(ground).text_size(TEXT).child(content)
    }
}

/// The lines of the import's outcome.
fn import_summary_text(summary: &ImportSummary) -> String {
    let mut lines = vec![
        trf("Imported connections: %lld", &[&summary.imported]).to_string(),
        trf("Already in the list, skipped: %lld", &[&summary.skipped]).to_string(),
        trf("Passwords copied: %lld", &[&summary.passwords_copied]).to_string(),
    ];
    if !summary.password_errors.is_empty() {
        lines.push(String::new());
        lines.extend(summary.password_errors.iter().cloned());
    }
    lines.join("\n")
}

impl Focusable for ConnectionListView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ConnectionListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        if let Some(id) = self.selection
            && self.library.read(cx).profile(id).is_none()
        {
            self.selection = None;
        }
        let emphasized = window.is_window_active() && self.focus.is_focused(window);
        div()
            .id("connection-list")
            .key_context("ConnectionList")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Find, window, cx| this.search.update(cx, |state, cx| state.focus(window, cx))))
            .on_action(|_: &CloseTab, window, _| window.remove_window())
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| match event.keystroke.key.as_str() {
                "up" => {
                    this.move_selection(-1, cx);
                    cx.stop_propagation();
                }
                "down" => {
                    this.move_selection(1, cx);
                    cx.stop_propagation();
                }
                "enter" => {
                    if let Some(id) = this.selection {
                        this.connect(id, window, cx);
                        cx.stop_propagation();
                    }
                }
                _ => {}
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(holder_ground(colors.window, cx))
            .text_color(colors.label)
            .text_size(TEXT)
            .child(self.title_bar(cx))
            .child(div().flex().flex_1().min_h_0().child(self.category_column(cx)).child(self.profile_column(emphasized, cx)).child(self.detail_column(window, cx)))
    }
}

/// Where the window was when it last moved or changed size, fitted to its display. `None` when that display is gone.
fn saved_window_bounds(cx: &App) -> Option<(Bounds<Pixels>, DisplayId)> {
    let frame = Settings::get(cx).connection_list_frame.clone()?;
    let display = cx.displays().into_iter().find(|display| display.uuid().is_ok_and(|uuid| uuid.to_string() == frame.display))?;
    Some((fit_frame(&frame, display.visible_bounds()), display.id()))
}

/// The window's frame as the settings keep it: its bounds outside full screen, on the display it is on. `None` when
/// the display has no lasting identifier or a value is not a finite number, which the settings file could not hold.
fn window_frame(window: &Window, cx: &App) -> Option<WindowFrame> {
    let display = window.display(cx)?.uuid().ok()?.to_string();
    frame_on_display(window.window_bounds().get_bounds(), display)
}

fn frame_on_display(bounds: Bounds<Pixels>, display: String) -> Option<WindowFrame> {
    let [x, y, width, height] = [bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height].map(f32::from);
    [x, y, width, height].iter().all(|value| value.is_finite()).then_some(WindowFrame { display, x, y, width, height })
}

/// A saved frame moved and made smaller where needed so the whole window lies in `visible`, the part of its display
/// that windows use, keeping at least the window's minimum size when the display has room for it.
fn fit_frame(frame: &WindowFrame, visible: Bounds<Pixels>) -> Bounds<Pixels> {
    let width = px(frame.width).max(MIN_SIZE.width).min(visible.size.width);
    let height = px(frame.height).max(MIN_SIZE.height).min(visible.size.height);
    let x = px(frame.x).min(visible.right() - width).max(visible.left());
    let y = px(frame.y).min(visible.bottom() - height).max(visible.top());
    Bounds::new(point(x, y), size(width, height))
}

#[cfg(test)]
mod tests {
    use juiz_store::ImportSummary;
    use gpui_kit::{Bounds, point, px, size};

    use super::{fit_frame, frame_on_display, import_summary_text};
    use crate::settings::WindowFrame;

    fn frame(x: f32, y: f32, width: f32, height: f32) -> WindowFrame {
        WindowFrame { display: "display".into(), x, y, width, height }
    }

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<gpui_kit::Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    #[test]
    fn saved_frames_reopen_where_they_were_and_no_smaller_than_the_minimum() {
        let visible = bounds(0., 25., 1512., 900.);
        assert_eq!(fit_frame(&frame(100., 60., 1000., 700.), visible), bounds(100., 60., 1000., 700.));
        assert_eq!(fit_frame(&frame(100., 60., 400., 300.), visible), bounds(100., 60., 860., 480.));
    }

    #[test]
    fn saved_frames_off_the_display_are_brought_back_onto_it() {
        let visible = bounds(0., 25., 1512., 900.);
        assert_eq!(fit_frame(&frame(1480., 60., 960., 640.), visible), bounds(552., 60., 960., 640.));
        assert_eq!(fit_frame(&frame(-920., -10., 960., 640.), visible), bounds(0., 25., 960., 640.));
        assert_eq!(fit_frame(&frame(100., 60., 2000., 1200.), visible), bounds(0., 25., 1512., 900.));
    }

    #[test]
    fn window_frames_keep_finite_bounds_and_the_display() {
        assert_eq!(frame_on_display(bounds(10., 20., 960., 640.), "display".into()), Some(frame(10., 20., 960., 640.)));
        assert_eq!(frame_on_display(bounds(f32::NAN, 20., 960., 640.), "display".into()), None);
    }

    #[test]
    fn import_summaries_list_counts_then_errors() {
        let summary = ImportSummary { imported: 3, skipped: 1, passwords_copied: 2, password_errors: vec!["The ssh password of \"a\" was not copied: denied".into()] };
        let text = import_summary_text(&summary);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[0].contains('3'));
        assert!(lines[2].contains('2'));
        assert_eq!(lines[4], "The ssh password of \"a\" was not copied: denied");
    }
}
