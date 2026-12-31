//! What the user can change on the settings page.

use serde::{Deserialize, Serialize};

use crate::sleep::Timing;
use crate::store::Store;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Seconds after leaving a tab.
    pub rest: u64,
    pub freeze: u64,
    pub sleep: u64,
    pub max_loaded: usize,
    pub block_ads: bool,
    pub search: String,
    pub save_passwords: bool,
    /// "light", "dark" or "system" (same as Windows).
    pub theme: String,
    /// The picture behind the glass, or "none" for plain colours.
    pub background: String,
    pub auto_update: bool,
    /// AI apps on this PC may open and use tabs.
    pub ai_control: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let t = Timing::default();
        Settings {
            rest: t.rest,
            freeze: t.freeze,
            sleep: t.sleep,
            max_loaded: t.max_loaded,
            block_ads: true,
            search: "google".into(),
            save_passwords: false,
            theme: "system".into(),
            background: "waves".into(),
            auto_update: true,
            ai_control: false,
        }
    }
}

impl Settings {
    pub fn load(store: &Store) -> Self {
        store.get("settings").and_then(|s| serde_json::from_str::<Self>(&s).ok()).unwrap_or_default().checked()
    }

    pub fn save(&self, store: &Store) {
        if let Ok(s) = serde_json::to_string(self) {
            let _ = store.set("settings", &s);
        }
    }

    /// Keeps the values sensible, whatever was typed.
    pub fn checked(mut self) -> Self {
        self.rest = self.rest.clamp(2, 3600);
        self.freeze = self.freeze.clamp(self.rest, 24 * 3600);
        self.sleep = self.sleep.clamp(self.freeze, 7 * 24 * 3600);
        self.max_loaded = self.max_loaded.clamp(1, 100);
        if crate::glass::picture(&self.background).is_none() {
            self.background = "none".into();
        }
        if !matches!(self.theme.as_str(), "light" | "dark") {
            self.theme = "system".into();
        }
        self
    }

    pub fn timing(&self) -> Timing {
        Timing { rest: self.rest, freeze: self.freeze, sleep: self.sleep, max_loaded: self.max_loaded }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_and_loaded() {
        let store = Store::in_memory().unwrap();
        assert_eq!(Settings::load(&store), Settings::default());
        let s = Settings { max_loaded: 7, block_ads: false, ..Default::default() };
        s.save(&store);
        assert_eq!(Settings::load(&store), s);
        // Written by an older version, or damaged.
        store.set("settings", r#"{"max_loaded":0}"#).unwrap();
        assert_eq!(Settings::load(&store), Settings { max_loaded: 1, ..Default::default() });
        store.set("settings", "?").unwrap();
        assert_eq!(Settings::load(&store), Settings::default());
    }

    #[test]
    fn unknown_themes_follow_windows() {
        let theme = |t: &str| Settings { theme: t.into(), ..Default::default() }.checked().theme;
        assert_eq!([theme("light"), theme("dark"), theme("system"), theme("pink")], ["light", "dark", "system", "system"]);
    }

    #[test]
    fn stages_stay_in_order() {
        let s = Settings { rest: 100, freeze: 5, sleep: 1, ..Default::default() }.checked();
        assert!(s.rest <= s.freeze && s.freeze <= s.sleep);
    }
}
