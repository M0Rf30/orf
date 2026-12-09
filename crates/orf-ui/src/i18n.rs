// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Interface text in Fluent: English is the fallback, Italian the other language.
//!
//! Write `t!("message-id")` or `t!("message-id", name = value)`; the id is checked against the
//! English file when the crate compiles.

use std::sync::OnceLock;

use i18n_embed::LanguageLoader as _;
use i18n_embed::fluent::{FluentLanguageLoader, fluent_language_loader};
use i18n_embed::unic_langid::LanguageIdentifier;
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "i18n"]
struct Localizations;

/// The languages the interface is translated into, as (code, own name).
pub const LANGUAGES: &[(&str, &str)] = &[("en", "English"), ("it", "Italiano")];

fn build() -> FluentLanguageLoader {
    let loader = fluent_language_loader!();
    loader
}

/// The loader every `t!` reads from.
pub fn loader() -> &'static FluentLanguageLoader {
    static LOADER: OnceLock<FluentLanguageLoader> = OnceLock::new();
    LOADER.get_or_init(|| {
        let loader = build();
        select(None, &loader);
        loader
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn requested_languages() -> Vec<LanguageIdentifier> {
    use i18n_embed::DesktopLanguageRequester;
    DesktopLanguageRequester::requested_languages()
}

#[cfg(target_arch = "wasm32")]
fn requested_languages() -> Vec<LanguageIdentifier> {
    use i18n_embed::WebLanguageRequester;
    WebLanguageRequester::requested_languages()
}

fn select(choice: Option<&str>, loader: &FluentLanguageLoader) {
    let requested: Vec<LanguageIdentifier> = match choice {
        Some(code) if code != "auto" => code.parse().ok().into_iter().collect(),
        _ => requested_languages(),
    };
    if let Err(error) = i18n_embed::select(loader, &Localizations, &requested) {
        tracing::warn!("cannot load the interface language: {error}");
    }
    // Names such as user names sit in the middle of sentences; isolation marks would show as
    // boxes in some fonts. Only bundles that are already loaded take the setting.
    loader.set_use_isolating(false);
}

/// Switches the interface language: `"auto"` follows the desktop, otherwise a code of
/// [`LANGUAGES`].
pub fn set_language(choice: &str) {
    select(Some(choice), loader());
}

/// The language in use, as a code of [`LANGUAGES`].
#[must_use]
pub fn current() -> String {
    loader().current_language().language.as_str().to_owned()
}

/// Looks a message up: `t!("id")` or `t!("id", name = value, ...)`.
#[macro_export]
macro_rules! t {
    ($id:literal) => {
        i18n_embed_fl::fl!($crate::i18n::loader(), $id)
    };
    ($id:literal, $($name:ident = $value:expr),+ $(,)?) => {
        i18n_embed_fl::fl!($crate::i18n::loader(), $id, $($name = ($value)),+)
    };
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    const EN: &str = include_str!("../i18n/en/orf-ui.ftl");
    const IT: &str = include_str!("../i18n/it/orf-ui.ftl");

    /// Message id -> the sorted variables it uses.
    fn messages(source: &str) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut current: Option<String> = None;
        for line in source.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            if !line.starts_with(char::is_whitespace)
                && let Some((id, _)) = line.split_once('=')
            {
                let id = id.trim().to_owned();
                out.entry(id.clone()).or_default();
                current = Some(id);
            }
            if let Some(id) = &current {
                let vars = out.entry(id.clone()).or_default();
                let mut rest = line;
                while let Some(at) = rest.find('$') {
                    let name: String = rest[at + 1..]
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                        .collect();
                    if !vars.contains(&name) {
                        vars.push(name);
                    }
                    rest = &rest[at + 1..];
                }
            }
        }
        for vars in out.values_mut() {
            vars.sort();
        }
        out
    }

    #[test]
    fn italian_has_every_english_message_with_the_same_variables() {
        let (en, it) = (messages(EN), messages(IT));
        let missing: Vec<_> = en.keys().filter(|k| !it.contains_key(*k)).collect();
        let extra: Vec<_> = it.keys().filter(|k| !en.contains_key(*k)).collect();
        assert!(missing.is_empty(), "not translated: {missing:?}");
        assert!(extra.is_empty(), "not in English: {extra:?}");
        for (id, vars) in &en {
            assert_eq!(Some(vars), it.get(id), "variables of {id} differ");
        }
    }
}
