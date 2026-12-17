//! What Juiz keeps between launches: saved connections and their passwords, the form that edits them,
//! connection URLs, query history, query tabs, column layouts, and the import from the Swift app.

mod column_layout;
mod connection_store;
mod connection_url;
mod directories;
mod draft;
mod error;
mod files;
mod former_name;
mod history;
mod import;
mod passwords;
mod pinned_tables;
mod profile;
mod query_tabs;

pub use column_layout::*;
pub use connection_store::*;
pub use connection_url::*;
pub use directories::*;
pub use draft::*;
pub use error::*;
pub use files::{create_private_directory, open_private_for_append, replace_file, secure_data_directory, write_private_file};
pub use former_name::*;
pub use history::*;
pub use import::*;
pub use passwords::*;
pub use pinned_tables::*;
pub use profile::*;
pub use query_tabs::*;

#[cfg(test)]
mod tests;
