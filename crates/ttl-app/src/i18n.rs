//! Built-in localization (`i18n`) engine with deterministic fallback chain
//! (SRS Section 5.2):
//!
//! 1. Active selected locale (Core or Addon catalog)
//! 2. Base language tag (e.g. `es-AR` -> `es-MX`)
//! 3. Core default (`en-US`)
//! 4. Raw translation key + `tracing::warn!` (never panics or returns empty)

use std::collections::{BTreeMap, HashMap};

use tracing::warn;

const EN_US_JSON: &str = include_str!("../locales/en-US.json");
const ES_MX_JSON: &str = include_str!("../locales/es-MX.json");

/// Default fallback locale guaranteed to be embedded in `ttl-app`.
pub const DEFAULT_LOCALE: &str = "en-US";

/// Localization catalog supporting built-in and hot-loaded community locales.
#[derive(Debug, Clone)]
pub struct I18n {
    active_locale: String,
    catalogs: BTreeMap<String, HashMap<String, String>>,
}

impl I18n {
    /// Creates the localization engine preloaded with `en-US` and `es-MX`.
    #[must_use]
    pub fn new(initial_locale: &str) -> Self {
        let mut catalogs = BTreeMap::new();

        if let Ok(en_map) = serde_json::from_str::<HashMap<String, String>>(EN_US_JSON) {
            catalogs.insert(DEFAULT_LOCALE.to_owned(), en_map);
        }
        if let Ok(es_map) = serde_json::from_str::<HashMap<String, String>>(ES_MX_JSON) {
            catalogs.insert("es-MX".to_owned(), es_map);
        }

        let active_locale = if initial_locale.trim().is_empty() {
            DEFAULT_LOCALE.to_owned()
        } else {
            initial_locale.to_owned()
        };

        Self {
            active_locale,
            catalogs,
        }
    }

    /// Returns the currently selected locale tag (e.g. `en-US`, `es-MX`).
    #[must_use]
    pub fn active_locale(&self) -> &str {
        &self.active_locale
    }

    /// Switches the active locale at runtime without restarting the application.
    pub fn set_locale(&mut self, locale: impl Into<String>) {
        self.active_locale = locale.into();
    }

    /// Registers or updates a locale catalog at runtime (`locale:register` addons).
    pub fn register_locale(
        &mut self,
        locale: impl Into<String>,
        entries: HashMap<String, String>,
    ) {
        self.catalogs.insert(locale.into(), entries);
    }

    /// Lists all registered locale tags in deterministic sorted order.
    #[must_use]
    pub fn available_locales(&self) -> Vec<String> {
        self.catalogs.keys().cloned().collect()
    }

    /// Translates `key` following the deterministic 4-step fallback chain.
    #[must_use]
    pub fn t<'a>(&'a self, key: &'a str) -> &'a str {
        // 1. Exact active locale match.
        if let Some(val) = self
            .catalogs
            .get(&self.active_locale)
            .and_then(|map| map.get(key))
        {
            return val.as_str();
        }

        // 2. Base language tag fallback (e.g. `es-AR` -> `es-MX`).
        let base_lang = base_language_tag(&self.active_locale);
        if !base_lang.is_empty() {
            for (tag, map) in &self.catalogs {
                if tag != &self.active_locale
                    && base_language_tag(tag).eq_ignore_ascii_case(base_lang)
                    && let Some(val) = map.get(key)
                {
                    return val.as_str();
                }
            }
        }

        // 3. Core default (`en-US`).
        if let Some(val) = self
            .catalogs
            .get(DEFAULT_LOCALE)
            .and_then(|map| map.get(key))
        {
            return val.as_str();
        }

        // 4. Raw translation key + warning.
        warn!(locale = %self.active_locale, key, "Missing translation key; falling back to raw key");
        key
    }
}

fn base_language_tag(locale: &str) -> &str {
    locale
        .split(['-', '_'])
        .next()
        .unwrap_or(locale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_between_en_us_and_es_mx() {
        let mut i18n = I18n::new("en-US");
        assert_eq!(i18n.t("toolbar.save_layout"), "Save Layout");

        i18n.set_locale("es-MX");
        assert_eq!(i18n.t("toolbar.save_layout"), "Guardar diseño");
    }

    #[test]
    fn falls_back_through_base_language_then_en_us_then_raw_key() {
        let mut i18n = I18n::new("es-AR");
        // 1 -> 2: es-AR falls back to es-MX via base language `es`.
        assert_eq!(i18n.t("toolbar.save_layout"), "Guardar diseño");

        // 1 -> 2 -> 3: register a partial custom locale that lacks a key; falls back to en-US.
        let mut partial_fr = HashMap::new();
        partial_fr.insert("toolbar.language".to_owned(), "Langue".to_owned());
        i18n.register_locale("fr-FR", partial_fr);
        i18n.set_locale("fr-FR");
        assert_eq!(i18n.t("toolbar.language"), "Langue");
        assert_eq!(i18n.t("toolbar.save_layout"), "Save Layout");

        // 4: completely missing key returns raw key without panicking.
        assert_eq!(i18n.t("nonexistent.key"), "nonexistent.key");
    }

    #[test]
    fn runtime_hot_loaded_addon_locale_overrides_and_falls_back() {
        let mut i18n = I18n::new("en-US");
        let mut ja = HashMap::new();
        ja.insert("toolbar.connect".to_owned(), "接続".to_owned());
        ja.insert("panel.core.addon_manager".to_owned(), "アドオン管理".to_owned());

        // Hot-load ja-JP at runtime without restarting.
        i18n.register_locale("ja-JP", ja);
        assert!(i18n.available_locales().contains(&"ja-JP".to_owned()));

        i18n.set_locale("ja-JP");
        assert_eq!(i18n.t("toolbar.connect"), "接続");
        assert_eq!(i18n.t("panel.core.addon_manager"), "アドオン管理");
        // Missing key in partial addon catalog falls back cleanly to en-US.
        assert_eq!(i18n.t("toolbar.save_layout"), "Save Layout");

        // Sub-locale ja-Kana falls back to hot-loaded ja-JP via base language tag `ja`.
        i18n.set_locale("ja-Kana");
        assert_eq!(i18n.t("toolbar.connect"), "接続");
    }

    #[test]
    fn en_us_and_es_mx_have_exact_key_parity() {
        use std::collections::BTreeSet;

        let en: HashMap<String, String> = serde_json::from_str(EN_US_JSON).unwrap();
        let es: HashMap<String, String> = serde_json::from_str(ES_MX_JSON).unwrap();

        let en_keys: BTreeSet<&String> = en.keys().collect();
        let es_keys: BTreeSet<&String> = es.keys().collect();

        let missing_in_es: Vec<&&String> = en_keys.difference(&es_keys).collect();
        let missing_in_en: Vec<&&String> = es_keys.difference(&en_keys).collect();

        assert!(
            missing_in_es.is_empty(),
            "keys present in en-US.json but missing in es-MX.json: {missing_in_es:?}"
        );
        assert!(
            missing_in_en.is_empty(),
            "keys present in es-MX.json but missing in en-US.json: {missing_in_en:?}"
        );
    }

    #[test]
    fn all_five_locale_catalogs_have_exact_key_parity() {
        use std::collections::BTreeSet;
        use std::path::Path;

        let en: HashMap<String, String> = serde_json::from_str(EN_US_JSON).unwrap();
        let en_keys: BTreeSet<&String> = en.keys().collect();

        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let addon_locales = manifest_dir.join("../../addons/ja-zh-locales/locales");

        for (name, path) in [
            ("es-MX", manifest_dir.join("locales/es-MX.json")),
            ("ja-JP", addon_locales.join("ja-JP.json")),
            ("zh-CN", addon_locales.join("zh-CN.json")),
            ("zh-TW", addon_locales.join("zh-TW.json")),
        ] {
            let raw = std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("failed to read {name} at {}: {err}", path.display()));
            let catalog: HashMap<String, String> = serde_json::from_str(&raw)
                .unwrap_or_else(|err| panic!("invalid JSON in {name}: {err}"));
            let keys: BTreeSet<&String> = catalog.keys().collect();

            let missing: Vec<&&String> = en_keys.difference(&keys).collect();
            let extra: Vec<&&String> = keys.difference(&en_keys).collect();
            assert!(
                missing.is_empty(),
                "keys in en-US.json missing from {name}: {missing:?}"
            );
            assert!(
                extra.is_empty(),
                "extra keys in {name} not present in en-US.json: {extra:?}"
            );
        }
    }
}
