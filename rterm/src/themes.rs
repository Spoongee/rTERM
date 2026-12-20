//! Motywy kolorystyczne (schematy w stylu Windows Terminal).

use crate::screen::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Theme {
    pub name: String,
    pub bg: String,
    pub fg: String,
    pub cursor: String,
    pub selection: String,
    pub ansi: Vec<String>,
}

pub const CUSTOM_THEME: &str = "Własny";

type Def = (&'static str, &'static str, &'static str, &'static str, &'static str, [&'static str; 16]);

const DEFS: &[Def] = &[
    (
        "Campbell",
        "#0C0C0C",
        "#CCCCCC",
        "#FFFFFF",
        "#FFFFFF40",
        ["#0C0C0C", "#C50F1F", "#13A10E", "#C19C00", "#0037DA", "#881798", "#3A96DD", "#CCCCCC", "#767676", "#E74856", "#16C60C", "#F9F1A5", "#3B78FF", "#B4009E", "#61D6D6", "#F2F2F2"],
    ),
    (
        "One Half Dark",
        "#282C34",
        "#DCDFE4",
        "#FFFFFF",
        "#FFFFFF40",
        ["#282C34", "#E06C75", "#98C379", "#E5C07B", "#61AFEF", "#C678DD", "#56B6C2", "#DCDFE4", "#5A6374", "#E06C75", "#98C379", "#E5C07B", "#61AFEF", "#C678DD", "#56B6C2", "#DCDFE4"],
    ),
    (
        "One Half Light",
        "#FAFAFA",
        "#383A42",
        "#4F525D",
        "#4F525D40",
        ["#383A42", "#E45649", "#50A14F", "#C18301", "#0184BC", "#A626A4", "#0997B3", "#FAFAFA", "#4F525D", "#DF6C75", "#98C379", "#E4C07A", "#61AFEF", "#C577DD", "#56B5C1", "#FFFFFF"],
    ),
    (
        "Solarized Dark",
        "#002B36",
        "#839496",
        "#FFFFFF",
        "#FFFFFF30",
        ["#002B36", "#DC322F", "#859900", "#B58900", "#268BD2", "#D33682", "#2AA198", "#EEE8D5", "#073642", "#CB4B16", "#586E75", "#657B83", "#839496", "#6C71C4", "#93A1A1", "#FDF6E3"],
    ),
    (
        "Solarized Light",
        "#FDF6E3",
        "#657B83",
        "#002B36",
        "#002B3030",
        ["#002B36", "#DC322F", "#859900", "#B58900", "#268BD2", "#D33682", "#2AA198", "#EEE8D5", "#073642", "#CB4B16", "#586E75", "#657B83", "#839496", "#6C71C4", "#93A1A1", "#FDF6E3"],
    ),
    (
        "Dracula",
        "#282A36",
        "#F8F8F2",
        "#F8F8F2",
        "#44475A",
        ["#21222C", "#FF5555", "#50FA7B", "#F1FA8C", "#BD93F9", "#FF79C6", "#8BE9FD", "#F8F8F2", "#6272A4", "#FF6E6E", "#69FF94", "#FFFFA5", "#D6ACFF", "#FF92DF", "#A4FFFF", "#FFFFFF"],
    ),
    (
        "Tokyo Night",
        "#1A1B26",
        "#C0CAF5",
        "#C0CAF5",
        "#33467C",
        ["#15161E", "#F7768E", "#9ECE6A", "#E0AF68", "#7AA2F7", "#BB9AF7", "#7DCFFF", "#A9B1D6", "#414868", "#F7768E", "#9ECE6A", "#E0AF68", "#7AA2F7", "#BB9AF7", "#7DCFFF", "#C0CAF5"],
    ),
    (
        "Gruvbox Dark",
        "#282828",
        "#EBDBB2",
        "#EBDBB2",
        "#EBDBB240",
        ["#282828", "#CC241D", "#98971A", "#D79921", "#458588", "#B16286", "#689D6A", "#A89984", "#928374", "#FB4934", "#B8BB26", "#FABD2F", "#83A598", "#D3869B", "#8EC07C", "#EBDBB2"],
    ),
    (
        "Nord",
        "#2E3440",
        "#D8DEE9",
        "#D8DEE9",
        "#434C5E",
        ["#3B4252", "#BF616A", "#A3BE8C", "#EBCB8B", "#81A1C1", "#B48EAD", "#88C0D0", "#E5E9F0", "#4C566A", "#BF616A", "#A3BE8C", "#EBCB8B", "#81A1C1", "#B48EAD", "#8FBCBB", "#ECEFF4"],
    ),
    (
        "Monokai",
        "#272822",
        "#F8F8F2",
        "#F8F8F0",
        "#49483E",
        ["#272822", "#F92672", "#A6E22E", "#F4BF75", "#66D9EF", "#AE81FF", "#A1EFE4", "#F8F8F2", "#75715E", "#F92672", "#A6E22E", "#F4BF75", "#66D9EF", "#AE81FF", "#A1EFE4", "#F9F8F5"],
    ),
];

fn from_def(d: &Def) -> Theme {
    Theme {
        name: d.0.to_string(),
        bg: d.1.to_string(),
        fg: d.2.to_string(),
        cursor: d.3.to_string(),
        selection: d.4.to_string(),
        ansi: d.5.iter().map(|s| s.to_string()).collect(),
    }
}

pub fn builtin_themes() -> Vec<Theme> {
    DEFS.iter().map(from_def).collect()
}

pub fn default_custom() -> Theme {
    let mut t = from_def(&DEFS[0]);
    t.name = CUSTOM_THEME.to_string();
    t
}

/// Wyszukuje motyw po nazwie; "Własny" pochodzi z ustawień użytkownika.
pub fn find_theme(name: &str, custom: &Theme) -> Theme {
    if name == CUSTOM_THEME {
        return custom.clone();
    }
    DEFS.iter().find(|d| d.0 == name).map(from_def).unwrap_or_else(|| from_def(&DEFS[0]))
}

fn xterm_level(v: u8) -> u8 {
    if v == 0 { 0 } else { 55 + v * 40 }
}

/// Kolor CSS dla indeksu palety (0-15 z motywu przez zmienne CSS).
pub fn idx_css(i: u8) -> String {
    match i {
        0..=15 => format!("var(--c{i})"),
        16..=231 => {
            let n = i - 16;
            format!("rgb({},{},{})", xterm_level(n / 36), xterm_level((n / 6) % 6), xterm_level(n % 6))
        }
        _ => {
            let g = 8 + (i - 232) * 10;
            format!("rgb({g},{g},{g})")
        }
    }
}

pub fn color_css(c: Color) -> Option<String> {
    match c {
        Color::Default => None,
        Color::Idx(i) => Some(idx_css(i)),
        Color::Rgb(r, g, b) => Some(format!("rgb({r},{g},{b})")),
    }
}

/// Zmienne CSS motywu (ustawiane na elemencie głównym aplikacji).
pub fn theme_vars(t: &Theme) -> String {
    let mut s = format!("--bg:{};--fg:{};--cursor:{};--sel:{};", t.bg, t.fg, t.cursor, t.selection);
    for (i, c) in t.ansi.iter().enumerate().take(16) {
        s.push_str(&format!("--c{i}:{c};"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_are_complete() {
        for t in builtin_themes() {
            assert_eq!(t.ansi.len(), 16, "{}", t.name);
            assert!(t.bg.starts_with('#') && t.fg.starts_with('#'));
        }
        assert_eq!(find_theme("nie ma", &default_custom()).name, "Campbell");
        assert_eq!(find_theme(CUSTOM_THEME, &default_custom()).name, CUSTOM_THEME);
    }

    #[test]
    fn palette() {
        assert_eq!(idx_css(3), "var(--c3)");
        assert_eq!(idx_css(16), "rgb(0,0,0)");
        assert_eq!(idx_css(231), "rgb(255,255,255)");
        assert_eq!(idx_css(232), "rgb(8,8,8)");
    }
}
