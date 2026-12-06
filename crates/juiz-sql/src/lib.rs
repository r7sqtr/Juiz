//! Text handling of SQL: splitting scripts into statements, telling reads from writes, formatting, checks
//! while typing, and completion.

pub mod classifier;
pub mod completion;
pub mod diagnostics;
pub mod formatter;
pub mod scope;
pub mod splitter;

pub use completion::{SqlCompletionCatalog, SqlCompletionContext, SqlCompletionItem, SqlCompletionItemKind};
pub use diagnostics::{SqlDiagnostic, SqlDiagnosticSeverity};
pub use formatter::{SqlFormatOptions, SqlKeywordCase};
pub use scope::{SqlFunctionSignature, SqlScope, SqlTableBinding};
pub use splitter::SqlStatement;
