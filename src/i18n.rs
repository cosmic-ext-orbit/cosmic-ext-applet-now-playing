// SPDX-License-Identifier: GPL-3.0-only

use std::sync::LazyLock;

use i18n_embed::{
    DefaultLocalizer, LanguageLoader, Localizer,
    fluent::{FluentLanguageLoader, fluent_language_loader},
    unic_langid::LanguageIdentifier,
};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "i18n/"]
struct Localizations;

pub fn init(requested_languages: &[LanguageIdentifier]) {
    if let Err(why) = localizer().select(requested_languages) {
        eprintln!("error while loading fluent localizations: {why}");
    }
}

#[must_use]
pub fn localizer() -> Box<dyn Localizer> {
    Box::from(DefaultLocalizer::new(&*LANGUAGE_LOADER, &Localizations))
}

pub static LANGUAGE_LOADER: LazyLock<FluentLanguageLoader> = LazyLock::new(|| {
    let loader: FluentLanguageLoader = fluent_language_loader!();

    loader
        .load_fallback_language(&Localizations)
        .expect("Error while loading fallback language");

    loader
});

#[macro_export]
macro_rules! fl {
    ($message_id:literal) => {{
        i18n_embed_fl::fl!($crate::i18n::LANGUAGE_LOADER, $message_id)
    }};

    ($message_id:literal, $($args:expr),*) => {{
        i18n_embed_fl::fl!($crate::i18n::LANGUAGE_LOADER, $message_id, $($args), *)
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_languages_cover_all_labels_and_unknown_languages_fall_back() {
        let english = Localizations::get("en/cosmic_ext_applet_now_playing.ftl").unwrap();
        let english = std::str::from_utf8(&english.data).unwrap();
        let keys: Vec<_> = english
            .lines()
            .filter_map(|line| line.split_once(" = ").map(|(key, _)| key))
            .collect();
        for locale in ["en", "cs", "es", "nl", "pl", "sv", "uk"] {
            let file =
                Localizations::get(&format!("{locale}/cosmic_ext_applet_now_playing.ftl")).unwrap();
            let contents = std::str::from_utf8(&file.data).unwrap();
            let loader = fluent_language_loader!();
            i18n_embed::select(&loader, &Localizations, &[locale.parse().unwrap()]).unwrap();
            for key in &keys {
                assert!(
                    contents
                        .lines()
                        .any(|line| line.starts_with(&format!("{key} = "))),
                    "missing {key} in {locale}"
                );
                let translated = loader.get(key);
                assert!(!translated.is_empty());
                assert_ne!(&translated, key);
            }
        }
        let loader = fluent_language_loader!();
        i18n_embed::select(&loader, &Localizations, &["zz".parse().unwrap()]).unwrap();
        assert_eq!(
            loader.get("seek-forward-tooltip"),
            "Seek forward 10 seconds"
        );
        assert_eq!(
            loader.get("automatically-switch-players"),
            "Automatically switch players"
        );
    }
}
