//! Translation of the messages juiz-sql writes for problems found in SQL.
//!
//! Some messages carry names, such as `users has no column named nam.`; they are matched against their English
//! templates so the names can be put into the translated text.

use std::fmt::Display;

use gpui_kit::SharedString;

use crate::i18n::{tr, trf};

/// The English templates of the messages that carry names, with `%@` where a name goes.
const TEMPLATES: &[&str] = &[
    "%@ has no column named %@.",
    "%@ has no condition before it.",
    "%@ has no condition after it.",
    "%@ has no table after it.",
    "%@ is not a table or alias in this statement.",
    "There is no table named %@.",
];

/// The message in the user's language.
pub fn localized(message: &str) -> SharedString {
    for template in TEMPLATES {
        if let Some(arguments) = arguments_of(template, message) {
            let arguments: Vec<&dyn Display> = arguments.iter().map(|argument| argument as &dyn Display).collect();
            return trf(template, &arguments);
        }
    }
    tr(message)
}

/// The names `message` puts where `template` has `%@`, or `None` when it does not follow the template.
fn arguments_of<'a>(template: &str, message: &'a str) -> Option<Vec<&'a str>> {
    let mut parts = template.split("%@");
    let first = parts.next()?;
    let mut rest = message.strip_prefix(first)?;
    let literals: Vec<&str> = parts.collect();
    if literals.is_empty() {
        return None;
    }
    let mut arguments = Vec::with_capacity(literals.len());
    for (index, literal) in literals.iter().enumerate() {
        let is_last = index + 1 == literals.len();
        let end = if is_last {
            rest.strip_suffix(literal).map(str::len)?
        } else if literal.is_empty() {
            return None;
        } else {
            rest.find(literal)?
        };
        let argument = &rest[..end];
        if argument.is_empty() {
            return None;
        }
        arguments.push(argument);
        rest = &rest[end + literal.len()..];
    }
    Some(arguments)
}

#[cfg(test)]
mod tests {
    use super::arguments_of;

    #[test]
    fn names_are_taken_out_of_messages_that_follow_a_template() {
        assert_eq!(arguments_of("%@ has no column named %@.", "users has no column named nam."), Some(vec!["users", "nam"]));
        assert_eq!(arguments_of("There is no table named %@.", "There is no table named orders."), Some(vec!["orders"]));
        assert_eq!(arguments_of("%@ has no condition after it.", "WHERE has no condition after it."), Some(vec!["WHERE"]));
    }

    #[test]
    fn other_messages_do_not_match() {
        assert_eq!(arguments_of("%@ has no condition after it.", "This comma has nothing after it."), None);
        assert_eq!(arguments_of("%@ has no column named %@.", "SELECT has no columns."), None);
        assert_eq!(arguments_of("There is no table named %@.", "There is no table named ."), None);
        assert_eq!(arguments_of("This quote is not closed.", "This quote is not closed."), None);
    }
}
