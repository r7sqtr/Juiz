use std::collections::BTreeMap;
use std::path::PathBuf;

use gpui_kit::*;
use serde::{Deserialize, Serialize};

/// Light or dark appearance, or the one the system uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub const ALL: [Appearance; 3] = [Appearance::System, Appearance::Light, Appearance::Dark];

    /// The English source of the name shown in Settings.
    pub fn title(self) -> &'static str {
        match self {
            Appearance::System => if cfg!(target_os = "macos") { "Same as macOS" } else { "Same as the system" },
            Appearance::Light => "Light",
            Appearance::Dark => "Dark",
        }
    }
}

/// How Format SQL writes keywords.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeywordCase {
    #[default]
    Upper,
    Lower,
    Preserve,
}

impl KeywordCase {
    pub const ALL: [KeywordCase; 3] = [KeywordCase::Upper, KeywordCase::Lower, KeywordCase::Preserve];

    /// The English source of the name shown in Settings.
    pub fn title(self) -> &'static str {
        match self {
            KeywordCase::Upper => "UPPER CASE",
            KeywordCase::Lower => "lower case",
            KeywordCase::Preserve => "As typed",
        }
    }
}

/// The user's preferences, kept as JSON in Juiz's data directory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub appearance: Appearance,
    /// The identifier of the theme used in the light appearance.
    pub light_theme: String,
    /// The identifier of the theme used in the dark appearance.
    pub dark_theme: String,
    /// How opaque the grounds of the main window and the connection list are, from 0.5 to 1; 1 is fully opaque.
    pub window_opacity: f32,
    /// Whether what shows through those windows, when they are not fully opaque, is blurred.
    pub window_blur: bool,
    /// Whether to notify when a query or transfer finishes while Juiz or its workspace is not on screen.
    pub notifies_on_completion: bool,
    /// Work shorter than this many seconds finishes without a notification.
    pub notify_after_seconds: u32,
    /// The editor font family; empty means IBM Plex Mono.
    pub editor_font_family: String,
    pub editor_font_size: f32,
    pub keyword_case: KeywordCase,
    pub shows_diagnostics: bool,
    pub vim_key_bindings: bool,
    pub grid_font_size: f32,
    /// Rows per page, in the table and in SQL results.
    pub table_page_size: usize,
    /// The most rows an SQL result keeps; the query is stopped on the server after that.
    pub query_row_limit: usize,
    /// Shortcuts changed in Settings, by command identifier. An empty string removes the shortcut.
    pub shortcuts: BTreeMap<String, String>,
    /// Vim keys changed in Settings, by Vim command identifier: one or two characters each.
    pub vim_keys: BTreeMap<String, String>,
    /// Where the main window was when it last moved or changed size, so it opens there again.
    pub main_window_frame: Option<WindowFrame>,
    /// Where the connection list window was when it last moved or changed size, so it opens there again.
    pub connection_list_frame: Option<WindowFrame>,
    /// The folder of the file last chosen when exporting, dumping, restoring or importing; save panels open there.
    pub save_directory: Option<String>,
    /// The height of the SQL editor above the results, shared by every query tab and pane.
    pub query_editor_height: f32,
}

/// A window's place on a display, in points from the display's top left corner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowFrame {
    /// The display's identifier that lasts across restarts.
    pub display: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            appearance: Appearance::System,
            light_theme: crate::theme::DEFAULT_THEME.into(),
            dark_theme: crate::theme::DEFAULT_THEME.into(),
            window_opacity: Self::OPAQUE,
            window_blur: true,
            notifies_on_completion: true,
            notify_after_seconds: Self::DEFAULT_NOTIFY_AFTER_SECONDS,
            editor_font_family: String::new(),
            editor_font_size: 13.,
            keyword_case: KeywordCase::Upper,
            shows_diagnostics: true,
            vim_key_bindings: false,
            grid_font_size: 12.,
            table_page_size: Self::DEFAULT_TABLE_PAGE_SIZE,
            query_row_limit: Self::DEFAULT_QUERY_ROW_LIMIT,
            shortcuts: BTreeMap::new(),
            vim_keys: BTreeMap::new(),
            main_window_frame: None,
            connection_list_frame: None,
            save_directory: None,
            query_editor_height: 280.,
        }
    }
}

impl Global for Settings {}

impl Settings {
    pub const TABLE_PAGE_SIZES: [usize; 5] = [100, 300, 500, 1_000, 5_000];
    pub const QUERY_ROW_LIMITS: [usize; 4] = [1_000, 10_000, 50_000, 100_000];
    pub const NOTIFY_AFTER_SECONDS: [u32; 4] = [5, 10, 30, 60];
    pub const DEFAULT_TABLE_PAGE_SIZE: usize = 300;
    pub const DEFAULT_QUERY_ROW_LIMIT: usize = 10_000;
    pub const DEFAULT_NOTIFY_AFTER_SECONDS: u32 = 10;
    /// The window opacity of fully opaque windows, the default.
    pub const OPAQUE: f32 = 1.;
    /// The lowest window opacity Settings offers.
    pub const MIN_WINDOW_OPACITY: f32 = 0.5;

    /// These settings without what the app remembers on its own (window places, the last save folder, the editor
    /// height), so a change of those alone does not count as a change of the user's preferences.
    pub fn preferences(&self) -> Settings {
        let defaults = Settings::default();
        Settings {
            main_window_frame: defaults.main_window_frame,
            connection_list_frame: defaults.connection_list_frame,
            save_directory: defaults.save_directory,
            query_editor_height: defaults.query_editor_height,
            ..self.clone()
        }
    }

    /// The settings in use.
    pub fn get(cx: &App) -> &Settings {
        cx.global::<Settings>()
    }

    /// Changes the settings, saves them, and lets observers of the global react.
    pub fn update(cx: &mut App, change: impl FnOnce(&mut Settings)) {
        let mut settings = cx.global::<Settings>().clone();
        change(&mut settings);
        let settings = settings.sanitized();
        if &settings == cx.global::<Settings>() {
            return;
        }
        if let Some(path) = cx.try_global::<SettingsFile>().map(|file| file.0.clone()) {
            if let Err(error) = settings.save(&path) {
                eprintln!("Could not save the settings to {}: {error}", path.display());
            }
        }
        cx.set_global(settings);
    }

    /// Reads the settings from `path` and makes them the global settings; missing or unreadable files give the defaults.
    pub fn install(path: PathBuf, cx: &mut App) {
        let settings = std::fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice::<Settings>(&data).ok())
            .unwrap_or_default()
            .sanitized();
        cx.set_global(SettingsFile(path));
        cx.set_global(settings);
    }

    fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let data = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, data)?;
        std::fs::rename(&temporary, path)
    }

    /// The same settings with out-of-range values and unknown themes replaced by their defaults.
    fn sanitized(mut self) -> Self {
        self.light_theme = crate::theme::color_theme(&self.light_theme, false).id.into();
        self.dark_theme = crate::theme::color_theme(&self.dark_theme, true).id.into();
        if !Self::TABLE_PAGE_SIZES.contains(&self.table_page_size) {
            self.table_page_size = Self::DEFAULT_TABLE_PAGE_SIZE;
        }
        if !Self::QUERY_ROW_LIMITS.contains(&self.query_row_limit) {
            self.query_row_limit = Self::DEFAULT_QUERY_ROW_LIMIT;
        }
        if !Self::NOTIFY_AFTER_SECONDS.contains(&self.notify_after_seconds) {
            self.notify_after_seconds = Self::DEFAULT_NOTIFY_AFTER_SECONDS;
        }
        self.editor_font_size = self.editor_font_size.clamp(9., 32.);
        self.grid_font_size = self.grid_font_size.clamp(12., 24.);
        self.window_opacity = if self.window_opacity.is_finite() { (self.window_opacity.clamp(Self::MIN_WINDOW_OPACITY, Self::OPAQUE) * 100.).round() / 100. } else { Self::OPAQUE };
        self
    }
}

struct SettingsFile(PathBuf);

impl Global for SettingsFile {}

#[cfg(test)]
mod tests {
    use super::{Appearance, Settings};

    #[test]
    fn unknown_and_out_of_range_values_fall_back_to_defaults() {
        let settings: Settings = serde_json::from_str(r#"{"tablePageSize": 7, "editorFontSize": 99, "gridFontSize": 4, "vimKeyBindings": true}"#).unwrap();
        let settings = settings.sanitized();
        assert_eq!(settings.table_page_size, 300);
        assert_eq!(settings.editor_font_size, 32.);
        assert_eq!(settings.grid_font_size, 12.);
        assert!(settings.vim_key_bindings);
        assert!(settings.notifies_on_completion);
    }

    #[test]
    fn round_trips_through_json() {
        let mut settings = Settings::default();
        settings.shortcuts.insert("query.format".into(), "ctrl-shift-f".into());
        settings.appearance = Appearance::Dark;
        let text = serde_json::to_string(&settings).unwrap();
        assert_eq!(serde_json::from_str::<Settings>(&text).unwrap(), settings);
    }

    #[test]
    fn vim_keys_round_trip_and_older_files_have_none() {
        let mut settings = Settings::default();
        settings.vim_keys.insert("left".into(), "n".into());
        let text = serde_json::to_string(&settings).unwrap();
        assert!(text.contains(r#""vimKeys":{"left":"n"}"#));
        assert_eq!(serde_json::from_str::<Settings>(&text).unwrap(), settings);
        let older: Settings = serde_json::from_str(r#"{"vimKeyBindings": true}"#).unwrap();
        assert!(older.vim_keys.is_empty());
    }

    #[test]
    fn older_files_with_an_editor_palette_get_the_juiz_themes() {
        let older: Settings = serde_json::from_str(r#"{"editorPalette": "highContrast", "vimKeyBindings": true}"#).unwrap();
        let older = older.sanitized();
        assert_eq!((older.light_theme.as_str(), older.dark_theme.as_str()), ("juiz", "juiz"));
        assert!(older.vim_key_bindings);
        assert!(!serde_json::to_string(&older).unwrap().contains("editorPalette"));
    }

    #[test]
    fn window_opacity_and_blur_round_trip_and_older_files_get_opaque_windows() {
        let settings = Settings { window_opacity: 0.8, window_blur: false, ..Settings::default() };
        let text = serde_json::to_string(&settings).unwrap();
        assert!(text.contains(r#""windowOpacity":0.8"#) && text.contains(r#""windowBlur":false"#));
        assert_eq!(serde_json::from_str::<Settings>(&text).unwrap().sanitized(), settings);
        let older: Settings = serde_json::from_str(r#"{"appearance": "dark", "vimKeyBindings": true}"#).unwrap();
        let older = older.sanitized();
        assert_eq!((older.window_opacity, older.window_blur), (1., true));
        assert_eq!(older.appearance, Appearance::Dark);
    }

    #[test]
    fn window_opacity_stays_between_half_and_whole_in_steps_of_a_hundredth() {
        let opacity = |value: f32| Settings { window_opacity: value, ..Settings::default() }.sanitized().window_opacity;
        assert_eq!(opacity(0.1), 0.5);
        assert_eq!(opacity(1.7), 1.);
        assert_eq!(opacity(f32::NAN), 1.);
        assert_eq!(opacity(0.8049), 0.8);
        assert_eq!(opacity(0.756), 0.76);
    }

    #[test]
    fn chosen_themes_round_trip_and_unknown_ones_become_juiz() {
        let mut settings = Settings::default();
        settings.light_theme = "everforest".into();
        settings.dark_theme = "ayu-mirage".into();
        let text = serde_json::to_string(&settings).unwrap();
        assert!(text.contains(r#""lightTheme":"everforest""#) && text.contains(r#""darkTheme":"ayu-mirage""#));
        assert_eq!(serde_json::from_str::<Settings>(&text).unwrap().sanitized(), settings);
        let unknown: Settings = serde_json::from_str(r#"{"lightTheme": "solarized-osaka", "darkTheme": "no-such-theme"}"#).unwrap();
        let unknown = unknown.sanitized();
        assert_eq!((unknown.light_theme.as_str(), unknown.dark_theme.as_str()), ("juiz", "juiz"));
    }
}
