use std::collections::HashMap;
use std::fmt::Display;
use std::sync::LazyLock;

use gpui_kit::SharedString;

/// Japanese text for English source strings, taken over from the Swift app's `Localizable.strings`.
/// `None` when the user's language is not Japanese, so English source strings are shown as they are.
static JAPANESE: LazyLock<Option<HashMap<String, String>>> = LazyLock::new(|| {
    if cfg!(test) {
        return None;
    }
    let language = std::env::var("JUIZ_LANGUAGE").ok().or_else(sys_locale::get_locale).unwrap_or_default();
    if !language.starts_with("ja") {
        return None;
    }
    let table = read_japanese();
    crate::trace::mark("i18n: Japanese text read");
    table
});

/// The Japanese text bundled with Juiz, by English source string.
fn read_japanese() -> Option<HashMap<String, String>> {
    serde_json::from_str(include_str!("../assets/i18n/ja.json")).ok()
}

/// The text for an English source string in the user's language.
pub fn tr(source: &str) -> SharedString {
    match JAPANESE.as_ref().and_then(|table| table.get(source)) {
        Some(text) => SharedString::from(text.clone()),
        None => SharedString::from(source.to_string()),
    }
}

/// Like [`tr`], with `%@`, `%lld`, `%d` and positional `%1$@` placeholders filled from `arguments` in order.
pub fn trf(source: &str, arguments: &[&dyn Display]) -> SharedString {
    let template = match JAPANESE.as_ref().and_then(|table| table.get(source)) {
        Some(text) => text.as_str(),
        None => source,
    };
    SharedString::from(fill(template, arguments))
}

fn fill(template: &str, arguments: &[&dyn Display]) -> String {
    let mut output = String::with_capacity(template.len() + 16);
    let mut next = 0;
    let mut rest = template;
    while let Some(start) = rest.find('%') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(stripped) = after.strip_prefix('%') {
            output.push('%');
            rest = stripped;
            continue;
        }
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        let (position, after_position) = match after[digits.len()..].strip_prefix('$') {
            Some(remainder) if !digits.is_empty() => (digits.parse::<usize>().ok().map(|index| index.saturating_sub(1)), remainder),
            _ => (None, after),
        };
        let specifier = ["lld", "ld", "d", "@", "f"].iter().find(|specifier| after_position.starts_with(**specifier));
        match specifier {
            Some(specifier) => {
                let index = position.unwrap_or_else(|| {
                    let current = next;
                    next += 1;
                    current
                });
                if let Some(argument) = arguments.get(index) {
                    output.push_str(&argument.to_string());
                }
                rest = &after_position[specifier.len()..];
            }
            None => {
                output.push('%');
                rest = after;
            }
        }
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::{fill, read_japanese};

    /// Reads the bundled Japanese text, which Juiz does once, at its first translated string, and prints how long
    /// that takes (shown with `--nocapture`).
    #[test]
    fn reads_the_japanese_text() {
        let started = Instant::now();
        let table = read_japanese().expect("ja.json is a table of strings");
        eprintln!("juiz-timing  reading ja.json ({} strings): {:.2} ms", table.len(), started.elapsed().as_secs_f64() * 1_000.);
        assert_eq!(table.get("Connections").map(String::as_str), Some("接続"));
    }

    #[test]
    fn fills_placeholders_in_order_and_by_position() {
        assert_eq!(fill("%@ rows", &[&"12"]), "12 rows");
        assert_eq!(fill("%lld of %lld", &[&1, &3]), "1 of 3");
        assert_eq!(fill("%2$@ に %1$lld 件", &[&5, &"users"]), "users に 5 件");
        assert_eq!(fill("100%% done", &[]), "100% done");
    }
}
