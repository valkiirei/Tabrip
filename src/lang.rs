//! Texts that Rust makes, in the language of the user. The window uses the same files through `@tr`.
//! All code keeps its texts in English, and `tr` changes them just before the user sees them.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

pub const LANGUAGES: [&str; 3] = ["en", "es", "fr"];
const FILES: [&str; 2] = [include_str!("../lang/es/LC_MESSAGES/tabrip.po"), include_str!("../lang/fr/LC_MESSAGES/tabrip.po")];

static NOW: AtomicUsize = AtomicUsize::new(0);

/// 0 follows the system, and the other numbers are places in `LANGUAGES`, from 1.
pub fn choose(setting: i32) -> &'static str {
    let system = || sys_locale::get_locale().and_then(|l| LANGUAGES.iter().position(|c| l.to_lowercase().starts_with(c)));
    let i = if setting > 0 { setting as usize - 1 } else { system().unwrap_or(0) };
    let i = i.min(LANGUAGES.len() - 1);
    NOW.store(i, Relaxed);
    LANGUAGES[i]
}

fn table(language: usize) -> &'static [(String, String)] {
    static TABLES: OnceLock<Vec<Vec<(String, String)>>> = OnceLock::new();
    &TABLES.get_or_init(|| FILES.iter().map(|f| read(f)).collect())[language - 1]
}

/// Each text of our files is on one line. Texts with more fixed letters come first, so that they win.
fn read(po: &str) -> Vec<(String, String)> {
    let value = |l: &str, key: &str| l.strip_prefix(key).and_then(|l| l.strip_suffix('"')).map(|t| t.replace("\\\"", "\""));
    let mut all = vec![];
    let mut id = String::new();
    for line in po.lines() {
        if let Some(t) = value(line, "msgid \"") {
            id = t;
        } else if let Some(t) = value(line, "msgstr \"").filter(|t| !t.is_empty()) {
            all.push((std::mem::take(&mut id), t));
        }
    }
    all.sort_by_key(|(id, _)| std::cmp::Reverse(id.replace("{}", "").len()));
    all
}

/// "Saved a.mp4" finds "Saved {}". What is in the place of {} is also translated when it is a known text.
/// ponytail: a video title that is equal to one of our texts is translated too. That is rare and harmless.
pub fn tr(text: &str) -> String {
    match NOW.load(Relaxed) {
        0 => text.into(),
        i => translate(text, table(i)),
    }
}

fn translate(text: &str, table: &[(String, String)]) -> String {
    if let Some((_, to)) = table.iter().find(|(id, _)| id == text) {
        return to.clone();
    }
    for (id, to) in table.iter().filter(|(id, _)| id.contains("{}") && id.len() > 4) {
        if let Some(parts) = holes(text, id) {
            let mut out = to.clone();
            for part in parts {
                // The marker cannot be in a normal text, so a "{}" in a file name stays as it is.
                out = out.replacen("{}", &translate(part, table).replace("{}", "\u{1}"), 1);
            }
            return out.replace('\u{1}', "{}");
        }
    }
    text.into()
}

/// The pieces of `text` in the places of {} in `pattern`.
fn holes<'a>(text: &'a str, pattern: &str) -> Option<Vec<&'a str>> {
    let mut fixed = pattern.split("{}");
    let mut rest = text.strip_prefix(fixed.next()?)?;
    let fixed: Vec<&str> = fixed.collect();
    let mut found = vec![];
    for (i, f) in fixed.iter().enumerate() {
        let at = if i + 1 == fixed.len() {
            rest.ends_with(f).then(|| rest.len() - f.len())?
        } else {
            rest.find(f)?
        };
        found.push(&rest[..at]);
        rest = &rest[at + f.len()..];
    }
    found.iter().all(|p| !p.is_empty()).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_with_holes() {
        let es = table(1);
        assert_eq!(translate("Saved 3 videos, 1 failed", es), "Guardado: 3 vídeos, 1 con error");
        assert_eq!(translate("Saved a {} b.mp4", es), "Guardado: a {} b.mp4");
        assert_eq!(translate("Could not install Deno: x", es), "No se pudo instalar Deno: x");
        assert_eq!(translate("My video title", es), "My video title");
    }

    #[test]
    fn every_window_text_has_all_translations() {
        let ui = [include_str!("../ui/app.slint"), include_str!("../ui/widgets.slint")].concat();
        for language in 1..LANGUAGES.len() {
            for text in ui.split("@tr(\"").skip(1).map(|t| t.split('"').next().unwrap()) {
                assert!(table(language).iter().any(|(id, _)| id == text), "{}: {text}", LANGUAGES[language]);
            }
            for (id, to) in table(language) {
                assert_eq!(id.matches("{}").count(), to.matches("{}").count(), "{id}");
            }
        }
    }
}
