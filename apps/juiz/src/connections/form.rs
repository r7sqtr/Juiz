use std::collections::HashMap;
use std::time::Instant;

use juiz_core::TlsMode;
use juiz_store::{ConnectionDraft, ConnectionTag, SafeMode, TagColor, TunnelKind};
use gpui_kit::component::button::*;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{WindowExt as _, *};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use uuid::Uuid;

use super::appearance::{
    FIELD_HEIGHT, SMALL_TEXT, TEXT, default_button, engine_mark, engine_with_version, form_field, help_text, menu_entry, push_button, route, safe_mode_explanation, safe_mode_title, segmented,
    separator, tag_color_title, tag_label, text_width, tls_caution, tls_title,
};
use super::draft_edit::{Engine, HopAuth, HopAuths, ValidationText, abbreviated_path, apply_url, ssh_config_aliases};
use super::library::ConnectionLibrary;
use super::LibraryEvent;
use crate::assets::icon;
use crate::commands::{CloseTab, CloseWindow};
use crate::i18n::{tr, trf};
use crate::shell::chrome::Trigger;
use crate::theme::{CODE_FONT, palette, tag_tone};

/// Width and height of the connection form.
pub const FORM_SIZE: (f32, f32) = (700., 660.);
const PADDING_X: Pixels = px(28.);
const SECTION_TITLE_WIDTH: Pixels = px(110.);
const ROUTE_WIDTH: Pixels = px(230.);
const SEGMENT_HEIGHT: Pixels = px(22.);
const BUTTON_HEIGHT: Pixels = px(24.);

/// A standard push button of the form, with its title at the system's 13pt.
fn standard_button(button: Button, title: SharedString) -> Button {
    button.h(BUTTON_HEIGHT).accessibility_label(title.clone()).child(div().text_size(TEXT).child(title))
}

/// A button drawn as a link: 12pt text in the accent color, without a bezel.
fn link_button(id: impl Into<ElementId>, cx: &App) -> Stateful<Div> {
    div().id(id).flex().flex_none().items_center().gap(px(4.)).cursor_pointer().text_size(SMALL_TEXT).text_color(palette(cx).accent).whitespace_nowrap()
}

/// A box around the editor of an SSH host or the SSM instance.
fn editor_box(cx: &App) -> Div {
    let colors = palette(cx);
    div().flex().flex_col().gap(px(12.)).p(px(14.)).rounded(px(6.)).border_1().border_color(colors.separator).bg(colors.content)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormTab {
    Destination,
    Ssh,
}

enum TestState {
    Idle,
    Running,
    Succeeded { milliseconds: u128, detail: String },
    Failed(SharedString),
}

/// The text fields of one SSH host.
struct HopInputs {
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    identity: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

/// The connection form: a header with the engine, name and folder, then "Destination" and "SSH" tabs, with Test and
/// Save at the bottom. Passwords reach the password store only when the connection is saved.
pub struct ConnectionForm {
    library: Entity<ConnectionLibrary>,
    draft: ConnectionDraft,
    is_new: bool,
    tab: FormTab,
    hop_auths: HopAuths,
    selected_hop: Option<Uuid>,
    test_state: TestState,
    url_error: Option<SharedString>,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    database: Entity<InputState>,
    tls_ca_file: Entity<InputState>,
    tag: Entity<InputState>,
    notes: Entity<TextareaState>,
    ssh_password: Entity<InputState>,
    ssm_target: Entity<InputState>,
    ssm_profile: Entity<InputState>,
    ssm_region: Entity<InputState>,
    hops: HashMap<Uuid, HopInputs>,
    ssh_aliases: Vec<String>,
    focus: FocusHandle,
    test_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

fn new_input(value: &str, placeholder: SharedString, masked: bool, window: &mut Window, cx: &mut Context<ConnectionForm>) -> Entity<InputState> {
    let value = value.to_string();
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).masked(masked).default_value(value))
}

/// Keeps a draft field in step with a text field. Return in the field saves the form, like the default button.
fn bind(input: &Entity<InputState>, apply: impl Fn(&mut ConnectionForm, String) + 'static, window: &Window, cx: &mut Context<ConnectionForm>) -> Subscription {
    cx.subscribe_in(input, window, move |this, input, event: &InputEvent, window, cx| match event {
        InputEvent::Change => {
            let value = input.read(cx).value().to_string();
            apply(this, value);
            cx.notify();
        }
        InputEvent::PressEnter { .. } => this.save(false, window, cx),
        _ => {}
    })
}

fn set_input(input: &Entity<InputState>, value: &str, window: &mut Window, cx: &mut App) {
    let value = value.to_string();
    input.update(cx, |state, cx| {
        if state.value().as_ref() != value {
            state.set_value(value, window, cx);
        }
    });
}

/// A validation message of the draft in the user's language.
fn validation_message(message: &str) -> SharedString {
    match ValidationText::parse(message) {
        ValidationText::PortRange { field } => trf("%@ must be a number between 1 and 65535.", &[&tr(&field)]),
        ValidationText::JumpHost { number } => trf("Enter the host of jump host %lld.", &[&number]),
        ValidationText::Plain(text) => tr(&text),
    }
}

fn home_directory() -> Option<std::path::PathBuf> {
    dirs::home_dir()
}

fn read_ssh_aliases() -> Vec<String> {
    home_directory().and_then(|home| std::fs::read_to_string(home.join(".ssh").join("config")).ok()).map(|text| ssh_config_aliases(&text)).unwrap_or_default()
}

impl ConnectionForm {
    pub fn new(library: Entity<ConnectionLibrary>, draft: ConnectionDraft, is_new: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = new_input(&draft.name, tr("Connection name"), false, window, cx);
        let host = new_input(&draft.host, "db.example.com".into(), false, window, cx);
        let port = new_input(&draft.port_text, "".into(), false, window, cx);
        let user = new_input(&draft.username, "".into(), false, window, cx);
        let password = new_input(&draft.password, tr("Keychain"), true, window, cx);
        let database = new_input(&draft.database, tr("Optional"), false, window, cx);
        let tls_ca_file = new_input(&draft.tls_ca_file, tr("Only the system's certificates"), false, window, cx);
        let tag = new_input(&draft.tag_name, tr("None"), false, window, cx);
        let ssh_password = new_input(&draft.ssh_password, tr("Keychain"), true, window, cx);
        let ssm_target = new_input(&draft.ssm_target, "i-0123456789abcdef0".into(), false, window, cx);
        let ssm_profile = new_input(&draft.ssm_profile, tr("Default credentials"), false, window, cx);
        let ssm_region = new_input(&draft.ssm_region, tr("From the AWS profile"), false, window, cx);
        let notes_value = draft.notes.clone();
        let notes = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 4).placeholder(tr("Anything to remember about this connection")).default_value(notes_value));

        let mut subscriptions = vec![
            bind(&name, |this, value| this.draft.name = value, window, cx),
            bind(&host, |this, value| this.draft.host = value, window, cx),
            bind(&port, |this, value| this.draft.port_text = value, window, cx),
            bind(&user, |this, value| this.draft.username = value, window, cx),
            bind(&password, |this, value| this.draft.password = value, window, cx),
            bind(&database, |this, value| this.draft.database = value, window, cx),
            bind(&tls_ca_file, |this, value| this.draft.tls_ca_file = value, window, cx),
            bind(&tag, |this, value| this.draft.tag_name = value, window, cx),
            bind(&ssh_password, |this, value| this.draft.ssh_password = value, window, cx),
            bind(&ssm_target, |this, value| this.draft.ssm_target = value, window, cx),
            bind(&ssm_profile, |this, value| this.draft.ssm_profile = value, window, cx),
            bind(&ssm_region, |this, value| this.draft.ssm_region = value, window, cx),
        ];
        subscriptions.push(cx.subscribe(&notes, |this, notes, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.draft.notes = notes.read(cx).value().to_string();
            }
        }));

        let focus = cx.focus_handle();
        if is_new {
            name.update(cx, |state, cx| state.focus(window, cx));
        } else {
            focus.focus(window, cx);
        }
        let hop_auths = HopAuths::for_draft(&draft);
        let selected_hop = draft.ssh_hops().first().map(|hop| hop.id);
        let mut form = Self {
            library,
            draft,
            is_new,
            tab: FormTab::Destination,
            hop_auths,
            selected_hop,
            test_state: TestState::Idle,
            url_error: None,
            name,
            host,
            port,
            user,
            password,
            database,
            tls_ca_file,
            tag,
            notes,
            ssh_password,
            ssm_target,
            ssm_profile,
            ssm_region,
            hops: HashMap::new(),
            ssh_aliases: read_ssh_aliases(),
            focus,
            test_task: None,
            _subscriptions: subscriptions,
        };
        form.sync_hop_inputs(window, cx);
        form
    }

    /// Creates the text fields of hops that have none and drops those of removed hops.
    fn sync_hop_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hops = self.draft.ssh_hops().to_vec();
        self.hops.retain(|id, _| hops.iter().any(|hop| hop.id == *id));
        for hop in hops {
            if self.hops.contains_key(&hop.id) {
                continue;
            }
            let id = hop.id;
            let host = new_input(&hop.host, tr("Host name or ~/.ssh/config alias"), false, window, cx);
            let port = new_input(&hop.port_text, "22".into(), false, window, cx);
            let user = new_input(&hop.username, tr("From ~/.ssh/config"), false, window, cx);
            let identity = new_input(&hop.identity_file, "~/.ssh/id_ed25519".into(), false, window, cx);
            let subscriptions = vec![
                bind(&host, move |this, value| this.edit_hop(id, |hop| hop.host = value), window, cx),
                bind(&port, move |this, value| this.edit_hop(id, |hop| hop.port_text = value), window, cx),
                bind(&user, move |this, value| this.edit_hop(id, |hop| hop.username = value), window, cx),
                bind(&identity, move |this, value| this.edit_hop(id, |hop| hop.identity_file = value), window, cx),
            ];
            self.hops.insert(id, HopInputs { host, port, user, identity, _subscriptions: subscriptions });
        }
    }

    fn edit_hop(&mut self, id: Uuid, change: impl FnOnce(&mut juiz_store::SshHop)) {
        if let Some(hop) = self.draft.ssh_hops_mut().iter_mut().find(|hop| hop.id == id) {
            change(hop);
        }
    }

    /// Puts the draft's server fields back into the text fields after the draft changed them, as a URL does.
    fn refresh_server_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        set_input(&self.host, &self.draft.host.clone(), window, cx);
        set_input(&self.port, &self.draft.port_text.clone(), window, cx);
        set_input(&self.user, &self.draft.username.clone(), window, cx);
        set_input(&self.password, &self.draft.password.clone(), window, cx);
        set_input(&self.database, &self.draft.database.clone(), window, cx);
    }

    fn set_engine(&mut self, engine: Engine, window: &mut Window, cx: &mut Context<Self>) {
        engine.apply(&mut self.draft);
        set_input(&self.port, &self.draft.port_text.clone(), window, cx);
        cx.notify();
    }

    fn fill_from_url(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        match apply_url(&mut self.draft, text) {
            Ok(()) => {
                self.url_error = None;
                self.refresh_server_inputs(window, cx);
            }
            Err(message) => self.url_error = Some(tr(&message)),
        }
        cx.notify();
    }

    fn ask_for_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("postgresql://user@host:5432/database"));
        let form = cx.entity().downgrade();
        let focused = input.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let colors = palette(cx);
            let fill_input = input.clone();
            let fill_form = form.clone();
            let return_input = input.clone();
            let return_form = form.clone();
            dialog
                .overlay_closable(false)
                .on_ok(move |_, window, cx| {
                    let text = return_input.read(cx).value().to_string();
                    let _ = return_form.update(cx, |form, cx| form.fill_from_url(&text, window, cx));
                    true
                })
                .w(px(480.))
                .title(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(tr("Fill In from a URL")))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(div().text_size(TEXT).text_color(colors.secondary).child(tr("The engine, host, port, user, database and TLS are taken from the URL. A password in it goes to the password field.")))
                        .child(Input::new(&input).bg(crate::theme::palette(cx).content).text_size(TEXT).font_family(CODE_FONT)),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("url-cancel").outline().large().label(tr("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("url-fill").primary().large().label(tr("Fill In")).on_click(move |_, window, cx| {
                            let text = fill_input.read(cx).value().to_string();
                            let _ = fill_form.update(cx, |form, cx| form.fill_from_url(&text, window, cx));
                            window.close_dialog(cx);
                        })),
                )
        });
        focused.update(cx, |state, cx| state.focus(window, cx));
    }

    fn set_hop_auth(&mut self, hop_id: Uuid, method: HopAuth, window: &mut Window, cx: &mut Context<Self>) {
        self.hop_auths.set(&mut self.draft, hop_id, method);
        if let Some(hop) = self.draft.ssh_hops().iter().find(|hop| hop.id == hop_id).cloned()
            && let Some(inputs) = self.hops.get(&hop_id)
        {
            let identity = inputs.identity.clone();
            set_input(&identity, &hop.identity_file, window, cx);
        }
        cx.notify();
    }

    fn add_hop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.hop_auths.add_hop(&mut self.draft, self.selected_hop);
        self.selected_hop = Some(id);
        self.sync_hop_inputs(window, cx);
        cx.notify();
    }

    fn remove_hop(&mut self, hop_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(next) = self.hop_auths.remove_hop(&mut self.draft, hop_id) {
            self.selected_hop = Some(next);
        }
        self.sync_hop_inputs(window, cx);
        cx.notify();
    }

    fn move_hop(&mut self, position: usize, step: isize, cx: &mut Context<Self>) {
        self.hop_auths.move_hop(&mut self.draft, position, step);
        cx.notify();
    }

    fn use_alias(&mut self, hop_id: Uuid, alias: String, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_hop(hop_id, |hop| {
            hop.host = alias.clone();
            hop.port_text.clear();
            hop.username.clear();
        });
        if let Some(inputs) = self.hops.get(&hop_id) {
            let (host, port, user) = (inputs.host.clone(), inputs.port.clone(), inputs.user.clone());
            set_input(&host, &alias, window, cx);
            set_input(&port, "", window, cx);
            set_input(&user, "", window, cx);
        }
        cx.notify();
    }

    fn choose_identity_file(&mut self, hop_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(tr("Choose")) });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let shown = abbreviated_path(&path, home_directory().as_deref());
            let _ = this.update_in(cx, |this, window, cx| {
                this.edit_hop(hop_id, |hop| hop.identity_file = shown.clone());
                if let Some(inputs) = this.hops.get(&hop_id) {
                    let identity = inputs.identity.clone();
                    set_input(&identity, &shown, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = match self.draft.profile() {
            Ok(profile) => profile,
            Err(error) => {
                self.test_state = TestState::Failed(validation_message(&error.message));
                cx.notify();
                return;
            }
        };
        self.test_state = TestState::Running;
        cx.notify();
        let password = self.draft.password_to_store().map(str::to_string);
        let ssh_password = self.draft.ssh_password_to_store().map(str::to_string);
        let started = Instant::now();
        let testing = crate::coordinator::test_connection(profile.clone(), password, ssh_password, window, cx);
        self.test_task = Some(cx.spawn(async move |this, cx| {
            let result = testing.await;
            let elapsed = started.elapsed().as_millis();
            let _ = this.update(cx, |this, cx| {
                this.test_state = match result {
                    Ok(Some(version)) => TestState::Succeeded { milliseconds: elapsed, detail: format!("{} · {}", engine_with_version(&profile, Some(&version)), route(&profile)) },
                    Ok(None) => TestState::Idle,
                    Err(error) => TestState::Failed(tr(&error.to_string())),
                };
                cx.notify();
            });
        }));
    }

    /// Validates and saves the connection with its passwords, closes the form, and connects when asked to.
    fn save(&mut self, connect: bool, window: &mut Window, cx: &mut Context<Self>) {
        let title = tr("Could not save the connection");
        let profile = match self.draft.profile() {
            Ok(profile) => profile,
            Err(error) => {
                let detail = validation_message(&error.message);
                let _ = window.prompt(PromptLevel::Warning, &title, Some(detail.as_ref()), &[PromptButton::Ok(tr("OK"))], cx);
                return;
            }
        };
        let password = self.draft.password_to_store().map(str::to_string);
        let ssh_password = self.draft.ssh_password_to_store().map(str::to_string);
        let id = profile.id;
        let saved = self.library.update(cx, |library, cx| {
            let saved = library.save(profile, password.as_deref(), ssh_password.as_deref());
            if saved.is_ok() {
                cx.emit(LibraryEvent::Saved(id));
            }
            cx.notify();
            saved.map(|()| library.profile(id).cloned())
        });
        match saved {
            Ok(saved) => {
                window.remove_window();
                if connect && let Some(profile) = saved {
                    super::connect_from_list(profile, cx);
                }
            }
            Err(error) => {
                let detail = error.message();
                let _ = window.prompt(PromptLevel::Warning, &title, Some(detail.as_str()), &[PromptButton::Ok(tr("OK"))], cx);
            }
        }
    }

    fn cancel(&mut self, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }

    fn header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let engine = Engine::of(&self.draft);
        let host = if self.draft.host.trim().is_empty() { "—".to_string() } else { self.draft.host.trim().to_string() };
        let summary = format!("{} · {}:{}", engine.title(), host, self.draft.port_text.trim());
        let folder: SharedString = if self.draft.group.trim().is_empty() { tr("No Folder") } else { self.draft.group.trim().to_string().into() };
        let library = self.library.clone();
        let form = cx.entity().downgrade();
        let current = self.draft.group.trim().to_string();
        let shown_name = if self.draft.name.is_empty() { tr("Connection name").to_string() } else { self.draft.name.clone() };
        let name_width = px((f32::from(text_width(&shown_name, px(17.), FontWeight::SEMIBOLD, window)) + 4.).ceil().max(120.));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(14.))
            .px(PADDING_X)
            .pt(px(22.))
            .pb(px(16.))
            .bg(colors.content)
            .child(engine_mark(engine.mark(), px(44.), false, cx).text_size(px(15.)))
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
                            .gap(px(6.))
                            .min_w_0()
                            .child(div().w(name_width).min_w_0().child(Styled::h(Input::new(&self.name).small().appearance(false), px(22.)).text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).px_0()))
                            .child(
                                Button::new("rename")
                                    .ghost()
                                    .small()
                                    .size(px(20.))
                                    .rounded(px(4.))
                                    .text_color(colors.secondary)
                                    .icon(Icon::new(IconName::Frame).path(icon("pencil")).size(px(12.)))
                                    .tooltip(tr("Rename"))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.name.update(cx, |state, cx| state.focus(window, cx));
                                    })),
                            ),
                    )
                    .child(div().font_family(CODE_FONT).text_size(SMALL_TEXT).text_color(colors.secondary).whitespace_nowrap().overflow_hidden().text_ellipsis().child(summary)),
            )
            .child(
                standard_button(push_button("folder").icon(Icon::new(IconName::Folder).size(px(12.))), folder)
                    .dropdown_caret(true)
                    .tooltip(tr("Folder in the connection list"))
                    .dropdown_menu(move |menu, _, cx| {
                        let folders = library.read(cx).folders();
                        let none_form = form.clone();
                        let mut menu = menu.item(menu_entry(tr("No Folder")).checked(current.is_empty()).on_click(move |_, _, cx| {
                            let _ = none_form.update(cx, |this, cx| {
                                this.draft.group.clear();
                                cx.notify();
                            });
                        }));
                        if !folders.is_empty() {
                            menu = menu.separator();
                        }
                        for folder in folders {
                            let target = form.clone();
                            let checked = folder == current;
                            let name = folder.clone();
                            menu = menu.item(menu_entry(folder).checked(checked).on_click(move |_, _, cx| {
                                let name = name.clone();
                                let _ = target.update(cx, |this, cx| {
                                    this.draft.group = name;
                                    cx.notify();
                                });
                            }));
                        }
                        menu
                    }),
            )
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let tab = |id: &'static str, title: SharedString, value: FormTab, selected: bool, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .h_full()
                .cursor_pointer()
                .text_size(TEXT)
                .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                .text_color(if selected { colors.label } else { colors.secondary })
                .border_b_2()
                .border_color(if selected { colors.accent } else { transparent_black() })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.tab = value;
                    cx.notify();
                }))
                .child(title)
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .bg(colors.content)
            .child(
                div()
                    .flex()
                    .gap(px(22.))
                    .px(PADDING_X)
                    .h(px(34.))
                    .child(tab("tab-destination", tr("Destination"), FormTab::Destination, self.tab == FormTab::Destination, cx))
                    .child(tab("tab-ssh", "SSH".into(), FormTab::Ssh, self.tab == FormTab::Ssh, cx)),
            )
            .child(separator(cx))
    }

    fn section(&self, title: SharedString, content: impl IntoElement) -> Div {
        div()
            .flex()
            .items_start()
            .gap(px(16.))
            .child(div().w(SECTION_TITLE_WIDTH).flex_none().pt(px(2.)).text_size(TEXT).font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().flex().flex_col().flex_1().min_w_0().child(content))
    }

    fn field(&self, title: SharedString, content: impl IntoElement, cx: &App) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .child(div().text_size(SMALL_TEXT).text_color(palette(cx).secondary).child(title))
            .child(content)
    }

    fn input(&self, state: &Entity<InputState>, cx: &App) -> Input {
        form_field(state, cx)
    }

    fn segmented<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        options: Vec<(T, SharedString)>,
        selected: T,
        stretch: bool,
        on_select: impl Fn(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> ButtonGroup {
        let values: Vec<T> = options.iter().map(|(value, _)| *value).collect();
        let selected_index = values.iter().position(|value| *value == selected).unwrap_or(0);
        let titles = options.into_iter().map(|(_, title)| title).collect();
        let listener = cx.listener(move |this, index: &usize, window, cx| {
            if let Some(value) = values.get(*index) {
                on_select(this, *value, window, cx);
            }
        });
        segmented(id, titles, selected_index, SEGMENT_HEIGHT, stretch, false, listener, cx)
    }

    fn destination(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let engine = Engine::of(&self.draft);
        let engines = Engine::ALL.iter().map(|engine| (*engine, SharedString::from(engine.title()))).collect();
        let tls = self.draft.tls_mode();
        let form = cx.entity().downgrade();
        let tls_button = push_button("tls")
            .h(FIELD_HEIGHT)
            .w_full()
            .pl(px(8.))
            .pr(px(6.))
            .justify_start()
            .accessibility_label(tls_title(tls))
            .child(div().flex_1().min_w_0().text_size(TEXT).text_left().child(tls_title(tls)))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for mode in [TlsMode::Disabled, TlsMode::Required, TlsMode::VerifyFull] {
                    let target = form.clone();
                    menu = menu.item(menu_entry(tls_title(mode)).checked(mode == tls).on_click(move |_, _, cx| {
                        let _ = target.update(cx, |this, cx| {
                            this.draft.set_tls_mode(mode);
                            cx.notify();
                        });
                    }));
                }
                menu
            });
        let url = self.draft.connection_url();
        let copy_tooltip = tr("Copy the URL without the password");
        let server = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(self.segmented("engine", engines, engine, true, |this, engine, window, cx| this.set_engine(engine, window, cx), cx))
            .child(div().flex().items_start().gap(px(10.)).child(self.field(tr("Host"), self.input(&self.host, cx), cx)).child(div().w(px(86.)).flex_none().child(self.field(tr("Port"), self.input(&self.port, cx), cx))))
            .child(div().flex().items_start().gap(px(10.)).child(self.field(tr("User"), self.input(&self.user, cx), cx)).child(self.field(tr("Password"), self.input(&self.password, cx).mask_toggle(), cx)))
            .child(div().flex().items_start().gap(px(10.)).child(self.field(tr("Database"), self.input(&self.database, cx), cx)).child(self.field("TLS".into(), tls_button, cx)))
            .when(tls == TlsMode::VerifyFull, |server| server.child(div().flex().items_start().child(self.field(tr("CA certificate file"), self.input(&self.tls_ca_file, cx), cx))))
            .when_some(tls_caution(&self.draft), |server, caution| server.child(div().text_size(SMALL_TEXT).text_color(colors.warning_text).child(caution)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .h(px(28.))
                    .rounded(px(4.))
                    .bg(colors.chip)
                    .text_size(SMALL_TEXT)
                    .child(div().flex_1().min_w_0().mr(px(18.)).font_family(CODE_FONT).text_color(colors.secondary).whitespace_nowrap().overflow_hidden().text_ellipsis_middle().child(url.clone()))
                    .child(
                        link_button("copy-url", cx)
                            .child(tr("Copy"))
                            .tooltip(move |window, cx| Tooltip::new(copy_tooltip.clone()).build(window, cx))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(url.clone()))),
                    )
                    .child(link_button("fill-url", cx).child(tr("Fill In from URL")).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.ask_for_url(window, cx)))),
            )
            .when_some(self.url_error.clone(), |server, error| server.child(div().text_size(SMALL_TEXT).text_color(colors.error_text).child(error)));

        let tag_name = self.draft.tag_name.trim().to_string();
        let selected_color = self.draft.tag_color;
        let colors_row = div().flex().items_center().gap(px(6.)).h(px(24.)).children(TagColor::ALL.iter().enumerate().map(|(index, color)| {
            let color = *color;
            let is_selected = color == selected_color;
            div()
                .id(("tag-color", index))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded_full()
                .border_2()
                .border_color(if is_selected { colors.label } else { transparent_black() })
                .cursor_pointer()
                .tooltip({
                    let title = tag_color_title(color);
                    move |window, cx| Tooltip::new(title.clone()).build(window, cx)
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.draft.tag_color = color;
                    cx.notify();
                }))
                .child(div().size(px(18.)).rounded_full().bg(tag_tone(color, cx).dot))
        }));
        let tag_field = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().child(self.input(&self.tag, cx)))
            .when(!tag_name.is_empty(), |field| field.child(tag_label(&ConnectionTag::new(tag_name.clone(), selected_color), self.draft.is_production(), cx)));
        let safe_mode = self.draft.safe_mode;
        let modes = SafeMode::ALL.iter().map(|mode| (*mode, safe_mode_title(*mode))).collect();
        let protection = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().flex().items_start().gap(px(16.)).child(self.field(tr("Tag"), tag_field, cx)).child(self.field(tr("Color"), colors_row, cx).flex_none()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(SMALL_TEXT)
                    .child(Checkbox::new("production-check").checked(self.draft.is_production()).on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.draft.set_production(*checked);
                        cx.notify();
                    })))
                    .child(
                        div()
                            .id("production-label")
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                let value = !this.draft.is_production();
                                this.draft.set_production(value);
                                cx.notify();
                            }))
                            .child(div().text_size(SMALL_TEXT).font_weight(FontWeight::SEMIBOLD).child(tr("Production")))
                            .child(help_text(tr("Shows a red band and asks for the database name before writes"), cx)),
                    ),
            )
            .child(self.field(
                tr("Mode"),
                self.segmented("safe-mode", modes, safe_mode, true, |this, mode, _, cx| {
                    this.draft.safe_mode = mode;
                    cx.notify();
                }, cx),
                cx,
            ))
            .child(help_text(safe_mode_explanation(safe_mode), cx));

        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(self.section(tr("Server"), server))
            .child(separator(cx))
            .child(self.section(tr("Safe Mode"), protection))
            .child(separator(cx))
            .child(self.section(tr("Notes"), Textarea::new(&self.notes).bg(colors.content).text_size(TEXT).px(px(8.)).py(px(4.)).rounded(px(5.))))
    }

    fn route_node(&self, title: SharedString, detail: String, icon_path: &'static str, cx: &App) -> Div {
        let colors = palette(cx);
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .py(px(4.))
            .child(div().w(px(18.)).flex().flex_none().justify_center().child(Icon::new(IconName::Frame).path(icon(icon_path)).size(px(14.)).text_color(colors.secondary)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .min_w_0()
                    .child(div().text_size(SMALL_TEXT).font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().overflow_hidden().text_ellipsis().child(title))
                    .child(div().font_family(CODE_FONT).text_size(SMALL_TEXT).text_color(colors.secondary).whitespace_nowrap().overflow_hidden().text_ellipsis().child(detail)),
            )
    }

    fn route_connector(&self, cx: &App) -> Div {
        div().ml(px(16.)).w(px(2.)).h(px(12.)).flex_none().bg(palette(cx).separator)
    }

    fn hop_summary(&self, position: usize) -> String {
        let hops = self.draft.ssh_hops();
        let Some(hop) = hops.get(position) else {
            return String::new();
        };
        let user = if hop.username.trim().is_empty() { tr("user from ~/.ssh/config").to_string() } else { hop.username.trim().to_string() };
        let is_last = position + 1 == hops.len();
        let method = match self.hop_auths.method(hop) {
            HopAuth::Key => tr("Key").to_string(),
            HopAuth::Password if is_last => tr("Password (keychain)").to_string(),
            HopAuth::Password | HopAuth::Agent => "ssh-agent".to_string(),
        };
        format!("{user} · {method}")
    }

    fn route(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let mut route = div().flex().flex_col().child(self.route_node(tr("This Mac"), tr("Starting point").to_string(), "laptop", cx));
        match self.draft.tunnel {
            TunnelKind::None => {}
            TunnelKind::Ssh => {
                let hops = self.draft.ssh_hops().to_vec();
                let count = hops.len();
                for (position, hop) in hops.iter().enumerate() {
                    let id = hop.id;
                    let is_selected = self.selected_hop == Some(id) || (self.selected_hop.is_none() && position + 1 == count);
                    let title: SharedString = if hop.host.trim().is_empty() { tr("New host") } else { hop.host.trim().to_string().into() };
                    let form = cx.entity().downgrade();
                    route = route.child(self.route_connector(cx)).child(
                        div()
                            .id(("hop", position))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .p(px(8.))
                            .rounded(px(4.))
                            .border_1()
                            .border_color(colors.separator)
                            .bg(if is_selected { colors.selection } else { colors.content })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.selected_hop = Some(id);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .size(px(18.))
                                    .rounded(px(3.))
                                    .bg(colors.chip)
                                    .text_size(SMALL_TEXT)
                                    .font_weight(FontWeight::BOLD)
                                    .child((position + 1).to_string()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.))
                                    .child(div().text_size(SMALL_TEXT).font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().overflow_hidden().text_ellipsis().child(title))
                                    .child(div().text_size(SMALL_TEXT).text_color(colors.secondary).whitespace_nowrap().overflow_hidden().text_ellipsis().child(self.hop_summary(position))),
                            )
                            .context_menu(move |menu, _, _| {
                                let up = form.clone();
                                let down = form.clone();
                                let remove = form.clone();
                                menu.item(menu_entry(tr("Move Up")).disabled(position == 0).on_click(move |_, _, cx| {
                                    let _ = up.update(cx, |this, cx| this.move_hop(position, -1, cx));
                                }))
                                .item(menu_entry(tr("Move Down")).disabled(position + 1 >= count).on_click(move |_, _, cx| {
                                    let _ = down.update(cx, |this, cx| this.move_hop(position, 1, cx));
                                }))
                                .separator()
                                .item(menu_entry(tr("Remove")).disabled(count < 2).on_click(move |_, window, cx| {
                                    let _ = remove.update(cx, |this, cx| this.remove_hop(id, window, cx));
                                }))
                            }),
                    );
                }
                route = route.child(
                    div().flex().pl(px(22.)).py(px(6.)).child(
                        link_button("add-hop", cx)
                            .child(Icon::new(IconName::Plus).size(px(12.)))
                            .child(tr("Add Jump Host"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_hop(window, cx))),
                    ),
                );
            }
            TunnelKind::Ssm => {
                let target = if self.draft.ssm_target.trim().is_empty() { tr("Instance id").to_string() } else { self.draft.ssm_target.trim().to_string() };
                route = route.child(self.route_connector(cx)).child(self.route_node("AWS SSM".into(), target, "cloud", cx));
            }
        }
        let database: SharedString = if self.draft.host.trim().is_empty() { tr("Database") } else { self.draft.host.trim().to_string().into() };
        route.child(self.route_connector(cx)).child(self.route_node(database, format!(":{}", self.draft.port_text.trim()), "database", cx))
    }

    fn hop_editor(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = palette(cx);
        let hops = self.draft.ssh_hops();
        let index = self.selected_hop.and_then(|id| hops.iter().position(|hop| hop.id == id)).unwrap_or(hops.len().checked_sub(1)?);
        let hop = hops.get(index)?.clone();
        let inputs = self.hops.get(&hop.id)?;
        let count = hops.len();
        let is_last = index + 1 == count;
        let id = hop.id;
        let method = self.hop_auths.method(&hop);
        let title: SharedString = if hop.host.trim().is_empty() { tr("New host") } else { hop.host.trim().to_string().into() };
        let mut methods = vec![(HopAuth::Key, tr("Key"))];
        if is_last {
            methods.push((HopAuth::Password, tr("Password")));
        }
        methods.push((HopAuth::Agent, "ssh-agent".into()));
        let aliases = self.ssh_aliases.clone();
        let form = cx.entity().downgrade();
        let credentials: AnyElement = match method {
            HopAuth::Key => self
                .field(
                    tr("Key file"),
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(div().flex_1().min_w_0().child(self.input(&inputs.identity, cx)))
                        .child(standard_button(push_button("choose-key"), tr("Choose")).h(FIELD_HEIGHT).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.choose_identity_file(id, window, cx)))),
                    cx,
                )
                .into_any_element(),
            HopAuth::Password => self.field(tr("Password"), self.input(&self.ssh_password, cx).mask_toggle(), cx).into_any_element(),
            HopAuth::Agent => div().text_size(SMALL_TEXT).text_color(colors.secondary).child(tr("Uses ssh-agent or the keys in ~/.ssh/config.")).into_any_element(),
        };
        Some(
            editor_box(cx)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().min_w_0().text_size(TEXT).font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().overflow_hidden().text_ellipsis().child(title))
                        .child(div().flex_none().text_size(SMALL_TEXT).text_color(colors.secondary).whitespace_nowrap().child(trf("SSH host %lld of %lld", &[&(index + 1), &count])))
                        .child(div().flex_1())
                        .when(count > 1, |row| row.child(link_button("remove-hop", cx).child(tr("Remove")).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.remove_hop(id, window, cx))))),
                )
                .child(div().flex().items_start().gap(px(10.)).child(self.field(tr("Host"), self.input(&inputs.host, cx), cx)).child(div().w(px(70.)).flex_none().child(self.field(tr("Port"), self.input(&inputs.port, cx), cx))))
                .when(!aliases.is_empty(), |editor| {
                    editor.child(
                        div().flex().child(
                            Trigger::new("ssh-aliases")
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .cursor_pointer()
                                .text_size(SMALL_TEXT)
                                .text_color(colors.label)
                                .child(tr("Use a Host from ~/.ssh/config"))
                                .child(Icon::new(IconName::ChevronDown).size(px(10.)).text_color(colors.secondary))
                                .dropdown_menu(move |mut menu, _, _| {
                                    menu = menu.scrollable(true).max_h(px(360.));
                                    for alias in aliases.clone() {
                                        let target = form.clone();
                                        let chosen = alias.clone();
                                        menu = menu.item(menu_entry(alias).on_click(move |_, window, cx| {
                                            let chosen = chosen.clone();
                                            let _ = target.update(cx, |this, cx| this.use_alias(id, chosen, window, cx));
                                        }));
                                    }
                                    menu
                                }),
                        ),
                    )
                })
                .child(self.field(tr("User"), self.input(&inputs.user, cx), cx))
                .child(self.field(
                    tr("Authentication"),
                    div().flex().child(self.segmented("hop-auth", methods, method, false, move |this, method, window, cx| this.set_hop_auth(id, method, window, cx), cx)),
                    cx,
                ))
                .child(credentials)
                .when(!is_last, |editor| editor.child(help_text(tr("Jump hosts log in with keys or ssh-agent. Only the last host can use a password."), cx)))
                .child(self.field(tr("Host key"), help_text(tr("Checked against Juiz's known_hosts on the first connection. You are asked before an unknown key is trusted."), cx), cx))
                .into_any_element(),
        )
    }

    fn ssm_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        editor_box(cx)
            .child(self.field(tr("Instance id"), self.input(&self.ssm_target, cx), cx))
            .child(self.field(tr("AWS profile"), self.input(&self.ssm_profile, cx), cx))
            .child(self.field(tr("Region"), self.input(&self.ssm_region, cx), cx))
    }

    fn tunnel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let tunnels = vec![(TunnelKind::None, tr("Direct")), (TunnelKind::Ssh, "SSH".into()), (TunnelKind::Ssm, "AWS SSM".into())];
        let editor: AnyElement = match self.draft.tunnel {
            TunnelKind::None => div().text_size(SMALL_TEXT).text_color(colors.secondary).child(tr("Juiz connects to the database host directly.")).into_any_element(),
            TunnelKind::Ssh => self.hop_editor(cx).unwrap_or_else(|| div().into_any_element()),
            TunnelKind::Ssm => self.ssm_editor(cx).into_any_element(),
        };
        let footnote: Option<SharedString> = match self.draft.tunnel {
            TunnelKind::None => None,
            TunnelKind::Ssh if cfg!(target_os = "windows") => Some(tr("Juiz runs the OpenSSH client with your ~/.ssh/config. Password login and jump hosts are not supported on Windows yet.")),
            TunnelKind::Ssh => Some(tr("Juiz runs /usr/bin/ssh with your ~/.ssh/config. Jump hosts use keys; the password option applies to the last SSH host only and is kept in the keychain.")),
            TunnelKind::Ssm => Some(tr("Juiz runs the aws command (AWS CLI v2 with the Session Manager plugin) to forward the database port through the instance. The database host is resolved from the instance.")),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(div().flex().child(self.segmented("tunnel", tunnels, self.draft.tunnel, false, |this, tunnel, _, cx| {
                this.draft.tunnel = tunnel;
                cx.notify();
            }, cx)))
            .child(div().flex().items_start().gap(px(18.)).child(div().w(ROUTE_WIDTH).flex_none().child(self.route(cx))).child(div().flex_1().min_w_0().child(editor)))
            .when_some(footnote, |tunnel, footnote| tunnel.child(help_text(footnote, cx)))
    }

    fn test_status(&self, cx: &App) -> AnyElement {
        let colors = palette(cx);
        match &self.test_state {
            TestState::Idle => div().into_any_element(),
            TestState::Running => div().flex().items_center().child(Spinner::new()).into_any_element(),
            TestState::Succeeded { milliseconds, detail } => {
                let success = tag_tone(TagColor::Green, cx).text;
                let detail: SharedString = detail.clone().into();
                div()
                    .id("test-result")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .text_size(SMALL_TEXT)
                    .text_color(success)
                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                    .child(Icon::new(IconName::CircleCheck).size(px(14.)))
                    .child(div().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().child(trf("Connected · %lld ms", &[milliseconds])))
                    .into_any_element()
            }
            TestState::Failed(message) => {
                let tooltip = message.clone();
                div()
                    .id("test-result")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .text_size(SMALL_TEXT)
                    .text_color(colors.error_text)
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .child(Icon::new(IconName::CircleX).size(px(14.)))
                    .child(div().min_w_0().line_clamp(2).child(message.clone()))
                    .into_any_element()
            }
        }
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let running = matches!(self.test_state, TestState::Running);
        let save_title = if self.is_new { tr("Create") } else { tr("Save") };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(24.))
            .py(px(12.))
            .bg(colors.content)
            .border_t_1()
            .border_color(colors.separator)
            .child(standard_button(push_button("test"), tr("Test")).disabled(running).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.run_test(window, cx))))
            .child(div().flex_1().min_w_0().child(self.test_status(cx)))
            .child(standard_button(push_button("cancel"), tr("Cancel")).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.cancel(window, cx))))
            .child(standard_button(push_button("save-connect"), tr("Save and Connect")).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save(true, window, cx))))
            .child(standard_button(default_button("save"), save_title).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save(false, window, cx))))
    }
}

impl Focusable for ConnectionForm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ConnectionForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let content: AnyElement = match self.tab {
            FormTab::Destination => self.destination(cx).into_any_element(),
            FormTab::Ssh => self.tunnel(cx).into_any_element(),
        };
        let body = div().id("connection-form-body").size_full().overflow_y_scroll().px(PADDING_X).py(px(18.)).bg(colors.window).child(content);
        div()
            .id("connection-form")
            .key_context("ConnectionForm")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| this.cancel(window, cx)))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| this.cancel(window, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.cancel(window, cx);
                    cx.stop_propagation();
                }
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.window)
            .text_color(colors.label)
            .text_size(TEXT)
            .child(self.header(window, cx))
            .when(self.draft.is_production(), |form| form.child(div().h(px(3.)).flex_none().bg(colors.production_band)))
            .child(self.tab_bar(cx))
            .child(div().flex().flex_1().min_h_0().child(body))
            .child(self.footer(cx))
    }
}
