//! Tłumaczenia interfejsu. Kluczem jest tekst polski (język źródłowy);
//! kolejność kolumn: angielski, niemiecki, francuski, hiszpański.

pub const LANGS: &[(&str, &str)] = &[("pl", "Polski"), ("en", "English"), ("de", "Deutsch"), ("fr", "Français"), ("es", "Español")];

/// Zamienia ustawienie ("auto" lub kod) i język przeglądarki na obsługiwany kod.
pub fn resolve(setting: &str, navigator: &str) -> &'static str {
    let pick = |code: &str| -> Option<&'static str> {
        let c = code.to_ascii_lowercase();
        LANGS.iter().find(|(l, _)| c == *l || c.starts_with(&format!("{l}-")) || c.starts_with(&format!("{l}_"))).map(|(l, _)| *l)
    };
    if setting != "auto" {
        if let Some(l) = pick(setting) {
            return l;
        }
    }
    pick(navigator).unwrap_or("en")
}

type Row = (&'static str, [&'static str; 4]);

const TABLE: &[Row] = &[
    ("Zamknij kartę", ["Close tab", "Tab schließen", "Fermer l'onglet", "Cerrar pestaña"]),
    ("Nowa karta (Ctrl+Shift+T)", ["New tab (Ctrl+Shift+T)", "Neuer Tab (Ctrl+Shift+T)", "Nouvel onglet (Ctrl+Shift+T)", "Nueva pestaña (Ctrl+Shift+T)"]),
    ("Menu", ["Menu", "Menü", "Menu", "Menú"]),
    ("Podziel w prawo (Alt+Shift+=)", ["Split right (Alt+Shift+=)", "Nach rechts teilen (Alt+Shift+=)", "Diviser à droite (Alt+Shift+=)", "Dividir a la derecha (Alt+Shift+=)"]),
    ("Podziel w dół (Alt+Shift+-)", ["Split down (Alt+Shift+-)", "Nach unten teilen (Alt+Shift+-)", "Diviser vers le bas (Alt+Shift+-)", "Dividir hacia abajo (Alt+Shift+-)"]),
    ("Ustawienia (Ctrl+,)", ["Settings (Ctrl+,)", "Einstellungen (Ctrl+,)", "Paramètres (Ctrl+,)", "Configuración (Ctrl+,)"]),
    ("Podziel w prawo", ["Split right", "Nach rechts teilen", "Diviser à droite", "Dividir a la derecha"]),
    ("Podziel w dół", ["Split down", "Nach unten teilen", "Diviser vers le bas", "Dividir hacia abajo"]),
    ("Zamknij panel", ["Close pane", "Bereich schließen", "Fermer le volet", "Cerrar panel"]),
    ("Sesje", ["Sessions", "Sitzungen", "Sessions", "Sesiones"]),
    ("Ustawienia", ["Settings", "Einstellungen", "Paramètres", "Configuración"]),
    ("Wygląd", ["Appearance", "Darstellung", "Apparence", "Apariencia"]),
    ("Kolory", ["Colors", "Farben", "Couleurs", "Colores"]),
    ("Profile", ["Profiles", "Profile", "Profils", "Perfiles"]),
    ("Uruchamianie", ["Startup", "Start", "Démarrage", "Inicio"]),
    ("Skróty", ["Shortcuts", "Tastenkombinationen", "Raccourcis", "Atajos"]),
    ("← Zamknij", ["← Close", "← Schließen", "← Fermer", "← Cerrar"]),
    ("Język", ["Language", "Sprache", "Langue", "Idioma"]),
    ("Automatycznie (język systemu)", ["Automatic (system language)", "Automatisch (Systemsprache)", "Automatique (langue du système)", "Automático (idioma del sistema)"]),
    ("Czcionka", ["Font", "Schriftart", "Police", "Fuente"]),
    ("Rozmiar czcionki (px)", ["Font size (px)", "Schriftgröße (px)", "Taille de police (px)", "Tamaño de fuente (px)"]),
    ("Wysokość linii", ["Line height", "Zeilenhöhe", "Hauteur de ligne", "Altura de línea"]),
    ("Kształt kursora", ["Cursor shape", "Cursorform", "Forme du curseur", "Forma del cursor"]),
    ("Pionowa kreska", ["Vertical bar", "Vertikaler Strich", "Barre verticale", "Barra vertical"]),
    ("Blok", ["Block", "Block", "Bloc", "Bloque"]),
    ("Podkreślenie", ["Underscore", "Unterstrich", "Soulignement", "Subrayado"]),
    ("Miganie kursora", ["Cursor blinking", "Cursor blinkt", "Clignotement du curseur", "Parpadeo del cursor"]),
    ("Margines wewnętrzny (px)", ["Padding (px)", "Innenabstand (px)", "Marge intérieure (px)", "Relleno (px)"]),
    ("Historia (linie)", ["Scrollback (lines)", "Verlauf (Zeilen)", "Historique (lignes)", "Historial (líneas)"]),
    ("Kopiuj po zaznaczeniu", ["Copy on select", "Beim Markieren kopieren", "Copier à la sélection", "Copiar al seleccionar"]),
    ("Domyślny profil", ["Default profile", "Standardprofil", "Profil par défaut", "Perfil predeterminado"]),
    (
        "Przywracaj ostatnią sesję przy starcie",
        ["Restore the last session on startup", "Letzte Sitzung beim Start wiederherstellen", "Restaurer la dernière session au démarrage", "Restaurar la última sesión al iniciar"],
    ),
    (
        "Przywracane są karty, podział na panele i profile; procesy uruchamiają się od nowa.",
        [
            "Tabs, pane layout and profiles are restored; processes start anew.",
            "Tabs, Aufteilung und Profile werden wiederhergestellt; Prozesse starten neu.",
            "Les onglets, la disposition et les profils sont restaurés ; les processus redémarrent.",
            "Se restauran las pestañas, los paneles y los perfiles; los procesos se inician de nuevo.",
        ],
    ),
    ("Edytor motywu „Własny”", ["Custom theme editor", "Editor für eigenes Farbschema", "Éditeur du thème personnalisé", "Editor del tema personalizado"]),
    ("Własny", ["Custom", "Benutzerdefiniert", "Personnalisé", "Personalizado"]),
    ("Zacznij od motywu:", ["Start from theme:", "Ausgehend vom Schema:", "Partir du thème :", "Empezar desde el tema:"]),
    ("Tło", ["Background", "Hintergrund", "Arrière-plan", "Fondo"]),
    ("Tekst", ["Foreground", "Text", "Texte", "Texto"]),
    ("Kursor", ["Cursor", "Cursor", "Curseur", "Cursor"]),
    ("Zaznaczenie", ["Selection", "Auswahl", "Sélection", "Selección"]),
    ("Czarny", ["Black", "Schwarz", "Noir", "Negro"]),
    ("Czerwony", ["Red", "Rot", "Rouge", "Rojo"]),
    ("Zielony", ["Green", "Grün", "Vert", "Verde"]),
    ("Żółty", ["Yellow", "Gelb", "Jaune", "Amarillo"]),
    ("Niebieski", ["Blue", "Blau", "Bleu", "Azul"]),
    ("Fioletowy", ["Purple", "Lila", "Violet", "Púrpura"]),
    ("Cyjan", ["Cyan", "Cyan", "Cyan", "Cian"]),
    ("Biały", ["White", "Weiß", "Blanc", "Blanco"]),
    ("Jasny czarny", ["Bright black", "Helles Schwarz", "Noir clair", "Negro brillante"]),
    ("Jasny czerwony", ["Bright red", "Helles Rot", "Rouge clair", "Rojo brillante"]),
    ("Jasny zielony", ["Bright green", "Helles Grün", "Vert clair", "Verde brillante"]),
    ("Jasny żółty", ["Bright yellow", "Helles Gelb", "Jaune clair", "Amarillo brillante"]),
    ("Jasny niebieski", ["Bright blue", "Helles Blau", "Bleu clair", "Azul brillante"]),
    ("Jasny fioletowy", ["Bright purple", "Helles Lila", "Violet clair", "Púrpura brillante"]),
    ("Jasny cyjan", ["Bright cyan", "Helles Cyan", "Cyan clair", "Cian brillante"]),
    ("Jasny biały", ["Bright white", "Helles Weiß", "Blanc clair", "Blanco brillante"]),
    ("Domyślny", ["Default", "Standard", "Par défaut", "Predeterminado"]),
    ("Ustaw jako domyślny", ["Set as default", "Als Standard festlegen", "Définir par défaut", "Establecer como predeterminado"]),
    ("Usuń", ["Delete", "Löschen", "Supprimer", "Eliminar"]),
    ("Dodaj własny profil", ["Add a custom profile", "Eigenes Profil hinzufügen", "Ajouter un profil personnalisé", "Añadir un perfil personalizado"]),
    ("Nazwa, np. Ubuntu", ["Name, e.g. Ubuntu", "Name, z. B. Ubuntu", "Nom, p. ex. Ubuntu", "Nombre, p. ej. Ubuntu"]),
    (
        "Polecenie, np. wsl.exe -d Ubuntu",
        ["Command, e.g. wsl.exe -d Ubuntu", "Befehl, z. B. wsl.exe -d Ubuntu", "Commande, p. ex. wsl.exe -d Ubuntu", "Comando, p. ej. wsl.exe -d Ubuntu"],
    ),
    ("Dodaj", ["Add", "Hinzufügen", "Ajouter", "Añadir"]),
    (
        "Zapisz bieżący układ kart i paneli pod nazwą i wczytaj go później (menu ⌄ lub poniżej).",
        [
            "Save the current layout of tabs and panes under a name and load it later (⌄ menu or below).",
            "Aktuelle Anordnung von Tabs und Bereichen unter einem Namen speichern und später laden (Menü ⌄ oder unten).",
            "Enregistrez la disposition actuelle des onglets et volets sous un nom et rechargez-la plus tard (menu ⌄ ou ci-dessous).",
            "Guarda la disposición actual de pestañas y paneles con un nombre y cárgala más tarde (menú ⌄ o abajo).",
        ],
    ),
    ("Nazwa sesji", ["Session name", "Sitzungsname", "Nom de la session", "Nombre de la sesión"]),
    ("Zapisz bieżącą sesję", ["Save current session", "Aktuelle Sitzung speichern", "Enregistrer la session actuelle", "Guardar la sesión actual"]),
    ("Brak zapisanych sesji.", ["No saved sessions.", "Keine gespeicherten Sitzungen.", "Aucune session enregistrée.", "No hay sesiones guardadas."]),
    ("Wczytaj", ["Load", "Laden", "Charger", "Cargar"]),
    ("kart:", ["Tabs:", "Tabs:", "Onglets :", "Pestañas:"]),
    (
        "Nowa karta (profil domyślny)",
        ["New tab (default profile)", "Neuer Tab (Standardprofil)", "Nouvel onglet (profil par défaut)", "Nueva pestaña (perfil predeterminado)"],
    ),
    ("Nowa karta z profilem N", ["New tab with profile N", "Neuer Tab mit Profil N", "Nouvel onglet avec le profil N", "Nueva pestaña con el perfil N"]),
    ("Przełącz kartę", ["Switch tab", "Tab wechseln", "Changer d'onglet", "Cambiar de pestaña"]),
    ("Karta nr N", ["Tab number N", "Tab Nr. N", "Onglet n° N", "Pestaña n.º N"]),
    ("Podziel panel w prawo", ["Split pane right", "Bereich nach rechts teilen", "Diviser le volet à droite", "Dividir el panel a la derecha"]),
    ("Podziel panel w dół", ["Split pane down", "Bereich nach unten teilen", "Diviser le volet vers le bas", "Dividir el panel hacia abajo"]),
    (
        "Podziel w dłuższym kierunku",
        ["Split along the longer side", "In längerer Richtung teilen", "Diviser dans le sens le plus long", "Dividir por el lado más largo"],
    ),
    ("Przełącz panel", ["Switch pane", "Bereich wechseln", "Changer de volet", "Cambiar de panel"]),
    ("Alt+strzałki", ["Alt+arrows", "Alt+Pfeiltasten", "Alt+flèches", "Alt+flechas"]),
    ("Kopiuj", ["Copy", "Kopieren", "Copier", "Copiar"]),
    (
        "Ctrl+Shift+C (lub Ctrl+C przy zaznaczeniu)",
        ["Ctrl+Shift+C (or Ctrl+C with a selection)", "Ctrl+Shift+C (oder Ctrl+C bei Auswahl)", "Ctrl+Shift+C (ou Ctrl+C avec une sélection)", "Ctrl+Shift+C (o Ctrl+C con una selección)"],
    ),
    ("Wklej", ["Paste", "Einfügen", "Coller", "Pegar"]),
    ("Przewiń o stronę", ["Scroll by a page", "Seitenweise scrollen", "Défiler d'une page", "Desplazar una página"]),
    (
        "Powiększ / pomniejsz / reset czcionki",
        ["Zoom in / out / reset font", "Schrift vergrößern / verkleinern / zurücksetzen", "Agrandir / réduire / réinitialiser la police", "Aumentar / reducir / restablecer la fuente"],
    ),
    ("Przerwij polecenie", ["Interrupt command", "Befehl abbrechen", "Interrompre la commande", "Interrumpir el comando"]),
    ("Skróty klawiszowe", ["Keyboard shortcuts", "Tastenkombinationen", "Raccourcis clavier", "Atajos de teclado"]),
    ("Wbudowana powłoka", ["Built-in shell", "Integrierte Shell", "Shell intégré", "Shell integrado"]),
    ("Wiersz polecenia", ["Command Prompt", "Eingabeaufforderung", "Invite de commandes", "Símbolo del sistema"]),
    ("Nie można uruchomić", ["Cannot start", "Kann nicht gestartet werden", "Impossible de démarrer", "No se puede iniciar"]),
];

/// Tłumaczy klucz (tekst polski) na wybrany język; brak wpisu = tekst polski.
pub fn t(lang: &str, key: &str) -> String {
    let idx = match lang {
        "pl" => return key.to_string(),
        "en" => 0,
        "de" => 1,
        "fr" => 2,
        "es" => 3,
        _ => 0,
    };
    TABLE.iter().find(|(k, _)| *k == key).map(|(_, v)| v[idx].to_string()).unwrap_or_else(|| key.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_languages() {
        assert_eq!(resolve("auto", "pl-PL"), "pl");
        assert_eq!(resolve("auto", "de-AT"), "de");
        assert_eq!(resolve("auto", "fr"), "fr");
        assert_eq!(resolve("auto", "es_MX"), "es");
        assert_eq!(resolve("auto", "ja-JP"), "en");
        assert_eq!(resolve("en", "pl-PL"), "en");
        assert_eq!(resolve("zz", "pl"), "pl");
    }

    #[test]
    fn translates() {
        assert_eq!(t("en", "Kopiuj"), "Copy");
        assert_eq!(t("de", "Kopiuj"), "Kopieren");
        assert_eq!(t("pl", "Kopiuj"), "Kopiuj");
        assert_eq!(t("fr", "brak takiego klucza"), "brak takiego klucza");
    }

    #[test]
    fn no_empty_or_duplicate_keys() {
        for (i, (k, v)) in TABLE.iter().enumerate() {
            assert!(v.iter().all(|s| !s.is_empty()), "{k}");
            assert!(TABLE.iter().skip(i + 1).all(|(k2, _)| k2 != k), "duplicate {k}");
        }
    }
}
