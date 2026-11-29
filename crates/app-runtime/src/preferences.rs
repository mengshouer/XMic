//! Persisted native UI preferences, independent of the rendering framework.
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub fn is_dark(self, system_is_dark: bool) -> bool {
        match self {
            Self::System => system_is_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "zh-CN")]
    Chinese,
    #[serde(rename = "en")]
    English,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct UiPreferences {
    pub language: Language,
    pub theme: ThemePreference,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_preferences_preserve_the_existing_defaults() {
        let prefs: UiPreferences = serde_json::from_str("{}").unwrap();
        assert_eq!(prefs, UiPreferences::default());
    }

    #[test]
    fn explicit_theme_overrides_the_system() {
        assert!(!ThemePreference::Light.is_dark(true));
        assert!(ThemePreference::Dark.is_dark(false));
        assert!(ThemePreference::System.is_dark(true));
        assert!(!ThemePreference::System.is_dark(false));
    }

    #[test]
    fn wire_values_match_existing_ui_preferences() {
        let prefs = UiPreferences {
            language: Language::English,
            theme: ThemePreference::Dark,
        };
        let json = serde_json::to_value(prefs).unwrap();
        assert_eq!(json["language"], "en");
        assert_eq!(json["theme"], "dark");
        assert_eq!(
            serde_json::from_value::<UiPreferences>(json).unwrap(),
            prefs
        );
        assert!(serde_json::from_str::<UiPreferences>(r#"{"theme":"unknown"}"#).is_err());
    }
}
