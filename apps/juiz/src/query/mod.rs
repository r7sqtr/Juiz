//! The SQL side of a workspace: query tabs with their own connections, the SQL editor with its run controls,
//! results with client-side paging, sorting and editing, the history, and `.sql` files.

mod history;
#[cfg(test)]
mod itest;
mod logic;
mod review;
mod split;
mod style;
mod tab;
mod tabs;
mod view;

pub use tab::TabId;
pub use tabs::QueryTabs;
pub use view::{QueryView, QueryViewEvent};
