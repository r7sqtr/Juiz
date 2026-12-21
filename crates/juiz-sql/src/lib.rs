//! Text handling of SQL: splitting scripts into statements, telling reads from writes, checking typed filters,
//! hiding passwords, formatting, checks while typing, and completion.

pub mod classifier;
pub mod completion;
pub mod database_change;
pub mod diagnostics;
pub mod formatter;
mod lexer;
pub mod raw_filter;
pub mod scope;
pub mod secrets;
pub mod splitter;

pub use completion::{SqlCompletionCatalog, SqlCompletionContext, SqlCompletionItem, SqlCompletionItemKind};
pub use diagnostics::{SqlDiagnostic, SqlDiagnosticSeverity};
pub use formatter::{SqlFormatOptions, SqlKeywordCase};
pub use raw_filter::{RawFilterProblem, check_raw_filter};
pub use scope::{SqlFunctionSignature, SqlScope, SqlTableBinding};
pub use splitter::SqlStatement;
