use std::time::Duration;

use juiz_store::TagColor;
use gpui_kit::component::button::*;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::commands::{COMMANDS, CloseTab, CloseWindow, Command, display_keys, keys_from_keystroke};
use crate::connections::appearance::{CONTROL_HEIGHT, SMALL_TEXT, TEXT, push_button, segmented, sheet_field};
use crate::i18n::{tr, trf};
use crate::settings::{Appearance, KeywordCase, Settings};
use crate::theme::{CODE_FONT, color_theme, opacity_percent, palette, tag_tone, themes};
use crate::transfer::{grouped_choice, grouped_header, grouped_row, grouped_section, grouped_switch, grouped_text, stepper};
use crate::vim::{VimCommand, VimKeymap, VimKeysConflict};
use crate::workspace::format_count;

/// The height of the window's title bar, as on a standard macOS window.
const TITLE_BAR_HEIGHT: Pixels = px(28.);
const TABS: [&str; 4] = ["General", "Editor", "Table", "Shortcuts"];
const SECTION_GAP: Pixels = px(16.);
/// How long recording Vim keys waits for a second key before keeping the first one alone.
const VIM_SECOND_KEY_WAIT: Duration = Duration::from_secs(1);

/// The Settings window, once it is open.
struct SettingsWindowRef(AnyWindowHandle);

impl Global for SettingsWindowRef {}

/// Opens the Settings window, or brings it forward.
pub fn show_settings(cx: &mut App) {
    show_settings_tab(0, cx);
}

/// Opens the Settings window on a tab: 0 General, 1 Editor, 2 Table, 3 Shortcuts.
pub fn show_settings_tab(tab: usize, cx: &mut App) {
    if let Some(existing) = cx.try_global::<SettingsWindowRef>().map(|existing| existing.0) {
        let shown = existing.update(cx, |root, window, cx| {
            if let Ok(view) = root.downcast::<gpui_kit::base::Root>()
                && let Ok(settings) = view.read(cx).view().clone().downcast::<SettingsWindow>()
            {
                settings.update(cx, |settings, cx| {
                    settings.tab = tab;
                    cx.notify();
                });
            }
            window.activate_window();
        });
        if shown.is_ok() {
            return;
        }
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(640.), px(520.) + TITLE_BAR_HEIGHT), cx))),
        window_min_size: Some(size(px(560.), px(440.) + TITLE_BAR_HEIGHT)),
        titlebar: Some(TitlebarOptions { title: Some(tr("Settings")), appears_transparent: true, traffic_light_position: Some(point(px(7.), px(6.))) }),
        is_minimizable: false,
        ..TitleBar::window_options()
    };
    if let Ok((window, _)) = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| SettingsWindow::new(tab, window, cx))) {
        cx.set_global(SettingsWindowRef(window));
    }
}

/// Settings: General, Editor, Table and Shortcuts.
pub struct SettingsWindow {
    tab: usize,
    search: Entity<InputState>,
    /// The category of the Shortcuts tab whose commands are listed, by its place in [`shortcut_categories`].
    shortcut_category: usize,
    /// The window opacity in percent.
    opacity: Entity<SliderState>,
    recording: Option<&'static str>,
    vim_recording: Option<VimRecording>,
    message: Option<SharedString>,
    font_families: Vec<String>,
    focus: FocusHandle,
    _recorder: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

/// Vim keys being recorded: the command, its first key once typed, and the wait for a second key.
struct VimRecording {
    command: VimCommand,
    first: Option<char>,
    _wait: Option<Task<()>>,
}

impl SettingsWindow {
    fn new(tab: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search commands")));
        let percent = f32::from(opacity_percent(Settings::get(cx).window_opacity));
        let opacity = cx.new(|_| SliderState::new().min(Settings::MIN_WINDOW_OPACITY * 100.).max(Settings::OPAQUE * 100.).step(1.).default_value(percent));
        let subscriptions = vec![
            cx.observe_global::<Settings>(|_, cx| cx.notify()),
            cx.observe_global_in::<Settings>(window, |this, window, cx| {
                let percent = f32::from(opacity_percent(Settings::get(cx).window_opacity));
                this.opacity.update(cx, |slider, cx| {
                    if (slider.value().end() - percent).abs() >= 0.5 {
                        slider.set_value(percent, window, cx);
                    }
                });
            }),
            cx.subscribe(&opacity, |_, _, event: &SliderEvent, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                let opacity = value.end() / 100.;
                Settings::update(cx, |settings| settings.window_opacity = opacity);
            }),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        let font_families = monospaced_font_families(cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self { tab, search, shortcut_category: 0, opacity, recording: None, vim_recording: None, message: None, font_families, focus, _recorder: None, _subscriptions: subscriptions }
    }

    /// A section of the grouped form with its heading above it.
    fn titled_section(title: SharedString, rows: Vec<AnyElement>, cx: &App) -> Div {
        div().flex().flex_col().child(grouped_header(title)).child(grouped_section(rows, cx))
    }

    fn switch(id: &'static str, checked: bool, apply: fn(&mut Settings, bool), cx: &App) -> impl IntoElement {
        grouped_switch(
            id,
            checked,
            false,
            move |checked, _, cx| {
                let checked = *checked;
                Settings::update(cx, |settings| apply(settings, checked))
            },
            cx,
        )
    }

    /// A pop-up listing `choices` with the current one checked.
    fn choice<T: Copy + PartialEq + 'static>(id: &'static str, current: T, choices: Vec<(T, SharedString)>, disabled: bool, apply: fn(&mut Settings, T), cx: &App) -> AnyElement {
        grouped_choice(id, current, choices, disabled, move |value, _, cx| Settings::update(cx, |settings| apply(settings, value)), cx)
    }

    /// The stepper of a size in points, kept within `range`.
    fn size_stepper(id: &'static str, value: f32, range: (f32, f32), apply: fn(&mut Settings, f32), cx: &App) -> impl IntoElement {
        stepper(
            id,
            value > range.0,
            value < range.1,
            move |up, _, cx| Settings::update(cx, |settings| apply(settings, if up { (value + 1.).min(range.1) } else { (value - 1.).max(range.0) })),
            cx,
        )
    }

    /// The themes of the light or the dark appearance, as the choices of a pop-up.
    fn theme_choices(dark: bool) -> Vec<(&'static str, SharedString)> {
        themes(dark).map(|theme| (theme.id, SharedString::from(theme.name))).collect()
    }

    fn general(&self, cx: &mut Context<Self>) -> AnyElement {
        let settings = Settings::get(cx).clone();
        div()
            .flex()
            .flex_col()
            .gap(SECTION_GAP)
            .child(grouped_section(
                vec![
                    grouped_row(
                        tr("Appearance"),
                        Self::choice("appearance", settings.appearance, Appearance::ALL.iter().map(|value| (*value, tr(value.title()))).collect(), false, |settings, value| settings.appearance = value, cx),
                    ),
                    grouped_row(
                        tr("Light Theme"),
                        Self::choice(
                            "light-theme",
                            color_theme(&settings.light_theme, false).id,
                            Self::theme_choices(false),
                            false,
                            |settings, id| settings.light_theme = id.into(),
                            cx,
                        ),
                    ),
                    grouped_row(
                        tr("Dark Theme"),
                        Self::choice("dark-theme", color_theme(&settings.dark_theme, true).id, Self::theme_choices(true), false, |settings, id| settings.dark_theme = id.into(), cx),
                    ),
                    grouped_row(
                        tr("Opacity"),
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(Slider::new(&self.opacity).w(px(160.)))
                            .child(div().w(px(36.)).text_right().child(format!("{}%", opacity_percent(settings.window_opacity)))),
                    ),
                    grouped_row(
                        tr("Blur"),
                        grouped_switch(
                            "window-blur",
                            settings.window_blur,
                            settings.window_opacity >= Settings::OPAQUE,
                            |checked, _, cx| {
                                let checked = *checked;
                                Settings::update(cx, |settings| settings.window_blur = checked)
                            },
                            cx,
                        ),
                    ),
                ],
                cx,
            ))
            .child(Self::titled_section(
                tr("Notifications"),
                vec![
                    grouped_row(
                        tr("Notify when a long query, dump, restore, export or import finishes"),
                        Self::switch("notify", settings.notifies_on_completion, |settings, checked| settings.notifies_on_completion = checked, cx),
                    ),
                    grouped_row(
                        tr("When it takes at least"),
                        Self::choice(
                            "notify-after",
                            settings.notify_after_seconds,
                            Settings::NOTIFY_AFTER_SECONDS.iter().map(|seconds| (*seconds, trf("%lld seconds", &[seconds]))).collect(),
                            !settings.notifies_on_completion,
                            |settings, value| settings.notify_after_seconds = value,
                            cx,
                        ),
                    ),
                ],
                cx,
            ))
            .into_any_element()
    }

    fn editor(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let settings = Settings::get(cx).clone();
        let mut fonts: Vec<(usize, SharedString)> = vec![(0, tr("IBM Plex Mono (standard)"))];
        fonts.extend(self.font_families.iter().enumerate().map(|(index, family)| (index + 1, SharedString::from(family.clone()))));
        let current_font = self.font_families.iter().position(|family| *family == settings.editor_font_family).map_or(0, |index| index + 1);
        let families = self.font_families.clone();
        let font_family: SharedString = if settings.editor_font_family.is_empty() { CODE_FONT.into() } else { settings.editor_font_family.clone().into() };
        let font_choice = grouped_choice(
            "editor-font",
            current_font,
            fonts,
            false,
            move |index, _, cx| {
                let family = if index == 0 { String::new() } else { families.get(index - 1).cloned().unwrap_or_default() };
                Settings::update(cx, |settings| settings.editor_font_family = family)
            },
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap(SECTION_GAP)
            .child(Self::titled_section(
                tr("Font"),
                vec![
                    grouped_row(tr("Font"), font_choice),
                    grouped_row(
                        trf("Size: %lld pt", &[&(settings.editor_font_size as i32)]),
                        Self::size_stepper("editor-size", settings.editor_font_size, (9., 32.), |settings, value| settings.editor_font_size = value, cx),
                    ),
                    grouped_text(
                        div()
                            .font_family(font_family)
                            .text_size(px(settings.editor_font_size))
                            .text_color(colors.secondary)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child("SELECT name FROM users WHERE id = 1;"),
                    ),
                ],
                cx,
            ))
            .child(Self::titled_section(
                tr("Keys"),
                vec![
                    grouped_row(SharedString::from("Vim mode"), Self::switch("vim", settings.vim_key_bindings, |settings, checked| settings.vim_key_bindings = checked, cx)),
                ],
                cx,
            ))
            .child(Self::titled_section(
                tr("Checks"),
                vec![
                    grouped_row(tr("Underline errors"), Self::switch("diagnostics", settings.shows_diagnostics, |settings, checked| settings.shows_diagnostics = checked, cx)),
                ],
                cx,
            ))
            .child(Self::titled_section(
                SharedString::from("Format"),
                vec![
                    grouped_row(
                        tr("Keywords"),
                        Self::choice("keyword-case", settings.keyword_case, KeywordCase::ALL.iter().map(|value| (*value, tr(value.title()))).collect(), false, |settings, value| settings.keyword_case = value, cx),
                    ),
                ],
                cx,
            ))
            .into_any_element()
    }

    fn table(&self, cx: &mut Context<Self>) -> AnyElement {
        let settings = Settings::get(cx).clone();
        div()
            .flex()
            .flex_col()
            .gap(SECTION_GAP)
            .child(grouped_section(
                vec![
                    grouped_row(
                        trf("Font size: %lld pt", &[&(settings.grid_font_size as i32)]),
                        Self::size_stepper("grid-size", settings.grid_font_size, (12., 24.), |settings, value| settings.grid_font_size = value, cx),
                    ),
                ],
                cx,
            ))
            .child(grouped_section(
                vec![
                    grouped_row(
                        tr("Rows per page"),
                        Self::choice(
                            "page-size",
                            settings.table_page_size,
                            Settings::TABLE_PAGE_SIZES.iter().map(|size| (*size, SharedString::from(format_count(*size as i64)))).collect(),
                            false,
                            |settings, value| settings.table_page_size = value,
                            cx,
                        ),
                    ),
                    grouped_row(
                        tr("Most rows in an SQL result"),
                        Self::choice(
                            "row-limit",
                            settings.query_row_limit,
                            Settings::QUERY_ROW_LIMITS.iter().map(|limit| (*limit, SharedString::from(format_count(*limit as i64)))).collect(),
                            false,
                            |settings, value| settings.query_row_limit = value,
                            cx,
                        ),
                    ),
                ],
                cx,
            ))
            .into_any_element()
    }

    /// Records the next keystroke in this window as the shortcut of `id`. Keystrokes are taken before key bindings
    /// run, so shortcuts already in use, such as ⌘Q or ⌘W, are recorded or refused instead of carried out.
    fn start_recording(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.vim_recording = None;
        self.recording = Some(id);
        self.take_keystrokes(window, cx);
    }

    /// Records the next one or two characters typed in this window as the keys of the Vim `command`. A single
    /// key is kept after a pause or with Return.
    fn start_vim_recording(&mut self, command: VimCommand, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = None;
        self.vim_recording = Some(VimRecording { command, first: None, _wait: None });
        self.take_keystrokes(window, cx);
    }

    /// Hands the keystrokes typed in this window to [`Self::record`] until recording stops.
    fn take_keystrokes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let recording_window = window.window_handle();
        let view = cx.weak_entity();
        self.message = None;
        self._recorder = Some(cx.intercept_keystrokes(move |event: &KeystrokeEvent, window: &mut Window, cx: &mut App| {
            if window.window_handle() != recording_window || event.keystroke.is_modifier_key() {
                return;
            }
            if view.update(cx, |view, cx| view.record(&event.keystroke, cx)).is_ok() {
                cx.stop_propagation();
            }
        }));
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn stop_recording(&mut self) {
        self.recording = None;
        self.vim_recording = None;
        self._recorder = None;
    }

    fn record(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        if self.vim_recording.is_some() {
            self.record_vim(keystroke, cx);
            return;
        }
        let Some(id) = self.recording else {
            return;
        };
        match keystroke.key.as_str() {
            "escape" if !keystroke.modifiers.modified() => {
                self.stop_recording();
            }
            "backspace" | "delete" if !keystroke.modifiers.modified() => {
                Settings::update(cx, |settings| {
                    settings.shortcuts.insert(id.to_string(), String::new());
                });
                self.stop_recording();
            }
            _ => {
                let Some(keys) = keys_from_keystroke(keystroke) else {
                    self.message = Some(tr("Use ⌘ or ⌃ with the key, or a function key."));
                    cx.notify();
                    return;
                };
                let settings = Settings::get(cx).clone();
                if let Some(other) = COMMANDS.iter().find(|command| command.id != id && command.keys(&settings) == keys) {
                    self.message = Some(trf("%@ is already used by “%@”.", &[&display_keys(&keys), &other.path_title()]));
                    cx.notify();
                    return;
                }
                let default = crate::commands::command(id).map(Command::default_keys).unwrap_or_default();
                Settings::update(cx, |settings| {
                    if keys == default {
                        settings.shortcuts.remove(id);
                    } else {
                        settings.shortcuts.insert(id.to_string(), keys);
                    }
                });
                self.stop_recording();
            }
        }
        self.message = None;
        cx.notify();
    }

    /// Records a keystroke as a key of the Vim command being recorded: the first key waits for a second one,
    /// Return keeps the first key alone, and Esc stops recording.
    fn record_vim(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(recording) = self.vim_recording.as_mut() else {
            return;
        };
        let modifiers = keystroke.modifiers;
        let plain = !(modifiers.platform || modifiers.control || modifiers.alt || modifiers.function);
        let typed = keystroke
            .key_char
            .as_deref()
            .filter(|typed| plain && VimKeymap::is_valid(typed) && typed.chars().count() == 1)
            .and_then(|typed| typed.chars().next());
        match (keystroke.key.as_str(), recording.first, typed) {
            ("escape", _, _) if plain => {
                self.stop_recording();
                self.message = None;
            }
            ("enter", Some(first), _) if plain => self.save_vim_keys(first.to_string(), cx),
            (_, None, Some(character)) => {
                recording.first = Some(character);
                recording._wait = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(VIM_SECOND_KEY_WAIT).await;
                    let _ = this.update(cx, |this, cx| this.keep_first_vim_key(cx));
                }));
                self.message = None;
            }
            (_, Some(first), Some(character)) => self.save_vim_keys(String::from_iter([first, character]), cx),
            _ => self.message = Some(tr("Type one or two keys without ⌘, ⌃ or ⌥.")),
        }
        cx.notify();
    }

    /// Keeps the first key typed as the Vim command's keys when no second key came in time.
    fn keep_first_vim_key(&mut self, cx: &mut Context<Self>) {
        if let Some(first) = self.vim_recording.as_ref().and_then(|recording| recording.first) {
            self.save_vim_keys(first.to_string(), cx);
            cx.notify();
        }
    }

    /// Gives `keys` to the Vim command being recorded and stops recording, or says why they cannot be given and
    /// waits for other keys.
    fn save_vim_keys(&mut self, keys: String, cx: &mut Context<Self>) {
        let Some(recording) = self.vim_recording.as_mut() else {
            return;
        };
        let command = recording.command;
        let keymap = VimKeymap::new(&Settings::get(cx).vim_keys);
        if let Some(conflict) = keymap.conflict(command, &keys) {
            recording.first = None;
            recording._wait = None;
            self.message = Some(vim_conflict_message(&keys, conflict, &keymap));
            return;
        }
        Settings::update(cx, |settings| {
            if keys == command.default_keys() {
                settings.vim_keys.remove(command.id());
            } else {
                settings.vim_keys.insert(command.id().to_string(), keys);
            }
        });
        self.stop_recording();
        self.message = None;
    }

    /// Puts back the default keys of the Vim `command`, unless another command now has keys that clash with them.
    fn revert_vim_keys(&mut self, command: VimCommand, cx: &mut Context<Self>) {
        let keymap = VimKeymap::new(&Settings::get(cx).vim_keys);
        if let Some(conflict) = keymap.conflict(command, command.default_keys()) {
            self.message = Some(vim_conflict_message(command.default_keys(), conflict, &keymap));
        } else {
            Settings::update(cx, |settings| {
                settings.vim_keys.remove(command.id());
            });
            self.message = None;
        }
        cx.notify();
    }

    /// The row of a Vim command in the Shortcuts tab.
    fn vim_row(&self, command: VimCommand, keymap: &VimKeymap, cx: &Context<Self>) -> AnyElement {
        let id = command.id();
        let keys = keymap.keys(command);
        let recording = self.vim_recording.as_ref().filter(|recording| recording.command == command);
        let label: SharedString = match recording {
            Some(VimRecording { first: Some(first), .. }) => format!("{first}…").into(),
            Some(_) => tr("Type a shortcut…"),
            None => keys.to_string().into(),
        };
        key_row(
            tr(command.title()),
            record_button(SharedString::from(format!("record-vim-{id}")), label, recording.is_some())
                .tooltip(tr("Click, then type one or two keys. One key is kept after a second or with Return; Esc cancels."))
                .on_click(cx.listener(move |this, _, window, cx| this.start_vim_recording(command, window, cx))),
            revert_button(SharedString::from(format!("revert-vim-{id}")), keys == command.default_keys(), command.default_keys().into())
                .on_click(cx.listener(move |this, _, _, cx| this.revert_vim_keys(command, cx))),
            cx,
        )
    }

    fn shortcuts(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let settings = Settings::get(cx).clone();
        let needle = self.search.read(cx).value().trim().to_lowercase();
        let searching = !needle.is_empty();
        let categories = shortcut_categories();
        let category = categories.get(self.shortcut_category).copied().unwrap_or(VIM_CATEGORY);
        let mut rows: Vec<AnyElement> = COMMANDS
            .iter()
            .filter(|command| {
                if searching {
                    command.path_title().to_lowercase().contains(&needle) || display_keys(command.keys(&settings)).to_lowercase().contains(&needle)
                } else {
                    command.menu == category
                }
            })
            .map(|command| {
                let id = command.id;
                let keys = command.keys(&settings);
                let is_recording = self.recording == Some(id);
                let label: SharedString = if is_recording {
                    tr("Type a shortcut…")
                } else if keys.is_empty() {
                    tr("None")
                } else {
                    display_keys(keys).into()
                };
                let is_default = keys == command.default_keys();
                let default_label: SharedString = if command.default_keys().is_empty() { tr("None") } else { display_keys(command.default_keys()).into() };
                key_row(
                    if searching { command.path_title() } else { tr(command.title) },
                    record_button(SharedString::from(format!("record-{id}")), label, is_recording)
                        .tooltip(tr("Click, then press the new shortcut. Esc cancels; Delete removes the shortcut."))
                        .on_click(cx.listener(move |this, _, window, cx| this.start_recording(id, window, cx))),
                    revert_button(SharedString::from(format!("revert-{id}")), is_default, default_label).on_click(move |_, _, cx| {
                        Settings::update(cx, |settings| {
                            settings.shortcuts.remove(id);
                        })
                    }),
                    cx,
                )
            })
            .collect();
        let keymap = VimKeymap::new(&settings.vim_keys);
        if searching {
            let vim_commands = vim_commands_matching(&needle, &keymap);
            if !vim_commands.is_empty() {
                rows.push(
                    div()
                        .flex()
                        .items_center()
                        .px(px(8.))
                        .h(px(26.))
                        .border_b_1()
                        .border_color(colors.separator)
                        .bg(colors.window)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(VIM_CATEGORY)
                        .into_any_element(),
                );
                rows.extend(vim_commands.into_iter().map(|command| self.vim_row(command, &keymap, cx)));
            }
        } else if category == VIM_CATEGORY {
            rows.extend(VimCommand::ALL.into_iter().map(|command| self.vim_row(command, &keymap, cx)));
        }
        let category_items: Vec<AnyElement> = categories
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let chosen = !searching && index == self.shortcut_category;
                let label: SharedString = if *name == VIM_CATEGORY { SharedString::from(VIM_CATEGORY) } else { tr(name) };
                div()
                    .id(("shortcut-category", index))
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(26.))
                    .mx(px(4.))
                    .px(px(8.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .when(chosen, |item| item.bg(colors.selection).text_color(colors.selection_text).font_weight(FontWeight::SEMIBOLD))
                    .when(!chosen, |item| item.hover(|item| item.bg(colors.hover)))
                    .on_click(cx.listener(move |this, _, window, cx| this.show_shortcut_category(index, window, cx)))
                    .child(label)
                    .into_any_element()
            })
            .collect();
        let orange = tag_tone(TagColor::Orange, cx).dot;
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .size_full()
            .child(sheet_field(&self.search, cx).cleanable(true))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("shortcut-categories")
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(px(150.))
                            .py(px(4.))
                            .overflow_y_scroll()
                            .rounded(px(4.))
                            .border_1()
                            .border_color(colors.separator)
                            .bg(colors.content)
                            .children(category_items),
                    )
                    .child(div().id("shortcut-list").flex_1().min_w_0().overflow_y_scroll().rounded(px(4.)).border_1().border_color(colors.separator).bg(colors.content).children(rows)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_h(CONTROL_HEIGHT)
                    .children(self.message.clone().map(|message| {
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.))
                            .text_size(SMALL_TEXT)
                            .text_color(orange)
                            .child(Icon::new(IconName::TriangleAlert).size(px(13.)))
                            .child(message)
                    }))
                    .child(div().flex_1())
                    .child(push_button("restore-defaults").label(tr("Restore All Defaults")).on_click(|_, _, cx| {
                        Settings::update(cx, |settings| {
                            settings.shortcuts.clear();
                            settings.vim_keys.clear();
                        })
                    })),
            )
            .into_any_element()
    }
}

impl SettingsWindow {
    /// Lists the commands of the category at `index` of [`shortcut_categories`], clearing the search.
    fn show_shortcut_category(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_category = index;
        self.stop_recording();
        self.search.update(cx, |search, cx| search.set_value("", window, cx));
        cx.notify();
    }

    /// The four tabs as a segmented control centered on the top edge of the box holding the shown tab.
    fn tab_view(&self, content: AnyElement, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let tabs = segmented(
            "settings-tab",
            TABS.iter().map(|title| tr(title)).collect(),
            self.tab,
            px(20.),
            false,
            false,
            cx.listener(|this, index: &usize, _, cx| {
                this.tab = *index;
                this.stop_recording();
                cx.notify();
            }),
            cx,
        );
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .pt(px(12.))
            .child(div().flex().flex_col().flex_1().min_h_0().pt(px(12.)).rounded(px(6.)).border_1().border_color(colors.separator).child(content))
            .child(div().absolute().top_0().left_0().right_0().flex().justify_center().child(tabs))
    }
}

/// A row of the Shortcuts tab: the title, then the button that records new keys and the one that puts back the
/// default.
fn key_row(title: SharedString, record: Button, revert: Button, cx: &App) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .h(px(26.))
        .border_b_1()
        .border_color(palette(cx).separator)
        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(title))
        .child(record)
        .child(revert)
        .into_any_element()
}

/// The button that records new keys, showing the keys in use or what recording waits for.
fn record_button(id: SharedString, label: SharedString, is_recording: bool) -> Button {
    push_button(id).min_w(px(120.)).selected(is_recording).label(label)
}

/// The button that puts back the default keys, named in its tooltip.
fn revert_button(id: SharedString, is_default: bool, default_label: SharedString) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .size(CONTROL_HEIGHT)
        .icon(IconName::Undo2)
        .disabled(is_default)
        .tooltip(trf("Back to the default (%@)", &[&default_label]))
}

/// "Vim › Move Left" in the user's language.
fn vim_path_title(command: VimCommand) -> SharedString {
    SharedString::from(format!("Vim › {}", tr(command.title())))
}

/// The Vim commands whose title or keys hold `needle`, given in lower case.
fn vim_commands_matching(needle: &str, keymap: &VimKeymap) -> Vec<VimCommand> {
    VimCommand::ALL
        .into_iter()
        .filter(|command| {
            needle.is_empty() || vim_path_title(*command).to_lowercase().contains(needle) || keymap.keys(*command).to_lowercase().contains(needle)
        })
        .collect()
}

/// Why `keys` cannot be given to a Vim command.
fn vim_conflict_message(keys: &str, conflict: VimKeysConflict, keymap: &VimKeymap) -> SharedString {
    match conflict {
        VimKeysConflict::SameKeys(other) => trf("%@ is already used by “%@”.", &[&keys, &vim_path_title(other)]),
        VimKeysConflict::SameFirstKey(other) => {
            trf("%@ and %@ of “%@” start with the same key.", &[&keys, &keymap.keys(other), &vim_path_title(other)])
        }
    }
}

/// Installed font families whose letters all have the same width, besides the bundled code font.
fn monospaced_font_families(cx: &App) -> Vec<String> {
    let text_system = cx.text_system();
    let mut families: Vec<String> = text_system
        .all_font_names()
        .into_iter()
        .filter(|name| name != CODE_FONT && !name.starts_with('.'))
        .filter(|name| {
            let font_id = text_system.resolve_font(&font(SharedString::from(name.clone())));
            let narrow = text_system.advance(font_id, px(12.), 'i').map(|size| size.width);
            let wide = text_system.advance(font_id, px(12.), 'W').map(|size| size.width);
            matches!((narrow, wide), (Ok(narrow), Ok(wide)) if narrow > px(0.) && (narrow - wide).abs() < px(0.01))
        })
        .collect();
    families.sort_by_key(|name| name.to_lowercase());
    families.dedup();
    families
}

impl Focusable for SettingsWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let content = match self.tab {
            1 => self.editor(cx),
            2 => self.table(cx),
            3 => self.shortcuts(cx),
            _ => self.general(cx),
        };
        let content = if self.tab == 3 {
            div().flex().flex_col().flex_1().min_h_0().px(px(12.)).pt(px(8.)).pb(px(12.)).child(content).into_any_element()
        } else {
            div().id("settings-content").flex_1().min_h_0().overflow_y_scroll().px(px(20.)).pt(px(10.)).pb(px(20.)).child(content).into_any_element()
        };
        div()
            .track_focus(&self.focus)
            .on_action(|_: &CloseTab, window, _| window.remove_window())
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.window)
            .text_color(colors.label)
            .text_size(TEXT)
            .child(
                TitleBar::new()
                    .h(TITLE_BAR_HEIGHT)
                    .pl(px(0.))
                    .bg(colors.window)
                    .border_color(colors.separator)
                    .child(div().flex().w_full().justify_center().text_size(TEXT).font_weight(FontWeight::SEMIBOLD).child(tr("Settings"))),
            )
            .child(div().flex().flex_col().flex_1().min_h_0().p(px(12.)).child(self.tab_view(content, cx)))
    }
}

#[cfg(all(test, feature = "snapshot"))]
mod interaction_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::{Entity, KeyBinding, TestAppContext, VisualTestContext, actions};

    use super::{SettingsWindow, VIM_CATEGORY, VIM_SECOND_KEY_WAIT, shortcut_categories, vim_commands_matching};
    use crate::commands::CloseWindow;
    use crate::settings::Settings;
    use crate::vim::{VimCommand, VimKeymap};

    actions!(settings_window_tests, [Probe]);

    /// The Shortcuts tab in a test window, with `keys` bound to a command that sets the returned flag when it runs.
    fn shortcuts_on_screen<'a>(cx: &'a mut TestAppContext, keys: &'static str) -> (Entity<SettingsWindow>, &'a mut VisualTestContext, Rc<Cell<bool>>) {
        let ran = Rc::new(Cell::new(false));
        let flag = ran.clone();
        cx.update(|cx| {
            gpui_kit::component::init(cx);
            cx.set_global(Settings::default());
            cx.bind_keys([KeyBinding::new(keys, Probe, None)]);
            cx.on_action(move |_: &Probe, _| flag.set(true));
        });
        let (view, cx) = cx.add_window_view(|window, cx| SettingsWindow::new(3, window, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        (view, cx, ran)
    }

    fn start_recording(view: &Entity<SettingsWindow>, id: &'static str, cx: &mut VisualTestContext) {
        cx.update(|window, cx| view.update(cx, |view, cx| view.start_recording(id, window, cx)));
    }

    fn shortcut(id: &str, cx: &mut VisualTestContext) -> Option<String> {
        cx.read(|cx| Settings::get(cx).shortcuts.get(id).cloned())
    }

    #[test]
    fn categories_follow_the_menu_bar_and_end_with_vim() {
        let categories = shortcut_categories();
        assert_eq!(categories.first(), Some(&"Juiz"));
        assert_eq!(categories.last(), Some(&VIM_CATEGORY));
        let unique: std::collections::HashSet<_> = categories.iter().collect();
        assert_eq!(unique.len(), categories.len());
        assert!(crate::commands::COMMANDS.iter().all(|command| categories.contains(&command.menu)));
    }

    #[test]
    fn choosing_a_category_clears_the_search() {
        let mut cx = TestAppContext::single();
        let (view, cx, _) = shortcuts_on_screen(&mut cx, "cmd-k");
        cx.update(|window, cx| view.update(cx, |view, cx| view.search.update(cx, |search, cx| search.set_value("run", window, cx))));
        let vim = shortcut_categories().len() - 1;
        cx.update(|window, cx| view.update(cx, |view, cx| view.show_shortcut_category(vim, window, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(view.read_with(cx, |view, cx| (view.shortcut_category, view.search.read(cx).value().to_string())), (vim, String::new()));
    }

    #[test]
    fn a_bound_keystroke_is_recorded_instead_of_run() {
        let mut cx = TestAppContext::single();
        let (view, cx, ran) = shortcuts_on_screen(&mut cx, "cmd-k");
        start_recording(&view, "query.format", cx);
        cx.simulate_keystrokes("cmd-k");
        assert!(!ran.get());
        assert_eq!(shortcut("query.format", cx).as_deref(), Some("cmd-k"));
        assert_eq!(view.read_with(cx, |view, _| view.recording), None);
    }

    #[test]
    fn a_shortcut_in_use_is_refused_without_running_it() {
        let mut cx = TestAppContext::single();
        let (view, cx, ran) = shortcuts_on_screen(&mut cx, "cmd-q");
        start_recording(&view, "query.format", cx);
        cx.simulate_keystrokes("cmd-q");
        assert!(!ran.get());
        assert_eq!(shortcut("query.format", cx), None);
        assert_eq!(view.read_with(cx, |view, _| (view.recording, view.message.is_some())), (Some("query.format"), true));
    }

    #[test]
    fn keystrokes_run_their_commands_again_once_recording_stops() {
        let mut cx = TestAppContext::single();
        let (view, cx, ran) = shortcuts_on_screen(&mut cx, "cmd-k");
        start_recording(&view, "query.format", cx);
        cx.simulate_keystrokes("escape");
        assert_eq!(view.read_with(cx, |view, _| view.recording), None);
        cx.simulate_keystrokes("cmd-k");
        assert!(ran.get());
        assert_eq!(shortcut("query.format", cx), None);
    }

    #[test]
    fn close_window_closes_settings() {
        let mut cx = TestAppContext::single();
        let (_view, cx, _) = shortcuts_on_screen(&mut cx, "cmd-k");
        cx.dispatch_action(CloseWindow);
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
    }

    fn start_vim_recording(view: &Entity<SettingsWindow>, command: VimCommand, cx: &mut VisualTestContext) {
        cx.update(|window, cx| view.update(cx, |view, cx| view.start_vim_recording(command, window, cx)));
    }

    fn vim_keys(id: &str, cx: &mut VisualTestContext) -> Option<String> {
        cx.read(|cx| Settings::get(cx).vim_keys.get(id).cloned())
    }

    /// Whether Vim keys are being recorded, and the first key once typed.
    fn vim_recording(view: &Entity<SettingsWindow>, cx: &mut VisualTestContext) -> Option<Option<char>> {
        view.read_with(cx, |view, _| view.vim_recording.as_ref().map(|recording| recording.first))
    }

    fn message(view: &Entity<SettingsWindow>, cx: &mut VisualTestContext) -> Option<String> {
        view.read_with(cx, |view, _| view.message.as_ref().map(ToString::to_string))
    }

    #[test]
    fn one_vim_key_is_kept_after_a_pause() {
        let mut cx = TestAppContext::single();
        let (view, cx, _) = shortcuts_on_screen(&mut cx, "cmd-k");
        start_vim_recording(&view, VimCommand::Left, cx);
        cx.simulate_keystrokes("n");
        assert_eq!(vim_recording(&view, cx), Some(Some('n')));
        assert_eq!(vim_keys("left", cx), None);
        cx.executor().advance_clock(VIM_SECOND_KEY_WAIT);
        cx.run_until_parked();
        assert_eq!(vim_keys("left", cx).as_deref(), Some("n"));
        assert_eq!(vim_recording(&view, cx), None);
    }

    #[test]
    fn two_vim_keys_are_recorded_together() {
        let mut cx = TestAppContext::single();
        let (view, cx, _) = shortcuts_on_screen(&mut cx, "cmd-k");
        start_vim_recording(&view, VimCommand::Left, cx);
        cx.simulate_keystrokes("z Z");
        assert_eq!(vim_keys("left", cx).as_deref(), Some("zZ"));
        assert_eq!(vim_recording(&view, cx), None);
    }

    #[test]
    fn return_keeps_one_vim_key_at_once() {
        let mut cx = TestAppContext::single();
        let (view, cx, _) = shortcuts_on_screen(&mut cx, "cmd-k");
        start_vim_recording(&view, VimCommand::Insert, cx);
        cx.simulate_keystrokes("I enter");
        assert_eq!(vim_keys("insert", cx).as_deref(), Some("I"));
        assert_eq!(vim_recording(&view, cx), None);
    }

    #[test]
    fn clashing_vim_keys_are_refused_and_recording_goes_on() {
        let mut cx = TestAppContext::single();
        let (view, cx, ran) = shortcuts_on_screen(&mut cx, "cmd-k");
        start_vim_recording(&view, VimCommand::Left, cx);
        cx.simulate_keystrokes("l enter");
        assert!(message(&view, cx).is_some_and(|message| message.contains("Vim › Move Right")));
        assert_eq!(vim_recording(&view, cx), Some(None));
        cx.simulate_keystrokes("d");
        cx.executor().advance_clock(VIM_SECOND_KEY_WAIT);
        cx.run_until_parked();
        assert!(message(&view, cx).is_some_and(|message| message.contains("Vim › Delete Line")));
        assert_eq!(vim_recording(&view, cx), Some(None));
        cx.simulate_keystrokes("cmd-k");
        assert!(!ran.get());
        assert!(message(&view, cx).is_some());
        cx.simulate_keystrokes("n enter");
        assert_eq!(vim_keys("left", cx).as_deref(), Some("n"));
        assert_eq!(message(&view, cx), None);
    }

    #[test]
    fn escape_cancels_vim_recording() {
        let mut cx = TestAppContext::single();
        let (view, cx, _) = shortcuts_on_screen(&mut cx, "cmd-k");
        start_vim_recording(&view, VimCommand::Left, cx);
        cx.simulate_keystrokes("n escape");
        assert_eq!(vim_recording(&view, cx), None);
        cx.executor().advance_clock(VIM_SECOND_KEY_WAIT);
        cx.run_until_parked();
        assert_eq!(vim_keys("left", cx), None);
    }

    #[test]
    fn the_default_vim_keys_remove_the_change() {
        let mut cx = TestAppContext::single();
        let (view, cx, _) = shortcuts_on_screen(&mut cx, "cmd-k");
        cx.update(|_, cx| {
            Settings::update(cx, |settings| {
                settings.vim_keys.insert("left".into(), "n".into());
            })
        });
        start_vim_recording(&view, VimCommand::Left, cx);
        cx.simulate_keystrokes("h enter");
        assert_eq!(vim_keys("left", cx), None);
    }

    #[test]
    fn reverting_vim_keys_that_another_command_took_is_refused() {
        let mut cx = TestAppContext::single();
        let (view, cx, _) = shortcuts_on_screen(&mut cx, "cmd-k");
        cx.update(|_, cx| {
            Settings::update(cx, |settings| {
                settings.vim_keys.insert("left".into(), "n".into());
                settings.vim_keys.insert("right".into(), "h".into());
            })
        });
        cx.update(|_, cx| view.update(cx, |view, cx| view.revert_vim_keys(VimCommand::Left, cx)));
        assert_eq!(vim_keys("left", cx).as_deref(), Some("n"));
        assert!(message(&view, cx).is_some_and(|message| message.contains("Vim › Move Right")));
        cx.update(|_, cx| view.update(cx, |view, cx| view.revert_vim_keys(VimCommand::Right, cx)));
        cx.update(|_, cx| view.update(cx, |view, cx| view.revert_vim_keys(VimCommand::Left, cx)));
        assert!(cx.read(|cx| Settings::get(cx).vim_keys.is_empty()));
        assert_eq!(message(&view, cx), None);
    }

    #[test]
    fn the_search_finds_vim_commands_by_title_and_keys() {
        let keymap = VimKeymap::default();
        assert_eq!(vim_commands_matching("", &keymap).len(), VimCommand::ALL.len());
        assert_eq!(vim_commands_matching("vim", &keymap).len(), VimCommand::ALL.len());
        assert_eq!(vim_commands_matching("left", &keymap), vec![VimCommand::Left]);
        assert_eq!(vim_commands_matching("gg", &keymap), vec![VimCommand::FirstLine]);
        assert!(vim_commands_matching("zz", &keymap).is_empty());
    }
}

/// The name of the Shortcuts tab's category holding the Vim keys.
const VIM_CATEGORY: &str = "Vim";

/// The categories of the Shortcuts tab: the menus of the commands in menu bar order, then Vim.
fn shortcut_categories() -> Vec<&'static str> {
    let mut categories: Vec<&'static str> = Vec::new();
    for command in COMMANDS.iter() {
        if !categories.contains(&command.menu) {
            categories.push(command.menu);
        }
    }
    categories.push(VIM_CATEGORY);
    categories
}
