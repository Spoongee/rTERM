//! Ustawienia aplikacji, profile i sesje zapisywane w localStorage.

use crate::themes::{default_custom, Theme};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomProfile {
    pub name: String,
    pub command: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub custom_theme: Theme,
    pub font_family: String,
    pub font_size: u32,
    pub line_height: f32,
    pub cursor_shape: String,
    pub cursor_blink: bool,
    pub scrollback: usize,
    pub padding: u32,
    pub default_profile: String,
    pub restore_session: bool,
    pub copy_on_select: bool,
    /// auto (język systemu) albo kod: pl, en, de, fr, es.
    pub language: String,
    pub custom_profiles: Vec<CustomProfile>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: "Campbell".into(),
            custom_theme: default_custom(),
            font_family: "'Cascadia Code','Cascadia Mono','Iosevka Nerd Font',Consolas,'Courier New',monospace".into(),
            font_size: 14,
            line_height: 1.2,
            cursor_shape: "bar".into(),
            cursor_blink: true,
            scrollback: 3000,
            padding: 8,
            default_profile: "builtin".into(),
            restore_session: true,
            copy_on_select: false,
            language: "auto".into(),
            custom_profiles: Vec::new(),
        }
    }
}

/// Wbudowane profile: (id, nazwa, polecenie).
pub const PROFILES: &[(&str, &str, &str)] = &[
    ("builtin", "Wbudowana powłoka", "builtin"),
    ("powershell", "Windows PowerShell", "powershell.exe"),
    ("pwsh", "PowerShell 7", "pwsh.exe"),
    ("cmd", "Wiersz polecenia", "cmd.exe"),
    ("wsl", "WSL", "wsl.exe"),
];

/// (id, nazwa, polecenie) dla wbudowanych i własnych profili.
pub fn all_profiles(s: &Settings) -> Vec<(String, String, String)> {
    let mut v: Vec<(String, String, String)> =
        PROFILES.iter().map(|(i, n, c)| (i.to_string(), n.to_string(), c.to_string())).collect();
    for p in &s.custom_profiles {
        v.push((format!("custom:{}", p.name), p.name.clone(), p.command.clone()));
    }
    v
}

/// Zwraca (nazwa, polecenie); nieznany profil wraca do wbudowanej powłoki.
pub fn resolve_profile(s: &Settings, id: &str) -> (String, String) {
    all_profiles(s)
        .into_iter()
        .find(|(i, _, _)| i == id)
        .map(|(_, n, c)| (n, c))
        .unwrap_or_else(|| ("Wbudowana powłoka".into(), "builtin".into()))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SavedNode {
    Leaf { profile: String },
    Split { vertical: bool, ratio: f64, a: Box<SavedNode>, b: Box<SavedNode> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedTab {
    pub root: SavedNode,
    pub focus: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedSession {
    pub tabs: Vec<SavedTab>,
    pub active: usize,
}

const SETTINGS_KEY: &str = "rterm.settings";
const LAST_KEY: &str = "rterm.last-session";
const SESSIONS_KEY: &str = "rterm.sessions";

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn get(key: &str) -> Option<String> {
    storage()?.get_item(key).ok().flatten()
}

fn set(key: &str, value: &str) {
    if let Some(s) = storage() {
        let _ = s.set_item(key, value);
    }
}

pub fn load_settings() -> Settings {
    get(SETTINGS_KEY).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()
}

pub fn save_settings(s: &Settings) {
    if let Ok(j) = serde_json::to_string(s) {
        set(SETTINGS_KEY, &j);
    }
}

pub fn load_last_session() -> Option<SavedSession> {
    get(LAST_KEY).and_then(|j| serde_json::from_str(&j).ok())
}

pub fn save_last_session(s: &SavedSession) {
    if let Ok(j) = serde_json::to_string(s) {
        set(LAST_KEY, &j);
    }
}

pub fn load_sessions() -> BTreeMap<String, SavedSession> {
    get(SESSIONS_KEY).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()
}

pub fn save_sessions(m: &BTreeMap<String, SavedSession>) {
    if let Ok(j) = serde_json::to_string(m) {
        set(SESSIONS_KEY, &j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_and_defaults() {
        let s = Settings::default();
        let j = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&j).unwrap();
        assert_eq!(s, back);
        // brakujące pola dostają wartości domyślne
        let partial: Settings = serde_json::from_str(r#"{"font_size": 18}"#).unwrap();
        assert_eq!(partial.font_size, 18);
        assert_eq!(partial.theme, "Campbell");
    }

    #[test]
    fn profile_resolution() {
        let mut s = Settings::default();
        s.custom_profiles.push(CustomProfile { name: "Ubuntu".into(), command: "wsl.exe -d Ubuntu".into() });
        assert_eq!(resolve_profile(&s, "custom:Ubuntu").1, "wsl.exe -d Ubuntu");
        assert_eq!(resolve_profile(&s, "cmd").1, "cmd.exe");
        assert_eq!(resolve_profile(&s, "nope").1, "builtin");
    }

    #[test]
    fn session_roundtrip() {
        let sess = SavedSession {
            tabs: vec![SavedTab {
                root: SavedNode::Split {
                    vertical: true,
                    ratio: 0.4,
                    a: Box::new(SavedNode::Leaf { profile: "cmd".into() }),
                    b: Box::new(SavedNode::Leaf { profile: "wsl".into() }),
                },
                focus: 1,
            }],
            active: 0,
        };
        let j = serde_json::to_string(&sess).unwrap();
        let back: SavedSession = serde_json::from_str(&j).unwrap();
        assert_eq!(back.tabs[0].focus, 1);
    }
}
