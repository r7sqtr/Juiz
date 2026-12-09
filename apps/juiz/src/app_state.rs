use std::path::{Path, PathBuf};
use std::sync::Arc;

use juiz_session::SessionFactory;
use juiz_tunnel::SshTunnelOptions;
use juiz_store::{
    CERVUS_KEYCHAIN_SERVICE, ColumnLayoutStore, ConnectionStore, KEYCHAIN_SERVICE, KeychainPasswordStore, PasswordStore, PinnedTableStore, QueryHistoryStore,
    QueryTabStore, application_support_directory, cervus_application_support_directory, move_from_cervus,
};
use gpui_kit::*;

/// Where Juiz keeps its files and secrets, and how it opens sessions. Set once at launch.
pub struct AppState {
    pub data_directory: PathBuf,
    pub connection_store: ConnectionStore,
    pub passwords: Arc<dyn PasswordStore>,
    pub factory: SessionFactory,
    pub layouts: Arc<ColumnLayoutStore>,
    pub pins: Arc<PinnedTableStore>,
    pub history: Arc<QueryHistoryStore>,
    pub tabs: Arc<QueryTabStore>,
}

impl Global for AppState {}

impl AppState {
    /// The data directory: `JUIZ_DATA_DIR` when set (for development), otherwise the platform's location for Juiz.
    pub fn data_directory() -> PathBuf {
        std::env::var_os("JUIZ_DATA_DIR").map(PathBuf::from).unwrap_or_else(application_support_directory)
    }

    pub fn install(cx: &mut App) {
        let data_directory = Self::data_directory();
        let passwords = Arc::new(KeychainPasswordStore::new(KEYCHAIN_SERVICE));
        if std::env::var_os("JUIZ_DATA_DIR").is_none() {
            move_from_cervus_once(&data_directory, passwords.as_ref());
        }
        Self::install_with(data_directory, passwords, cx);
    }

    /// Installs the state with a given data directory and password store, as snapshot mode does.
    pub fn install_with(data_directory: PathBuf, passwords: Arc<dyn PasswordStore>, cx: &mut App) {
        let state = AppState {
            connection_store: ConnectionStore::new(data_directory.join("connections.json")),
            passwords,
            factory: SessionFactory::new(SshTunnelOptions::standard(&data_directory.join("known_hosts"))),
            layouts: Arc::new(ColumnLayoutStore::new(data_directory.join("column-layouts.json"))),
            pins: Arc::new(PinnedTableStore::new(data_directory.join("pinned-tables.json"))),
            history: Arc::new(QueryHistoryStore::new(data_directory.join("history"))),
            tabs: Arc::new(QueryTabStore::new(data_directory.join("editors"))),
            data_directory,
        };
        cx.set_global(state);
    }

    pub fn get(cx: &App) -> &AppState {
        cx.global::<AppState>()
    }
}

/// Moves the files and passwords this app kept while it was named Cervus, the first time Juiz starts.
fn move_from_cervus_once(data_directory: &Path, passwords: &dyn PasswordStore) {
    let cervus_passwords = KeychainPasswordStore::new(CERVUS_KEYCHAIN_SERVICE);
    match move_from_cervus(&cervus_application_support_directory(), data_directory, &cervus_passwords, passwords) {
        Ok(Some(moved)) => {
            eprintln!("juiz: moved the files of Cervus to {} and {} saved passwords", data_directory.display(), moved.passwords_moved);
            for error in moved.password_errors {
                eprintln!("juiz: {error}");
            }
        }
        Ok(None) => {}
        Err(error) => eprintln!("juiz: the files of Cervus were not moved: {error}"),
    }
}
