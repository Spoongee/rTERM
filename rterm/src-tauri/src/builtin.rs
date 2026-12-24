//! Wbudowana powłoka rterm (tryb "builtin").
//!
//! Moduł nie zależy od Tauri: całość komunikacji z UI idzie przez `Sink`
//! (callback przyjmujący tekst do wyświetlenia), dzięki czemu można go testować
//! samodzielnie. Polecenia wykonują się w osobnym wątku roboczym, więc UI nigdy
//! nie jest blokowane, a wyjście programów jest strumieniowane na bieżąco.
//!
//! Obsługiwane: cudzysłowy '..' i "..", `backtick` jako escape, zmienne
//! ($env:X, $x, ${x}, %X%, $?, $PWD, $HOME), podstawienie $(...), `~`,
//! globbing (*, ?), potoki `|`, `&&`, `||`, `;`, przekierowania
//! `>`, `>>`, `<`, `2>`, `2>&1`, `1>&2`, operator `&`, historia, uzupełnianie
//! Tab, Ctrl+C (przerwanie), Ctrl+D (EOF dla programu) oraz zestaw poleceń
//! wbudowanych z aliasami w stylu PowerShell / cmd / uniksowymi.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

/// Callback, do którego trafia cały tekst przeznaczony dla terminala.
pub type Sink = Arc<dyn Fn(String) + Send + Sync>;
/// Callback wywoływany, gdy użytkownik wpisze `exit`.
pub type ExitCb = Arc<dyn Fn() + Send + Sync>;

// ---------------------------------------------------------------------------
// Języki komunikatów (polski / angielski)
// ---------------------------------------------------------------------------

use std::sync::atomic::AtomicU8;
use std::sync::OnceLock;

/// 0 = nieustawiony (wykryj), 1 = polski, 2 = angielski.
static LANG: AtomicU8 = AtomicU8::new(0);

/// Ustawia język komunikatów: "pl" = polski, każdy inny = angielski.
pub fn set_lang(code: &str) {
    let v = if code.to_ascii_lowercase().starts_with("pl") { 1 } else { 2 };
    LANG.store(v, Ordering::SeqCst);
}

#[cfg(windows)]
fn system_locale() -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(buf: *mut u16, len: i32) -> i32;
    }
    let mut buf = [0u16; 85];
    // SAFETY: bufor ma 85 elementów, zgodnie z LOCALE_NAME_MAX_LENGTH.
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if n > 1 { String::from_utf16_lossy(&buf[..(n as usize - 1)]) } else { String::new() }
}

#[cfg(not(windows))]
fn system_locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())).unwrap_or_default()
}

fn is_polish() -> bool {
    match LANG.load(Ordering::SeqCst) {
        1 => true,
        2 => false,
        _ => {
            static DETECTED: OnceLock<bool> = OnceLock::new();
            *DETECTED.get_or_init(|| {
                let l = std::env::var("RTERM_LANG").unwrap_or_else(|_| system_locale());
                l.to_ascii_lowercase().starts_with("pl")
            })
        }
    }
}

/// Szablony komunikatów: (polski, angielski). `{nazwa}` i `{}` to miejsca na
/// wartości; w angielskim wzorze odwołują się do tych samych wartości.
const MESSAGES: &[(&str, &str)] = &[
    ("Brak zamykającego apostrofu (')", "Missing closing apostrophe (')"),
    ("Brak zamykającego cudzysłowu (\")", "Missing closing quote (\")"),
    ("Brak nazwy pliku po operatorze przekierowania", "Missing file name after redirection operator"),
    ("Brak nazwy pliku po operatorze '<'", "Missing file name after '<' operator"),
    ("Brak polecenia przed '|'", "Missing command before '|'"),
    ("Brak polecenia przed operatorem", "Missing command before operator"),
    ("Brak polecenia po operatorze", "Missing command after operator"),
    ("{name}: parametr '{a}' wymaga wartości", "{name}: parameter '{a}' requires a value"),
    ("{name}: nieznany parametr '{a}'", "{name}: unknown parameter '{a}'"),
    ("{name}: niejednoznaczny parametr '{a}'", "{name}: ambiguous parameter '{a}'"),
    ("{name}: nie znaleziono powershell/pwsh do uruchomienia skryptu .ps1", "{name}: powershell/pwsh not found to run the .ps1 script"),
    (
        "{name}: Termin '{name}' nie jest rozpoznawany jako nazwa polecenia, funkcji, pliku skryptu lub programu wykonywalnego.",
        "{name}: The term '{name}' is not recognized as the name of a cmdlet, function, script file, or executable program.",
    ),
    ("błąd uruchamiania '{name}': {e}", "failed to start '{name}': {e}"),
    ("błąd oczekiwania na '{name}': {e}", "error while waiting for '{name}': {e}"),
    ("cd: brak poprzedniego katalogu", "cd: no previous directory"),
    ("cd: zbyt wiele argumentów (ujmij ścieżkę w cudzysłów)", "cd: too many arguments (quote the path)"),
    ("cd: '{}' nie jest katalogiem", "cd: '{}' is not a directory"),
    ("cd: nie znaleziono katalogu: {}", "cd: directory not found: {}"),
    ("{name}: nie można uzyskać dostępu do '{t}': {e}", "{name}: cannot access '{t}': {e}"),
    ("{name}: nie można odczytać '{}': {e}", "{name}: cannot read '{}': {e}"),
    ("{name}: brak danych wejściowych (podaj plik lub użyj potoku)", "{name}: no input data (give a file or use a pipe)"),
    ("{name}: nieprawidłowa liczba wierszy: '{s}'", "{name}: invalid number of lines: '{s}'"),
    ("{name}: brak operandu", "{name}: missing operand"),
    ("{name}: '{t}' już istnieje", "{name}: '{t}' already exists"),
    ("{name}: nie można utworzyć '{t}': {e}", "{name}: cannot create '{t}': {e}"),
    ("{name}: brak parametru -Path", "{name}: missing -Path parameter"),
    ("{name}: nieobsługiwany typ elementu '{kind}' (użyj File lub Directory)", "{name}: unsupported item type '{kind}' (use File or Directory)"),
    ("{name}: element '{target}' już istnieje", "{name}: item '{target}' already exists"),
    ("{name}: nie można usunąć '{t}': {e}", "{name}: cannot remove '{t}': {e}"),
    ("{name}: odmowa usunięcia katalogu głównego '{t}'", "{name}: refusing to remove root directory '{t}'"),
    (
        "{name}: nie można usunąć bieżącego katalogu ani jego przodka: '{t}'",
        "{name}: cannot remove the current directory or one of its ancestors: '{t}'",
    ),
    (" (dla niepustego katalogu użyj -r)", " (use -r for a non-empty directory)"),
    ("{name}: brak miejsca docelowego (użyj: {name} źródło cel)", "{name}: missing destination (use: {name} source destination)"),
    ("{name}: brak źródła", "{name}: missing source"),
    ("{name}: cel '{dest}' musi być istniejącym katalogiem", "{name}: destination '{dest}' must be an existing directory"),
    ("{name}: nie można odczytać '{s}': {e}", "{name}: cannot read '{s}': {e}"),
    ("{name}: nieprawidłowa ścieżka '{s}'", "{name}: invalid path '{s}'"),
    ("{name}: '{s}' jest katalogiem (użyj -r)", "{name}: '{s}' is a directory (use -r)"),
    ("{name}: nie można skopiować katalogu '{s}' do jego wnętrza", "{name}: cannot copy directory '{s}' into itself"),
    ("{name}: nie można skopiować '{s}': {e}", "{name}: cannot copy '{s}': {e}"),
    ("{name}: nie znaleziono '{s}'", "{name}: '{s}' not found"),
    ("{name}: nie można przenieść katalogu '{s}' do jego wnętrza", "{name}: cannot move directory '{s}' into itself"),
    ("{name}: nie można przenieść '{s}': {first}", "{name}: cannot move '{s}': {first}"),
    ("{n}: polecenie wbudowane", "{n}: builtin command"),
    ("set: nieprawidłowa nazwa zmiennej", "set: invalid variable name"),
    ("export: nieprawidłowa nazwa zmiennej", "export: invalid variable name"),
    (
        "{name}: nieprawidłowy format daty '{fmt}' (składnia strftime, np. %Y-%m-%d)",
        "{name}: invalid date format '{fmt}' (strftime syntax, e.g. %Y-%m-%d)",
    ),
    ("{name}: nieprawidłowy czas: '{s}'", "{name}: invalid time: '{s}'"),
    ("{name}: podaj czas (np. {name} 2)", "{name}: specify a time (e.g. {name} 2)"),
    ("{name}: brak wzorca", "{name}: missing pattern"),
    ("{name}: nieprawidłowe wyrażenie regularne: {e}", "{name}: invalid regular expression: {e}"),
    ("{name}: {f}: jest katalogiem (użyj -r)", "{name}: {f}: is a directory (use -r)"),
    ("{name}: {f}: jest katalogiem", "{name}: {f}: is a directory"),
    ("{name}: brak danych wejściowych (użyj potoku)", "{name}: no input data (use a pipe)"),
    ("{name}: nie można znaleźć procesu '{x}'", "{name}: cannot find a process '{x}'"),
    ("{name}: nie można pobrać listy procesów: {e}", "{name}: cannot list processes: {e}"),
    ("{name}: nie można zatrzymać procesu '{x}' ({pid}): {e}", "{name}: cannot stop process '{x}' ({pid}): {e}"),
    ("{name}: odmowa zatrzymania procesu rterm ({pid})", "{name}: refusing to stop the rterm process itself ({pid})"),
    ("{name}: brak parametru -Uri", "{name}: missing -Uri parameter"),
    ("{name}: błąd HTTP {code} {text}", "{name}: HTTP error {code} {text}"),
    ("{name}: błąd połączenia: {e}", "{name}: connection error: {e}"),
    ("{name}: nieprawidłowy nagłówek '{h}' (użyj 'Nazwa: wartość')", "{name}: invalid header '{h}' (use 'Name: value')"),
    ("{name}: nie można zapisać '{f}': {e}", "{name}: cannot write '{f}': {e}"),
    ("{name}: nie można zinterpretować '{s}' jako liczby", "{name}: cannot parse '{s}' as a number"),
    ("{name}: nieprawidłowy parametr -PathType '{s}' (Any, Container lub Leaf)", "{name}: invalid -PathType '{s}' (Any, Container or Leaf)"),
];

enum Ph {
    Named(String),
    Pos(usize),
}

fn parse_template(t: &str) -> (Vec<String>, Vec<Ph>) {
    let mut lits = vec![String::new()];
    let mut phs: Vec<Ph> = Vec::new();
    let mut pos = 0usize;
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' {
            let mut name = String::new();
            for d in chars.by_ref() {
                if d == '}' {
                    break;
                }
                name.push(d);
            }
            if name.is_empty() {
                phs.push(Ph::Pos(pos));
                pos += 1;
            } else {
                phs.push(Ph::Named(name));
            }
            lits.push(String::new());
        } else if let Some(last) = lits.last_mut() {
            last.push(c);
        }
    }
    (lits, phs)
}

struct Compiled {
    re: regex::Regex,
    pl_phs: Vec<Ph>,
    en_lits: Vec<String>,
    en_phs: Vec<Ph>,
}

fn compiled() -> &'static Vec<Compiled> {
    static C: OnceLock<Vec<Compiled>> = OnceLock::new();
    C.get_or_init(|| {
        MESSAGES
            .iter()
            .filter_map(|(pl, en)| {
                let (pl_lits, pl_phs) = parse_template(pl);
                let (en_lits, en_phs) = parse_template(en);
                let mut pat = String::from("(?s)^");
                for (i, l) in pl_lits.iter().enumerate() {
                    pat.push_str(&regex::escape(l));
                    if i < pl_phs.len() {
                        pat.push_str("(.*?)");
                    }
                }
                pat.push('$');
                regex::Regex::new(&pat).ok().map(|re| Compiled { re, pl_phs, en_lits, en_phs })
            })
            .collect()
    })
}

/// Tłumaczy komunikat (zapisany po polsku) na język sesji.
pub fn tr(msg: &str) -> String {
    if is_polish() {
        return msg.to_string();
    }
    for c in compiled() {
        let Some(caps) = c.re.captures(msg) else { continue };
        let value_of = |ph: &Ph| -> String {
            let idx = c.pl_phs.iter().position(|p| match (p, ph) {
                (Ph::Named(a), Ph::Named(b)) => a == b,
                (Ph::Pos(a), Ph::Pos(b)) => a == b,
                _ => false,
            });
            idx.and_then(|i| caps.get(i + 1)).map(|m| m.as_str().to_string()).unwrap_or_default()
        };
        let mut out = String::new();
        for (i, l) in c.en_lits.iter().enumerate() {
            out.push_str(l);
            if let Some(ph) = c.en_phs.get(i) {
                out.push_str(&value_of(ph));
            }
        }
        return out;
    }
    msg.to_string()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Ścieżki
// ---------------------------------------------------------------------------

/// Usuwa prefiks `\\?\` zwracany przez `canonicalize` na Windows.
pub fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy().into_owned();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return PathBuf::from(rest.to_string());
    }
    p
}

fn canon_dir(p: &Path) -> std::io::Result<PathBuf> {
    fs::canonicalize(p).map(strip_verbatim)
}

fn resolve_in(cwd: &Path, s: &str, home: &Path) -> PathBuf {
    let p = if s == "~" {
        home.to_path_buf()
    } else if let Some(r) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        home.join(r)
    } else {
        PathBuf::from(s)
    };
    if p.is_absolute() { p } else { cwd.join(p) }
}

fn names_eq(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

fn starts_with_names(name: &str, prefix: &str) -> bool {
    if cfg!(windows) {
        name.to_lowercase().starts_with(&prefix.to_lowercase())
    } else {
        name.starts_with(prefix)
    }
}

// ---------------------------------------------------------------------------
// Dekodowanie wyjścia programów (UTF-8, a przy błędach strona kodowa OEM)
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn legacy_to_string(bytes: &[u8]) -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            flags: u32,
            src: *const u8,
            src_len: i32,
            dst: *mut u16,
            dst_len: i32,
        ) -> i32;
    }
    const CP_OEMCP: u32 = 1;
    if bytes.is_empty() {
        return String::new();
    }
    // SAFETY: wskaźniki i długości pochodzą z poprawnych wycinków/wektorów.
    unsafe {
        let n = MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, std::ptr::null_mut(), 0);
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buf = vec![0u16; n as usize];
        let m = MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, buf.as_mut_ptr(), n);
        if m <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        String::from_utf16_lossy(&buf[..m as usize])
    }
}

#[cfg(not(windows))]
fn legacy_to_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Dekoder strumieniowy: poprawnie skleja wielobajtowe znaki UTF-8 rozcięte
/// na granicy porcji danych, a bajty spoza UTF-8 zamienia wg strony OEM.
#[derive(Default)]
struct Decoder {
    pending: Vec<u8>,
}

impl Decoder {
    fn feed(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let buf = std::mem::take(&mut self.pending);
        let mut out = String::new();
        let mut pos = 0;
        while pos < buf.len() {
            match std::str::from_utf8(&buf[pos..]) {
                Ok(s) => {
                    out.push_str(s);
                    pos = buf.len();
                }
                Err(e) => {
                    let good = e.valid_up_to();
                    out.push_str(std::str::from_utf8(&buf[pos..pos + good]).unwrap_or_default());
                    pos += good;
                    match e.error_len() {
                        None => {
                            self.pending = buf[pos..].to_vec();
                            return out;
                        }
                        Some(n) => {
                            out.push_str(&legacy_to_string(&buf[pos..pos + n]));
                            pos += n;
                        }
                    }
                }
            }
        }
        out
    }

    fn finish(&mut self) -> String {
        let p = std::mem::take(&mut self.pending);
        if p.is_empty() { String::new() } else { legacy_to_string(&p) }
    }
}

/// Dekoduje zawartość pliku tekstowego (obsługa BOM UTF-8 / UTF-16).
fn decode_file_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(bytes);
    let mut d = Decoder::default();
    let mut s = d.feed(b);
    s.push_str(&d.finish());
    s
}

// ---------------------------------------------------------------------------
// Strumienie wyjściowe
// ---------------------------------------------------------------------------

enum Kind {
    Term(Decoder),
    Buf(Vec<u8>),
    File(fs::File),
    Null,
}

struct OutStream {
    kind: Kind,
    sink: Sink,
}

type SharedOut = Arc<Mutex<OutStream>>;

impl OutStream {
    fn write(&mut self, b: &[u8]) {
        let OutStream { kind, sink } = self;
        match kind {
            Kind::Term(d) => {
                let s = d.feed(b);
                if !s.is_empty() {
                    sink(s.replace('\r', ""));
                }
            }
            Kind::Buf(v) => v.extend_from_slice(b),
            Kind::File(f) => {
                let _ = f.write_all(b);
            }
            Kind::Null => {}
        }
    }

    fn finish(&mut self) {
        let OutStream { kind, sink } = self;
        match kind {
            Kind::Term(d) => {
                let s = d.finish();
                if !s.is_empty() {
                    sink(s.replace('\r', ""));
                }
            }
            Kind::File(f) => {
                let _ = f.flush();
            }
            _ => {}
        }
    }
}

fn shared(kind: Kind, sink: &Sink) -> SharedOut {
    Arc::new(Mutex::new(OutStream { kind, sink: sink.clone() }))
}

fn take_buf(o: &SharedOut) -> Vec<u8> {
    match &mut lock(o).kind {
        Kind::Buf(v) => std::mem::take(v),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Seg {
    /// Tekst bez cudzysłowu: podlega rozwijaniu zmiennych, `~` i globbingowi.
    Bare(String),
    /// Tekst w cudzysłowie; bool = czy rozwijać zmienne ("..." tak, '...' nie).
    Quoted(String, bool),
}

#[derive(Debug, Clone, PartialEq)]
struct Word {
    segs: Vec<Seg>,
    quoted: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(Word),
    Pipe,
    And,
    Or,
    Semi,
    RedirOut { fd: u8, append: bool },
    RedirIn,
    Dup { from: u8, to: u8 },
}

#[derive(Default)]
struct WordBuilder {
    segs: Vec<Seg>,
    bare: String,
    quoted: bool,
}

impl WordBuilder {
    fn flush_bare(&mut self) {
        if !self.bare.is_empty() {
            self.segs.push(Seg::Bare(std::mem::take(&mut self.bare)));
        }
    }
    fn push_seg(&mut self, s: Seg) {
        self.flush_bare();
        self.segs.push(s);
        self.quoted = true;
    }
    fn is_empty(&self) -> bool {
        self.segs.is_empty() && self.bare.is_empty() && !self.quoted
    }
    fn take(&mut self) -> Option<Word> {
        if self.is_empty() {
            return None;
        }
        self.flush_bare();
        let w = Word { segs: std::mem::take(&mut self.segs), quoted: self.quoted };
        self.quoted = false;
        Some(w)
    }
}

fn find_matching_paren(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut q: Option<char> = None;
    let mut i = open;
    while i < chars.len() {
        let c = chars[i];
        if let Some(qq) = q {
            if c == qq {
                q = None;
            }
        } else {
            match c {
                '\'' | '"' => q = Some(c),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn escape_char(c: char) -> char {
    match c {
        'n' => '\n',
        't' => '\t',
        'r' => '\r',
        '0' => '\0',
        other => other,
    }
}

fn tokenize(line: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut toks: Vec<Tok> = Vec::new();
    let mut wb = WordBuilder::default();
    let mut i = 0;

    macro_rules! flush {
        () => {
            if let Some(w) = wb.take() {
                toks.push(Tok::Word(w));
            }
        };
    }

    while i < n {
        let c = chars[i];
        match c {
            c if c.is_whitespace() => {
                flush!();
                i += 1;
            }
            '#' if wb.is_empty() => break,
            '\'' => {
                i += 1;
                let mut s = String::new();
                loop {
                    if i >= n {
                        return Err("Brak zamykającego apostrofu (')".into());
                    }
                    if chars[i] == '\'' {
                        if i + 1 < n && chars[i + 1] == '\'' {
                            s.push('\'');
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    s.push(chars[i]);
                    i += 1;
                }
                wb.push_seg(Seg::Quoted(s, false));
            }
            '"' => {
                i += 1;
                let mut s = String::new();
                let mut parts: Vec<Seg> = Vec::new();
                loop {
                    if i >= n {
                        return Err("Brak zamykającego cudzysłowu (\")".into());
                    }
                    let ch = chars[i];
                    if ch == '"' {
                        if i + 1 < n && chars[i + 1] == '"' {
                            if !s.is_empty() {
                                parts.push(Seg::Quoted(std::mem::take(&mut s), true));
                            }
                            parts.push(Seg::Quoted("\"".into(), false));
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    if ch == '`' && i + 1 < n {
                        if !s.is_empty() {
                            parts.push(Seg::Quoted(std::mem::take(&mut s), true));
                        }
                        parts.push(Seg::Quoted(escape_char(chars[i + 1]).to_string(), false));
                        i += 2;
                        continue;
                    }
                    if ch == '$' && i + 1 < n && chars[i + 1] == '(' {
                        if let Some(end) = find_matching_paren(&chars, i + 1) {
                            s.extend(&chars[i..=end]);
                            i = end + 1;
                            continue;
                        }
                    }
                    s.push(ch);
                    i += 1;
                }
                if !s.is_empty() {
                    parts.push(Seg::Quoted(s, true));
                }
                if parts.is_empty() {
                    parts.push(Seg::Quoted(String::new(), true));
                }
                for p in parts {
                    wb.push_seg(p);
                }
            }
            '`' => {
                if i + 1 < n {
                    wb.push_seg(Seg::Quoted(escape_char(chars[i + 1]).to_string(), false));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            '$' if i + 1 < n && chars[i + 1] == '(' => {
                if let Some(end) = find_matching_paren(&chars, i + 1) {
                    wb.bare.extend(&chars[i..=end]);
                    i = end + 1;
                } else {
                    wb.bare.push(c);
                    i += 1;
                }
            }
            '|' => {
                flush!();
                if i + 1 < n && chars[i + 1] == '|' {
                    toks.push(Tok::Or);
                    i += 2;
                } else {
                    toks.push(Tok::Pipe);
                    i += 1;
                }
            }
            '&' => {
                if i + 1 < n && chars[i + 1] == '&' {
                    flush!();
                    toks.push(Tok::And);
                    i += 2;
                } else {
                    wb.bare.push('&');
                    i += 1;
                }
            }
            ';' => {
                flush!();
                toks.push(Tok::Semi);
                i += 1;
            }
            '>' => {
                let fd: u8 = if wb.segs.is_empty() && !wb.quoted && (wb.bare == "1" || wb.bare == "2") {
                    let f = if wb.bare == "2" { 2 } else { 1 };
                    wb.bare.clear();
                    f
                } else {
                    flush!();
                    1
                };
                i += 1;
                if i < n && chars[i] == '&' && i + 1 < n && (chars[i + 1] == '1' || chars[i + 1] == '2') {
                    let to = if chars[i + 1] == '2' { 2 } else { 1 };
                    toks.push(Tok::Dup { from: fd, to });
                    i += 2;
                } else if i < n && chars[i] == '>' {
                    toks.push(Tok::RedirOut { fd, append: true });
                    i += 1;
                } else {
                    toks.push(Tok::RedirOut { fd, append: false });
                }
            }
            '<' => {
                flush!();
                toks.push(Tok::RedirIn);
                i += 1;
            }
            _ => {
                wb.bare.push(c);
                i += 1;
            }
        }
    }
    flush!();
    Ok(toks)
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Cmd {
    words: Vec<Word>,
    redirs: Vec<Redir>,
}

impl Cmd {
    fn is_empty(&self) -> bool {
        self.words.is_empty() && self.redirs.is_empty()
    }
}

#[derive(Debug, Clone)]
enum Redir {
    Out { fd: u8, append: bool, target: Word },
    In(Word),
    Dup { from: u8, to: u8 },
}

type Pipeline = Vec<Cmd>;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Conn {
    Semi,
    And,
    Or,
}

fn parse(toks: Vec<Tok>) -> Result<Vec<(Conn, Pipeline)>, String> {
    let mut list: Vec<(Conn, Pipeline)> = Vec::new();
    let mut pipe: Pipeline = Vec::new();
    let mut cmd = Cmd::default();
    let mut conn = Conn::Semi;
    let mut need_cmd = false;
    let mut it = toks.into_iter();

    while let Some(t) = it.next() {
        match t {
            Tok::Word(w) => {
                cmd.words.push(w);
                need_cmd = false;
            }
            Tok::RedirOut { fd, append } => match it.next() {
                Some(Tok::Word(w)) => cmd.redirs.push(Redir::Out { fd, append, target: w }),
                _ => return Err("Brak nazwy pliku po operatorze przekierowania".into()),
            },
            Tok::RedirIn => match it.next() {
                Some(Tok::Word(w)) => cmd.redirs.push(Redir::In(w)),
                _ => return Err("Brak nazwy pliku po operatorze '<'".into()),
            },
            Tok::Dup { from, to } => cmd.redirs.push(Redir::Dup { from, to }),
            Tok::Pipe => {
                if cmd.is_empty() {
                    return Err("Brak polecenia przed '|'".into());
                }
                pipe.push(std::mem::take(&mut cmd));
                need_cmd = true;
            }
            op @ (Tok::And | Tok::Or | Tok::Semi) => {
                if cmd.is_empty() {
                    if op == Tok::Semi && pipe.is_empty() && !need_cmd {
                        continue;
                    }
                    return Err("Brak polecenia przed operatorem".into());
                }
                pipe.push(std::mem::take(&mut cmd));
                list.push((conn, std::mem::take(&mut pipe)));
                conn = match op {
                    Tok::And => Conn::And,
                    Tok::Or => Conn::Or,
                    _ => Conn::Semi,
                };
                need_cmd = conn != Conn::Semi;
            }
        }
    }
    if !cmd.is_empty() {
        pipe.push(cmd);
        list.push((conn, pipe));
    } else if need_cmd || !pipe.is_empty() {
        return Err("Brak polecenia po operatorze".into());
    }
    Ok(list)
}

// ---------------------------------------------------------------------------
// Stan powłoki
// ---------------------------------------------------------------------------

struct ShellState {
    cwd: PathBuf,
    prev_dir: Option<PathBuf>,
    env: Vec<(String, String)>,
    vars: HashMap<String, String>,
    history: Vec<String>,
    last_ok: bool,
    last_code: i32,
}

impl ShellState {
    fn new() -> Self {
        let env: Vec<(String, String)> = std::env::vars_os()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
            .filter(|(k, _)| !k.is_empty() && !k.starts_with('='))
            .collect();
        let mut st = ShellState {
            cwd: PathBuf::from("."),
            prev_dir: None,
            env,
            vars: HashMap::new(),
            history: Vec::new(),
            last_ok: true,
            last_code: 0,
        };
        let start = st
            .home_opt()
            .filter(|h| h.is_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        st.cwd = canon_dir(&start).unwrap_or(start);
        st
    }

    fn env_pos(&self, name: &str) -> Option<usize> {
        self.env.iter().position(|(k, _)| names_eq(k, name))
    }
    fn env_get(&self, name: &str) -> Option<String> {
        self.env_pos(name).map(|i| self.env[i].1.clone())
    }
    fn env_set(&mut self, name: &str, val: &str) {
        match self.env_pos(name) {
            Some(i) => self.env[i].1 = val.to_string(),
            None => self.env.push((name.to_string(), val.to_string())),
        }
    }
    fn env_remove(&mut self, name: &str) {
        if let Some(i) = self.env_pos(name) {
            self.env.remove(i);
        }
    }
    fn home_opt(&self) -> Option<PathBuf> {
        let (a, b) = if cfg!(windows) { ("USERPROFILE", "HOME") } else { ("HOME", "USERPROFILE") };
        self.env_get(a).or_else(|| self.env_get(b)).filter(|s| !s.is_empty()).map(PathBuf::from)
    }
    fn home(&self) -> PathBuf {
        self.home_opt().unwrap_or_else(|| self.cwd.clone())
    }
    fn get_var(&self, name: &str) -> Option<String> {
        let l = name.to_ascii_lowercase();
        if let Some(v) = self.vars.get(&l) {
            return Some(v.clone());
        }
        match l.as_str() {
            "pwd" => Some(self.cwd.display().to_string()),
            "home" => Some(self.home().display().to_string()),
            "lastexitcode" => Some(self.last_code.to_string()),
            "?" => Some(if self.last_ok { "True" } else { "False" }.to_string()),
            "true" => Some("True".into()),
            "false" => Some("False".into()),
            "null" => Some(String::new()),
            _ => None,
        }
    }
    fn prompt(&self) -> String {
        format!("PS {}> ", self.cwd.display())
    }
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn glob_match(pat: &[char], text: &[char], ci: bool) -> bool {
    let eq = |a: char, b: char| {
        if ci { a.to_lowercase().eq(b.to_lowercase()) } else { a == b }
    };
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while t < text.len() {
        if p < pat.len() && (pat[p] == '?' || (pat[p] != '*' && eq(pat[p], text[t]))) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = p;
            mark = t;
            p += 1;
        } else if star != usize::MAX {
            p = star + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

/// Rozwija wzorzec z `*` i `?` (po komponentach ścieżki).
fn glob_expand(cwd: &Path, home: &Path, pat: &str) -> Vec<String> {
    let sep = std::path::MAIN_SEPARATOR;
    let pat = if pat == "~" || pat.starts_with("~/") || pat.starts_with("~\\") {
        format!("{}{}", home.display(), &pat[1..])
    } else {
        pat.to_string()
    };
    let (mut real, mut disp, rest): (PathBuf, String, &str) = {
        let b = pat.as_bytes();
        if cfg!(windows) && b.len() >= 3 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
            (PathBuf::from(&pat[..3]), pat[..3].to_string(), &pat[3..])
        } else if pat.starts_with('/') || pat.starts_with('\\') {
            (PathBuf::from(std::path::MAIN_SEPARATOR.to_string()), pat[..1].to_string(), &pat[1..])
        } else {
            (cwd.to_path_buf(), String::new(), pat.as_str())
        }
    };
    let comps: Vec<&str> = rest.split(['/', '\\']).filter(|c| !c.is_empty()).collect();
    let mut cur: Vec<(PathBuf, String)> = vec![(std::mem::take(&mut real), std::mem::take(&mut disp))];
    for (idx, comp) in comps.iter().enumerate() {
        let last = idx + 1 == comps.len();
        let wild = comp.contains('*') || comp.contains('?');
        let mut next: Vec<(PathBuf, String)> = Vec::new();
        for (r, d) in &cur {
            let join_disp = |name: &str| -> String {
                if d.is_empty() || d.ends_with('/') || d.ends_with('\\') {
                    format!("{d}{name}")
                } else {
                    format!("{d}{sep}{name}")
                }
            };
            if wild {
                let pc: Vec<char> = comp.chars().collect();
                if let Ok(rd) = fs::read_dir(r) {
                    for e in rd.flatten() {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if name.starts_with('.') && !comp.starts_with('.') {
                            continue;
                        }
                        let nc: Vec<char> = name.chars().collect();
                        if glob_match(&pc, &nc, cfg!(windows)) {
                            if !last && !e.path().is_dir() {
                                continue;
                            }
                            next.push((r.join(&name), join_disp(&name)));
                        }
                    }
                }
            } else {
                let p = r.join(comp);
                if p.exists() {
                    next.push((p, join_disp(comp)));
                }
            }
            if next.len() > 10_000 {
                break;
            }
        }
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    let mut out: Vec<String> = cur.into_iter().map(|(_, d)| d).collect();
    out.sort_by_key(|s| s.to_lowercase());
    out.dedup();
    out
}

// ---------------------------------------------------------------------------
// Parser argumentów poleceń wbudowanych
// ---------------------------------------------------------------------------

struct Spec {
    /// Długie przełączniki logiczne: (nazwa małymi literami, id).
    flags: &'static [(&'static str, char)],
    /// Długie parametry z wartością.
    vals: &'static [(&'static str, char)],
    /// Krótkie przełączniki (rozróżniana wielkość liter): (litera, id).
    shorts: &'static [(char, char)],
    /// Krótkie parametry z wartością (np. `-n 5`).
    vshorts: &'static [(char, char)],
    /// Czy `-5` oznacza parametr liczbowy (head/tail/ls).
    numeric: bool,
}

#[derive(Default)]
struct Parsed {
    f: Vec<char>,
    v: Vec<(char, String)>,
    pos: Vec<String>,
    num: Option<String>,
}

impl Parsed {
    fn has(&self, c: char) -> bool {
        self.f.contains(&c)
    }
    fn val(&self, c: char) -> Option<&str> {
        self.v.iter().rev().find(|(k, _)| *k == c).map(|(_, v)| v.as_str())
    }
    fn vals(&self, c: char) -> Vec<String> {
        self.v.iter().filter(|(k, _)| *k == c).map(|(_, v)| v.clone()).collect()
    }
}

fn parse_args(args: &[String], spec: &Spec) -> Result<Parsed, String> {
    let mut p = Parsed::default();
    let mut i = 0;
    let mut only_pos = false;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if only_pos || !a.starts_with('-') || a == "-" {
            p.pos.push(a.clone());
            continue;
        }
        if a == "--" {
            only_pos = true;
            continue;
        }
        if a.len() > 1 && a[1..].chars().all(|c| c.is_ascii_digit()) {
            if spec.numeric {
                p.num = Some(a[1..].to_string());
            } else {
                p.pos.push(a.clone());
            }
            continue;
        }
        let is_long = a.starts_with("--");
        let b = a.trim_start_matches('-');
        let (body, inline_val): (String, Option<String>) = match b.split_once(['=', ':']) {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (b.to_string(), None),
        };
        let lname = body.to_ascii_lowercase();

        // pobranie wartości: z `-Name:wartość` albo z następnego argumentu
        macro_rules! take_value {
            () => {
                match inline_val.clone() {
                    Some(v) => v,
                    None => {
                        if i < args.len() {
                            i += 1;
                            args[i - 1].clone()
                        } else {
                            return Err(format!("parametr '{a}' wymaga wartości"));
                        }
                    }
                }
            };
        }

        if let Some(&(_, id)) = spec.vals.iter().find(|(n, _)| *n == lname) {
            let v = take_value!();
            p.v.push((id, v));
            continue;
        }
        if let Some(&(_, id)) = spec.flags.iter().find(|(n, _)| *n == lname) {
            p.f.push(id);
            continue;
        }
        if !is_long && body.chars().count() == 1 {
            let c = body.chars().next().unwrap_or(' ');
            if let Some(&(_, id)) = spec.shorts.iter().find(|(l, _)| *l == c) {
                p.f.push(id);
                continue;
            }
            if let Some(&(_, id)) = spec.vshorts.iter().find(|(l, _)| *l == c) {
                let v = take_value!();
                p.v.push((id, v));
                continue;
            }
        }
        if lname.len() >= 2 {
            let mut cands: Vec<(char, bool)> = Vec::new();
            for (n, id) in spec.flags {
                if n.starts_with(&lname) {
                    cands.push((*id, false));
                }
            }
            for (n, id) in spec.vals {
                if n.starts_with(&lname) {
                    cands.push((*id, true));
                }
            }
            cands.sort();
            cands.dedup();
            if cands.len() == 1 {
                let (id, wants_val) = cands[0];
                if wants_val {
                    let v = take_value!();
                    p.v.push((id, v));
                } else {
                    p.f.push(id);
                }
                continue;
            }
            if cands.len() > 1 {
                return Err(format!("niejednoznaczny parametr '{a}'"));
            }
        }
        if !is_long && inline_val.is_none() {
            let chars: Vec<char> = body.chars().collect();
            let mut k = 0;
            let mut ok = true;
            let mut tmp_f: Vec<char> = Vec::new();
            let mut tmp_v: Vec<(char, String)> = Vec::new();
            let mut consumed_next = false;
            while k < chars.len() {
                let c = chars[k];
                k += 1;
                if let Some(&(_, id)) = spec.shorts.iter().find(|(l, _)| *l == c) {
                    tmp_f.push(id);
                } else if let Some(&(_, id)) = spec.vshorts.iter().find(|(l, _)| *l == c) {
                    let rest: String = chars[k..].iter().collect();
                    if !rest.is_empty() {
                        tmp_v.push((id, rest));
                    } else if i < args.len() {
                        tmp_v.push((id, args[i].clone()));
                        consumed_next = true;
                    } else {
                        return Err(format!("parametr '{a}' wymaga wartości"));
                    }
                    k = chars.len();
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                if consumed_next {
                    i += 1;
                }
                p.f.extend(tmp_f);
                p.v.extend(tmp_v);
                continue;
            }
        }
        return Err(format!("nieznany parametr '{a}'"));
    }
    Ok(p)
}

/// Usuwa wspólne parametry PowerShell, które nie mają tu znaczenia.
fn strip_common(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let l = args[i].to_ascii_lowercase();
        if l == "-erroraction" || l == "-ea" {
            i += 2;
            continue;
        }
        if l.starts_with("-erroraction:") || l.starts_with("-ea:") || l == "-verbose" || l == "-debug" || l.starts_with("-confirm") {
            i += 1;
            continue;
        }
        out.push(args[i].clone());
        i += 1;
    }
    out
}

/// Windows: przełączniki w stylu cmd (`/s`, `/q`, `/a:d`) -> `-s`, `-q`, `-a`.
fn translate_cmd_switches(lname: &str, args: Vec<String>) -> Vec<String> {
    if !cfg!(windows) {
        return args;
    }
    if !matches!(lname, "dir" | "del" | "erase" | "rd" | "rmdir" | "copy" | "move" | "type" | "md" | "ren") {
        return args;
    }
    args.into_iter()
        .map(|a| {
            let b = a.as_bytes();
            if b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b':') {
                format!("-{}", b[1] as char)
            } else {
                a
            }
        })
        .collect()
}

fn canon_builtin(lname: &str) -> Option<&'static str> {
    Some(match lname {
        "exit" | "quit" => "exit",
        "cd" | "chdir" | "sl" | "set-location" => "cd",
        "pwd" | "gl" | "get-location" => "pwd",
        "clear" | "cls" | "clear-host" => "clear",
        "echo" | "write-output" | "write-host" => "echo",
        "ls" | "dir" | "gci" | "get-childitem" => "ls",
        "cat" | "type" | "gc" | "get-content" => "cat",
        "head" => "head",
        "tail" => "tail",
        "mkdir" | "md" => "mkdir",
        "new-item" | "ni" => "new-item",
        "touch" => "touch",
        "rm" | "del" | "erase" | "rmdir" | "rd" | "ri" | "remove-item" => "rm",
        "cp" | "copy" | "cpi" | "copy-item" => "cp",
        "mv" | "move" | "mi" | "move-item" | "ren" | "rni" | "rename-item" => "mv",
        "which" | "where" | "gcm" | "get-command" => "which",
        "env" | "printenv" => "env",
        "set" => "set",
        "export" => "export",
        "unset" => "unset",
        "history" | "h" | "ghy" | "get-history" => "history",
        "date" | "get-date" => "date",
        "sleep" | "start-sleep" => "sleep",
        "grep" | "sls" | "select-string" => "grep",
        "wc" => "wc",
        "sort" | "sort-object" => "sort",
        "uniq" => "uniq",
        "tee" | "tee-object" => "tee",
        "test-path" => "test-path",
        "join-path" => "join-path",
        "split-path" => "split-path",
        "get-process" | "gps" => "get-process",
        "stop-process" | "spps" => "stop-process",
        "ps" if cfg!(windows) => "get-process",
        "kill" if cfg!(windows) => "stop-process",
        "invoke-webrequest" | "iwr" | "invoke-restmethod" | "irm" => "web",
        "measure-object" | "measure" => "measure",
        "true" => "true",
        "false" => "false",
        "help" | "get-help" => "help",
        _ => return None,
    })
}

const BUILTIN_NAMES: &[&str] = &[
    "exit", "cd", "sl", "pwd", "clear", "cls", "echo", "ls", "dir", "gci", "cat", "type", "gc", "head", "tail", "mkdir",
    "md", "new-item", "ni", "touch", "rm", "del", "rmdir", "rd", "ri", "remove-item", "cp", "copy", "cpi", "copy-item",
    "mv", "move", "mi", "move-item", "ren", "rename-item", "which", "where", "gcm", "env", "printenv", "set", "export",
    "unset", "history", "date", "get-date", "sleep", "start-sleep", "grep", "sls", "select-string", "wc", "sort",
    "uniq", "tee", "true", "false", "help", "get-childitem", "get-content", "get-location", "set-location",
    "write-output", "write-host", "get-command", "get-history", "clear-host", "sort-object", "tee-object", "quit",
    "test-path", "join-path", "split-path", "get-process", "gps", "stop-process", "spps", "invoke-webrequest", "iwr",
    "invoke-restmethod", "irm", "measure-object", "measure",
];

// ---------------------------------------------------------------------------
// Wyszukiwanie programów
// ---------------------------------------------------------------------------

fn is_executable_file(p: &Path) -> bool {
    let Ok(md) = fs::metadata(p) else { return false };
    if !md.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        md.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_executable(name: &str, cwd: &Path, path_var: &str, pathext: &str, home: &Path) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) {
        pathext.split(';').filter(|e| !e.is_empty()).map(|e| e.to_string()).collect()
    } else {
        Vec::new()
    };
    let try_base = |base: &Path| -> Option<PathBuf> {
        if cfg!(windows) {
            let has_known_ext = base
                .extension()
                .map(|e| exts.iter().any(|x| x.trim_start_matches('.').eq_ignore_ascii_case(&e.to_string_lossy())))
                .unwrap_or(false)
                || base.extension().map(|e| e.eq_ignore_ascii_case("ps1")).unwrap_or(false);
            if has_known_ext && is_executable_file(base) {
                return Some(base.to_path_buf());
            }
            for e in &exts {
                let mut s = base.as_os_str().to_os_string();
                s.push(e);
                let cand = PathBuf::from(s);
                if is_executable_file(&cand) {
                    return Some(cand);
                }
            }
            let mut s = base.as_os_str().to_os_string();
            s.push(".ps1");
            let cand = PathBuf::from(s);
            if is_executable_file(&cand) {
                return Some(cand);
            }
            None
        } else if is_executable_file(base) {
            Some(base.to_path_buf())
        } else {
            None
        }
    };
    let has_sep = name.contains('/') || name.contains('\\') || name.starts_with('~');
    if has_sep {
        return try_base(&resolve_in(cwd, name, home));
    }
    for dir in std::env::split_paths(&std::ffi::OsString::from(path_var)) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if let Some(found) = try_base(&dir.join(name)) {
            return Some(found);
        }
    }
    None
}

fn list_path_executables(path_var: &str, pathext: &str, prefix: &str) -> Vec<String> {
    let exts: Vec<String> = pathext.split(';').filter(|e| !e.is_empty()).map(|e| e.to_lowercase()).collect();
    let mut out: Vec<String> = Vec::new();
    for dir in std::env::split_paths(&std::ffi::OsString::from(path_var)) {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !starts_with_names(&name, prefix) {
                continue;
            }
            if cfg!(windows) {
                let lower = name.to_lowercase();
                if exts.iter().any(|x| lower.ends_with(x.as_str())) || lower.ends_with(".ps1") {
                    out.push(name);
                }
            } else if is_executable_file(&e.path()) {
                out.push(name);
            }
            if out.len() > 20_000 {
                break;
            }
        }
    }
    out
}

#[cfg(windows)]
const CMD_INTERNALS: &[&str] = &[
    "assoc", "break", "color", "ftype", "mklink", "path", "prompt", "start", "title", "ver", "verify", "vol", "pushd",
    "popd", "call", "time",
];

#[cfg(unix)]
fn exit_code(s: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    s.code().unwrap_or_else(|| s.signal().map(|x| 128 + x).unwrap_or(-1))
}

#[cfg(not(unix))]
fn exit_code(s: &std::process::ExitStatus) -> i32 {
    s.code().unwrap_or(-1)
}

#[cfg(unix)]
fn kill_tree(pid: u32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // SAFETY: zwykłe wywołanie libc::kill; ujemny pid = cała grupa procesów.
    unsafe {
        kill(-(pid as i32), 9);
        kill(pid as i32, 9);
    }
}

#[cfg(windows)]
fn kill_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn();
}

#[cfg(not(any(unix, windows)))]
fn kill_tree(_pid: u32) {}

fn pump<R: Read + Send + 'static>(mut r: R, out: SharedOut) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => lock(&out).write(&buf[..n]),
            }
        }
    })
}

/// Czeka na zakończenie wątku, ale nie dłużej niż `max` (np. gdy proces
/// potomny odziedziczył potok i działa dalej w tle).
fn join_with_timeout(h: JoinHandle<()>, max: Duration) {
    let start = std::time::Instant::now();
    loop {
        if h.is_finished() {
            let _ = h.join();
            return;
        }
        if start.elapsed() > max {
            return;
        }
        thread::sleep(Duration::from_millis(3));
    }
}

// ---------------------------------------------------------------------------
// Wykonawca
// ---------------------------------------------------------------------------

struct Cx {
    input: Option<Vec<u8>>,
    out: SharedOut,
    err: SharedOut,
    exit: bool,
}

impl Cx {
    fn out_str(&self, s: &str) {
        lock(&self.out).write(s.as_bytes());
    }
    fn out_bytes(&self, b: &[u8]) {
        lock(&self.out).write(b);
    }
    fn err_line(&self, s: &str) {
        lock(&self.err).write(format!("{}\n", tr(s)).as_bytes());
    }
}

struct Inner {
    st: Mutex<ShellState>,
    sink: Sink,
    cancel: AtomicBool,
    child_pid: AtomicU32,
    child_stdin: Mutex<Option<ChildStdin>>,
    epoch: AtomicUsize,
    pending: AtomicUsize,
    at_line_start: Arc<AtomicBool>,
    editor: Mutex<Editor>,
}

/// Stan edytora linii poleceń (wpisywanie, kursor, historia).
#[derive(Default)]
struct Editor {
    buf: Vec<char>,
    pos: usize,
    hist_idx: Option<usize>,
    saved: Vec<char>,
    esc: String,
    last_cr: bool,
}

impl Inner {
    fn say(&self, s: &str) {
        (self.sink)(s.to_string());
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn cwd(&self) -> PathBuf {
        lock(&self.st).cwd.clone()
    }

    fn resolve(&self, s: &str) -> PathBuf {
        let st = lock(&self.st);
        resolve_in(&st.cwd, s, &st.home())
    }

    fn lookup(&self, name: &str) -> String {
        let st = lock(&self.st);
        if let Some(prefix) = name.get(..4) {
            if prefix.eq_ignore_ascii_case("env:") {
                return st.env_get(&name[4..]).unwrap_or_default();
            }
        }
        st.get_var(name).unwrap_or_default()
    }

    /// Rozwija zmienne, `$(...)` i `%VAR%` w tekście.
    fn expand_text(&self, s: &str) -> String {
        let chars: Vec<char> = s.chars().collect();
        let n = chars.len();
        let mut out = String::new();
        let mut i = 0;
        while i < n {
            let c = chars[i];
            if c == '$' && i + 1 < n {
                let d = chars[i + 1];
                if d == '(' {
                    if let Some(end) = find_matching_paren(&chars, i + 1) {
                        let inner: String = chars[i + 2..end].iter().collect();
                        out.push_str(&self.capture(&inner));
                        i = end + 1;
                        continue;
                    }
                } else if d == '{' {
                    if let Some(rel) = chars[i + 2..].iter().position(|&x| x == '}') {
                        let name: String = chars[i + 2..i + 2 + rel].iter().collect();
                        out.push_str(&self.lookup(&name));
                        i = i + 2 + rel + 1;
                        continue;
                    }
                } else if d == '?' {
                    out.push_str(&self.lookup("?"));
                    i += 2;
                    continue;
                } else if d.is_alphabetic() || d == '_' {
                    let mut j = i + 1;
                    while j < n && is_ident_char(chars[j]) {
                        j += 1;
                    }
                    let ident: String = chars[i + 1..j].iter().collect();
                    if ident.eq_ignore_ascii_case("env") && j + 1 < n && chars[j] == ':' && (chars[j + 1].is_alphabetic() || chars[j + 1] == '_') {
                        let mut k = j + 1;
                        while k < n && is_ident_char(chars[k]) {
                            k += 1;
                        }
                        let name: String = chars[j + 1..k].iter().collect();
                        out.push_str(&lock(&self.st).env_get(&name).unwrap_or_default());
                        i = k;
                        continue;
                    }
                    out.push_str(&self.lookup(&ident));
                    i = j;
                    continue;
                }
            } else if c == '%' {
                if let Some(rel) = chars[i + 1..].iter().position(|&x| x == '%') {
                    if rel > 0 {
                        let name: String = chars[i + 1..i + 1 + rel].iter().collect();
                        if name.chars().all(|ch| is_ident_char(ch) || ch == '(' || ch == ')') {
                            if let Some(v) = lock(&self.st).env_get(&name) {
                                out.push_str(&v);
                                i = i + 1 + rel + 1;
                                continue;
                            }
                        }
                    }
                }
            }
            out.push(c);
            i += 1;
        }
        out
    }

    /// Wykonuje `line` i zwraca jego wyjście (dla `$(...)`).
    fn capture(&self, line: &str) -> String {
        let list = match tokenize(line).and_then(parse) {
            Ok(l) => l,
            Err(e) => {
                self.say(&format!("{}\n", tr(&e)));
                return String::new();
            }
        };
        let buf = shared(Kind::Buf(Vec::new()), &self.sink);
        self.run_list(&list, &buf);
        let bytes = take_buf(&buf);
        let s = decode_file_bytes(&bytes);
        s.trim_end_matches(['\r', '\n']).replace("\r\n", " ").replace('\n', " ")
    }

    fn expand_word(&self, w: &Word, glob: bool) -> Vec<String> {
        let mut s = String::new();
        let mut has_glob = false;
        for seg in &w.segs {
            match seg {
                Seg::Bare(t) => {
                    if t.contains('*') || t.contains('?') {
                        has_glob = true;
                    }
                    s.push_str(&self.expand_text(t));
                }
                Seg::Quoted(t, true) => s.push_str(&self.expand_text(t)),
                Seg::Quoted(t, false) => s.push_str(t),
            }
        }
        let starts_tilde = matches!(w.segs.first(), Some(Seg::Bare(t)) if t == "~" || t.starts_with("~/") || t.starts_with("~\\"));
        let (cwd, home) = {
            let st = lock(&self.st);
            (st.cwd.clone(), st.home())
        };
        if starts_tilde {
            s = format!("{}{}", home.display(), &s[1..]);
        }
        if s.is_empty() && !w.quoted {
            return Vec::new();
        }
        if glob && has_glob {
            let m = glob_expand(&cwd, &home, &s);
            if !m.is_empty() {
                return m;
            }
        }
        vec![s]
    }

    fn out_term(&self) -> SharedOut {
        shared(Kind::Term(Decoder::default()), &self.sink)
    }

    /// Wykonuje jedną linię wpisaną przez użytkownika. Zwraca true dla `exit`.
    fn execute(&self, line: &str) -> bool {
        let list = match tokenize(line).and_then(parse) {
            Ok(l) => l,
            Err(e) => {
                self.say(&format!("{}\n", tr(&e)));
                let mut st = lock(&self.st);
                st.last_ok = false;
                st.last_code = 1;
                return false;
            }
        };
        let term = self.out_term();
        let exit = self.run_list(&list, &term);
        lock(&term).finish();
        exit
    }

    fn run_list(&self, list: &[(Conn, Pipeline)], default_out: &SharedOut) -> bool {
        for (conn, pipe) in list {
            if self.cancelled() {
                break;
            }
            let ok = lock(&self.st).last_ok;
            match conn {
                Conn::And if !ok => continue,
                Conn::Or if ok => continue,
                _ => {}
            }
            let (code, exit) = self.run_pipeline(pipe, default_out);
            {
                let mut st = lock(&self.st);
                st.last_ok = code == 0;
                st.last_code = code;
            }
            if exit {
                return true;
            }
        }
        false
    }

    fn run_pipeline(&self, pipe: &[Cmd], default_out: &SharedOut) -> (i32, bool) {
        let mut input: Option<Vec<u8>> = None;
        let n = pipe.len();
        let mut code = 0;
        for (i, cmd) in pipe.iter().enumerate() {
            if self.cancelled() {
                return (130, false);
            }
            let last = i + 1 == n;
            let stage_out = if last { default_out.clone() } else { shared(Kind::Buf(Vec::new()), &self.sink) };
            let stage_err = self.out_term();
            let mut cx = Cx { input: input.take(), out: stage_out.clone(), err: stage_err, exit: false };
            code = self.run_stage(cmd, &mut cx);
            lock(&cx.out).finish();
            lock(&cx.err).finish();
            if cx.exit {
                return (code, true);
            }
            if !last {
                input = Some(take_buf(&stage_out));
            }
        }
        (code, false)
    }

    fn try_assign(&self, cmd: &Cmd) -> Option<Result<(), String>> {
        let first = cmd.words.first()?;
        let Seg::Bare(t0) = first.segs.first()? else { return None };
        if !t0.starts_with('$') {
            return None;
        }
        let (lhs, rhs_words): (String, Vec<Word>) = if let Some(eq) = t0.find('=') {
            let lhs = t0[..eq].to_string();
            let rest = &t0[eq + 1..];
            let mut segs: Vec<Seg> = Vec::new();
            if !rest.is_empty() {
                segs.push(Seg::Bare(rest.to_string()));
            }
            segs.extend(first.segs[1..].iter().cloned());
            let mut ws = Vec::new();
            if !segs.is_empty() || first.quoted {
                ws.push(Word { segs, quoted: first.quoted });
            }
            ws.extend(cmd.words[1..].iter().cloned());
            (lhs, ws)
        } else if first.segs.len() == 1 && cmd.words.len() >= 2 && cmd.words[1].segs == vec![Seg::Bare("=".into())] {
            (t0.clone(), cmd.words[2..].to_vec())
        } else if first.segs.len() == 1
            && cmd.words.len() >= 2
            && cmd.words[1].segs == vec![Seg::Bare("+=".into())]
        {
            (format!("{t0}+"), cmd.words[2..].to_vec())
        } else {
            return None;
        };
        let (lhs, append) = match lhs.strip_suffix('+') {
            Some(l) => (l.to_string(), true),
            None => (lhs, false),
        };
        let name_part = lhs.strip_prefix('$')?;
        let (is_env, name) = match name_part.get(..4) {
            Some(p) if p.eq_ignore_ascii_case("env:") => (true, &name_part[4..]),
            _ => (false, name_part),
        };
        if name.is_empty() || !name.chars().all(|c| is_ident_char(c) || (is_env && (c == '(' || c == ')' || c == '.' || c == '-'))) {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        for w in &rhs_words {
            parts.extend(self.expand_word(w, false));
        }
        let mut value = parts.join(" ");
        let mut st = lock(&self.st);
        if append {
            let old = if is_env { st.env_get(name) } else { st.get_var(name) }.unwrap_or_default();
            value = format!("{old}{value}");
        }
        if is_env {
            if value.is_empty() {
                st.env_remove(name);
            } else {
                st.env_set(name, &value);
            }
        } else {
            st.vars.insert(name.to_ascii_lowercase(), value);
        }
        Some(Ok(()))
    }

    fn apply_redirs(&self, cmd: &Cmd, cx: &mut Cx) -> Result<(), String> {
        for r in &cmd.redirs {
            match r {
                Redir::Out { fd, append, target } => {
                    let t = self.expand_word(target, false).join(" ");
                    let stream = if t.is_empty() || t.eq_ignore_ascii_case("nul") || t == "/dev/null" {
                        shared(Kind::Null, &self.sink)
                    } else {
                        let path = self.resolve(&t);
                        let mut oo = fs::OpenOptions::new();
                        oo.create(true).write(true);
                        if *append {
                            oo.append(true);
                        } else {
                            oo.truncate(true);
                        }
                        match oo.open(&path) {
                            Ok(f) => shared(Kind::File(f), &self.sink),
                            Err(e) => return Err(format!("{t}: {e}")),
                        }
                    };
                    if *fd == 2 {
                        cx.err = stream;
                    } else {
                        cx.out = stream;
                    }
                }
                Redir::In(w) => {
                    let t = self.expand_word(w, false).join(" ");
                    let path = self.resolve(&t);
                    match fs::read(&path) {
                        Ok(b) => cx.input = Some(b),
                        Err(e) => return Err(format!("{t}: {e}")),
                    }
                }
                Redir::Dup { from, to } => {
                    if *from == 2 && *to == 1 {
                        cx.err = cx.out.clone();
                    } else if *from == 1 && *to == 2 {
                        cx.out = cx.err.clone();
                    }
                }
            }
        }
        Ok(())
    }

    fn run_stage(&self, cmd: &Cmd, cx: &mut Cx) -> i32 {
        if let Some(r) = self.try_assign(cmd) {
            return match r {
                Ok(()) => 0,
                Err(e) => {
                    cx.err_line(&e);
                    1
                }
            };
        }
        let is_call = matches!(
            cmd.words.first().map(|w| w.segs.as_slice()),
            Some([Seg::Bare(t)]) if t == "&"
        );
        let words: &[Word] = if is_call { &cmd.words[1..] } else { &cmd.words };
        if words.is_empty() {
            return match self.apply_redirs(cmd, cx) {
                Ok(()) => 0,
                Err(e) => {
                    cx.err_line(&e);
                    1
                }
            };
        }
        // Samo wyrażenie ($env:PATH, $x, $(...)) wypisuje wartość.
        if !is_call && words.len() == 1 {
            if let Some(Seg::Bare(t)) = words[0].segs.first() {
                if t.starts_with('$') {
                    if let Err(e) = self.apply_redirs(cmd, cx) {
                        cx.err_line(&e);
                        return 1;
                    }
                    let v = self.expand_word(&words[0], false).join(" ");
                    if !v.is_empty() {
                        cx.out_str(&format!("{v}\n"));
                    }
                    return 0;
                }
            }
        }
        let Some(name) = self.expand_word(&words[0], false).into_iter().next() else { return 0 };
        if let Err(e) = self.apply_redirs(cmd, cx) {
            cx.err_line(&e);
            return 1;
        }
        let lname = name.to_lowercase();
        let canon = canon_builtin(&lname);

        let grep_pat_idx = words
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, w)| {
                w.quoted
                    || !matches!(w.segs.first(), Some(Seg::Bare(t)) if t.starts_with('-'))
            })
            .map(|(i, _)| i)
            .unwrap_or(usize::MAX);
        let mut args: Vec<String> = Vec::new();
        for (idx, w) in words.iter().enumerate().skip(1) {
            let g = match canon {
                Some("ls" | "cat" | "head" | "tail" | "wc" | "sort" | "uniq" | "rm" | "cp" | "mv" | "touch" | "tee") => true,
                Some("grep") => idx > grep_pat_idx,
                _ => false,
            };
            args.extend(self.expand_word(w, g));
        }
        let args = translate_cmd_switches(&lname, args);
        if cfg!(windows) && canon.is_none() && name.len() == 2 && name.ends_with(':') && args.is_empty() {
            return self.cmd_cd(&[format!("{name}\\")], cx);
        }
        match canon {
            Some(c) => self.builtin(c, &lname, &args, cx),
            None => self.run_external(&name, &args, cx),
        }
    }

    fn run_external(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let (cwd, env, path_var, pathext, home) = {
            let st = lock(&self.st);
            (
                st.cwd.clone(),
                st.env.clone(),
                st.env_get("PATH").unwrap_or_default(),
                st.env_get("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_string()),
                st.home(),
            )
        };
        let exe = find_executable(name, &cwd, &path_var, &pathext, &home);
        let mut command: Command = match exe {
            Some(p) => {
                let is_ps1 = p.extension().map(|e| e.eq_ignore_ascii_case("ps1")).unwrap_or(false);
                if is_ps1 {
                    let host = find_executable("pwsh", &cwd, &path_var, &pathext, &home)
                        .or_else(|| find_executable("powershell", &cwd, &path_var, &pathext, &home));
                    match host {
                        Some(h) => {
                            let mut c = Command::new(h);
                            c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&p).args(args);
                            c
                        }
                        None => {
                            cx.err_line(&format!("{name}: nie znaleziono powershell/pwsh do uruchomienia skryptu .ps1"));
                            return 127;
                        }
                    }
                } else {
                    let mut c = Command::new(&p);
                    c.args(args);
                    c
                }
            }
            None => {
                #[cfg(windows)]
                {
                    if CMD_INTERNALS.contains(&name.to_lowercase().as_str()) {
                        let mut c = Command::new("cmd");
                        c.arg("/C").arg(name).args(args);
                        c
                    } else {
                        cx.err_line(&not_recognized(name));
                        return 127;
                    }
                }
                #[cfg(not(windows))]
                {
                    cx.err_line(&not_recognized(name));
                    return 127;
                }
            }
        };
        command.current_dir(&cwd).env_clear();
        for (k, v) in &env {
            command.env(k, v);
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child: Child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                cx.err_line(&format!("błąd uruchamiania '{name}': {e}"));
                return 126;
            }
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdin = child.stdin.take();
        self.child_pid.store(child.id(), Ordering::SeqCst);
        let mut writer: Option<JoinHandle<()>> = None;
        match cx.input.take() {
            Some(data) => {
                if let Some(mut si) = stdin {
                    writer = Some(thread::spawn(move || {
                        let _ = si.write_all(&data);
                        drop(si);
                    }));
                }
            }
            None => {
                *lock(&self.child_stdin) = stdin;
            }
        }
        let t1 = stdout.map(|s| pump(s, cx.out.clone()));
        let t2 = stderr.map(|s| pump(s, cx.err.clone()));
        let status = child.wait();
        self.child_pid.store(0, Ordering::SeqCst);
        *lock(&self.child_stdin) = None;
        if let Some(w) = writer {
            join_with_timeout(w, Duration::from_millis(500));
        }
        for t in [t1, t2].into_iter().flatten() {
            join_with_timeout(t, Duration::from_secs(2));
        }
        match status {
            Ok(s) => exit_code(&s),
            Err(e) => {
                cx.err_line(&format!("błąd oczekiwania na '{name}': {e}"));
                1
            }
        }
    }
}

fn not_recognized(name: &str) -> String {
    format!("{name}: Termin '{name}' nie jest rozpoznawany jako nazwa polecenia, funkcji, pliku skryptu lub programu wykonywalnego.")
}

// ---------------------------------------------------------------------------
// Polecenia wbudowane
// ---------------------------------------------------------------------------

static LS_SPEC: Spec = Spec {
    flags: &[("force", 'a'), ("hidden", 'a'), ("recurse", 'R'), ("name", 'n'), ("directory", 'd'), ("file", 'f')],
    vals: &[("path", 'p'), ("literalpath", 'p')],
    shorts: &[('a', 'a'), ('A', 'a'), ('R', 'R'), ('r', 'R'), ('s', 'R'), ('b', 'n'), ('l', 'l'), ('h', 'l'), ('t', 'l'), ('S', 'l'), ('F', 'l'), ('d', 'd')],
    vshorts: &[],
    numeric: true,
};
static CAT_SPEC: Spec = Spec {
    flags: &[("raw", 'w')],
    vals: &[("tail", 't'), ("last", 't'), ("totalcount", 'h'), ("head", 'h'), ("first", 'h'), ("path", 'p'), ("literalpath", 'p')],
    shorts: &[('n', 'n')],
    vshorts: &[],
    numeric: false,
};
static HEAD_SPEC: Spec = Spec {
    flags: &[],
    vals: &[("lines", 'n')],
    shorts: &[('q', 'q'), ('v', 'v')],
    vshorts: &[('n', 'n')],
    numeric: true,
};
static MKDIR_SPEC: Spec = Spec {
    flags: &[("force", 'f'), ("parents", 'p')],
    vals: &[("path", 'P'), ("name", 'N'), ("itemtype", 't')],
    shorts: &[('p', 'p'), ('f', 'f'), ('v', 'q')],
    vshorts: &[],
    numeric: false,
};
static NEWITEM_SPEC: Spec = Spec {
    flags: &[("force", 'f')],
    vals: &[("path", 'P'), ("name", 'N'), ("itemtype", 't'), ("type", 't'), ("value", 'v')],
    shorts: &[('f', 'f')],
    vshorts: &[],
    numeric: false,
};
static TOUCH_SPEC: Spec = Spec { flags: &[], vals: &[], shorts: &[('c', 'c'), ('a', 'x'), ('m', 'x')], vshorts: &[], numeric: false };
static RM_SPEC: Spec = Spec {
    flags: &[("recurse", 'r'), ("force", 'f')],
    vals: &[("path", 'p'), ("literalpath", 'p')],
    shorts: &[('r', 'r'), ('R', 'r'), ('f', 'f'), ('s', 'r'), ('q', 'q'), ('v', 'q'), ('y', 'q')],
    vshorts: &[],
    numeric: false,
};
static CP_SPEC: Spec = Spec {
    flags: &[("recurse", 'r'), ("force", 'f')],
    vals: &[("path", 'p'), ("literalpath", 'p'), ("destination", 'd')],
    shorts: &[('r', 'r'), ('R', 'r'), ('f', 'f'), ('y', 'q'), ('v', 'q'), ('s', 'r')],
    vshorts: &[],
    numeric: false,
};
static MV_SPEC: Spec = Spec {
    flags: &[("force", 'f')],
    vals: &[("path", 'p'), ("literalpath", 'p'), ("destination", 'd'), ("newname", 'd')],
    shorts: &[('f', 'f'), ('y', 'q'), ('v', 'q')],
    vshorts: &[],
    numeric: false,
};
static WHICH_SPEC: Spec = Spec { flags: &[("all", 'a')], vals: &[], shorts: &[('a', 'a')], vshorts: &[], numeric: false };
static HISTORY_SPEC: Spec = Spec { flags: &[("clear", 'c')], vals: &[], shorts: &[('c', 'c')], vshorts: &[], numeric: false };
static SLEEP_SPEC: Spec = Spec {
    flags: &[],
    vals: &[("seconds", 's'), ("milliseconds", 'm')],
    shorts: &[],
    vshorts: &[('s', 's'), ('m', 'm')],
    numeric: false,
};
static DATE_SPEC: Spec = Spec { flags: &[], vals: &[("format", 'F')], shorts: &[], vshorts: &[('f', 'F')], numeric: false };
static GREP_SPEC: Spec = Spec {
    flags: &[("casesensitive", 'C'), ("notmatch", 'v'), ("simplematch", 'F'), ("list", 'l')],
    vals: &[("pattern", 'e'), ("path", 'p')],
    shorts: &[('i', 'i'), ('v', 'v'), ('n', 'n'), ('c', 'c'), ('r', 'r'), ('R', 'r'), ('l', 'l'), ('F', 'F'), ('E', 'x'), ('w', 'w'), ('H', 'x'), ('h', 'x'), ('s', 'x')],
    vshorts: &[('e', 'e')],
    numeric: false,
};
static WC_SPEC: Spec = Spec {
    flags: &[("lines", 'l'), ("words", 'w'), ("bytes", 'c'), ("chars", 'c')],
    vals: &[],
    shorts: &[('l', 'l'), ('w', 'w'), ('c', 'c'), ('m', 'c')],
    vshorts: &[],
    numeric: false,
};
static SORT_SPEC: Spec = Spec {
    flags: &[("descending", 'r'), ("unique", 'u'), ("numeric", 'n'), ("casesensitive", 'C')],
    vals: &[],
    shorts: &[('r', 'r'), ('u', 'u'), ('n', 'n'), ('f', 'x')],
    vshorts: &[],
    numeric: false,
};
static UNIQ_SPEC: Spec = Spec { flags: &[("count", 'c')], vals: &[], shorts: &[('c', 'c')], vshorts: &[], numeric: false };
static TEE_SPEC: Spec = Spec { flags: &[("append", 'a')], vals: &[("filepath", 'p')], shorts: &[('a', 'a')], vshorts: &[], numeric: false };

const HELP_TEXT_EN: &str = "\
rTERM - built-in shell (builtin mode)

Navigation:   cd [-|~|path]   pwd   ls/dir/gci [-a] [-R] [-Name] [path...]
Files:        cat/type/gc [-n] [-Head N] [-Tail N]   head/tail [-n N]   touch   mkdir/md
              new-item [-ItemType d|f] [-Value text]   rm/del/rd [-r] [-f]   cp/copy [-r]   mv/move/ren
Text:         echo   grep/sls [-i] [-v] [-n] [-c] [-r] [-F] pattern [files]   wc [-l -w -c]   sort [-r -u -n]
              uniq [-c]   tee [-a] file
Environment:  env/printenv [NAME]   set NAME=VALUE   export NAME=VALUE   unset NAME
              $env:NAME = 'value'    $variable = 'value'    $?  $PWD  $HOME  $LASTEXITCODE
Paths:        test-path PATH [-PathType Container|Leaf]   join-path A B...   split-path PATH [-Leaf|-Parent|-Extension|-LeafBase|-Qualifier]
System:       get-process [NAME|-Id N]   stop-process NAME|-Id N [-Force]   measure-object [-Sum -Average -Maximum -Minimum -Line -Word -Character]
Web:          invoke-webrequest/iwr/irm URL [-OutFile F] [-Method M] [-Body TEXT] [-H 'Name: value'] [-i]
Other:        which/gcm NAME   history [-c]   date   sleep SECONDS   clear/cls   help   exit

Syntax:       'text'  \"text with $variable and $(command)\"  `char (escape)  ~  *.txt  ?
              a | b     a && b     a || b     a ; b     > file   >> file   < file   2> file   2>&1   & program
Keys:         Tab (completion)   Up/Down arrows (history)   Ctrl+C (interrupt)   Ctrl+D (end of program input)
External programs run through pipes (no terminal); run full-screen/interactive programs
in the PS / CMD / WSL tabs.
";

const HELP_TEXT: &str = "\
rTERM - wbudowana powłoka (tryb builtin)

Nawigacja:    cd [-|~|ścieżka]   pwd   ls/dir/gci [-a] [-R] [-Name] [ścieżka...]
Pliki:        cat/type/gc [-n] [-Head N] [-Tail N]   head/tail [-n N]   touch   mkdir/md
              new-item [-ItemType d|f] [-Value tekst]   rm/del/rd [-r] [-f]   cp/copy [-r]   mv/move/ren
Tekst:        echo   grep/sls [-i] [-v] [-n] [-c] [-r] [-F] wzorzec [pliki]   wc [-l -w -c]   sort [-r -u -n]
              uniq [-c]   tee [-a] plik
Środowisko:   env/printenv [NAZWA]   set NAZWA=WARTOŚĆ   export NAZWA=WARTOŚĆ   unset NAZWA
              $env:NAZWA = 'wartość'    $zmienna = 'wartość'    $?  $PWD  $HOME  $LASTEXITCODE
Ścieżki:      test-path ŚCIEŻKA [-PathType Container|Leaf]   join-path A B...   split-path ŚCIEŻKA [-Leaf|-Parent|-Extension|-LeafBase|-Qualifier]
System:       get-process [NAZWA|-Id N]   stop-process NAZWA|-Id N [-Force]   measure-object [-Sum -Average -Maximum -Minimum -Line -Word -Character]
Sieć:        invoke-webrequest/iwr/irm URL [-OutFile F] [-Method M] [-Body TEKST] [-H 'Nazwa: wartość'] [-i]
Inne:         which/gcm NAZWA   history [-c]   date   sleep SEKUNDY   clear/cls   help   exit

Składnia:     'tekst'  \"tekst z $zmienną i $(polecenie)\"  `znak (escape)  ~  *.txt  ?
              a | b     a && b     a || b     a ; b     > plik   >> plik   < plik   2> plik   2>&1   & program
Klawisze:     Tab (uzupełnianie)   Strzałki góra/dół (historia)   Ctrl+C (przerwij)   Ctrl+D (koniec wejścia programu)
Programy zewnętrzne uruchamiają się przez potoki (bez terminala); programy pełnoekranowe/interaktywne
uruchamiaj w kartach PS / CMD / WSL.
";

fn read_text_file(path: &Path) -> std::io::Result<String> {
    let md = fs::metadata(path)?;
    if md.is_dir() {
        return Err(std::io::Error::other("jest katalogiem"));
    }
    Ok(decode_file_bytes(&fs::read(path)?))
}

fn fmt_time(t: Option<SystemTime>) -> String {
    match t {
        Some(t) => chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

fn mode_str(md: &fs::Metadata) -> String {
    let ft = md.file_type();
    let d = if ft.is_symlink() {
        'l'
    } else if md.is_dir() {
        'd'
    } else {
        '-'
    };
    #[cfg(windows)]
    let (a, r, h, s) = {
        use std::os::windows::fs::MetadataExt;
        let at = md.file_attributes();
        (at & 0x20 != 0, at & 0x1 != 0, at & 0x2 != 0, at & 0x4 != 0)
    };
    #[cfg(not(windows))]
    let (a, r, h, s) = (md.is_file(), md.permissions().readonly(), false, false);
    let f = |b: bool, c: char| if b { c } else { '-' };
    format!("{}{}{}{}{}", d, f(a, 'a'), f(r, 'r'), f(h, 'h'), f(s, 's'))
}

fn is_hidden(name: &str, md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let _ = name;
        md.file_attributes() & 0x6 != 0
    }
    #[cfg(not(windows))]
    {
        let _ = md;
        name.starts_with('.')
    }
}

struct LsOpts {
    force: bool,
    recurse: bool,
    names_only: bool,
    only_dirs: bool,
    only_files: bool,
}

fn copy_recursive(src: &Path, dst: &Path, cancel: &AtomicBool) -> std::io::Result<()> {
    let md = fs::symlink_metadata(src)?;
    if md.is_dir() {
        fs::create_dir_all(dst)?;
        for e in fs::read_dir(src)? {
            if cancel.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("przerwano"));
            }
            let e = e?;
            copy_recursive(&e.path(), &dst.join(e.file_name()), cancel)?;
        }
        Ok(())
    } else {
        fs::copy(src, dst).map(|_| ())
    }
}

fn canon_loose(p: &Path) -> PathBuf {
    if let Ok(c) = canon_dir(p) {
        return c;
    }
    match (p.parent(), p.file_name()) {
        (Some(par), Some(name)) => canon_dir(par).map(|c| c.join(name)).unwrap_or_else(|_| p.to_path_buf()),
        _ => p.to_path_buf(),
    }
}

impl Inner {
    fn builtin(&self, canon: &str, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let args = strip_common(args);
        let args = args.as_slice();
        match canon {
            "exit" => {
                cx.exit = true;
                args.first().and_then(|a| a.parse::<i32>().ok()).unwrap_or(0)
            }
            "cd" => self.cmd_cd(args, cx),
            "pwd" => {
                cx.out_str(&format!("{}\n", self.cwd().display()));
                0
            }
            "clear" => {
                cx.out_str("\x1b[H\x1b[2J\x1b[3J");
                self.at_line_start.store(true, Ordering::SeqCst);
                0
            }
            "echo" => {
                let (nonl, rest) = match args.first() {
                    Some(a) if a == "-n" || a.eq_ignore_ascii_case("-nonewline") => (true, &args[1..]),
                    _ => (false, args),
                };
                cx.out_str(&rest.join(" "));
                if !nonl {
                    cx.out_str("\n");
                }
                0
            }
            "ls" => self.cmd_ls(name, args, cx),
            "cat" => self.cmd_cat(name, args, cx),
            "head" | "tail" => self.cmd_headtail(canon == "head", name, args, cx),
            "mkdir" => self.cmd_mkdir(name, args, cx),
            "new-item" => self.cmd_new_item(name, args, cx),
            "touch" => self.cmd_touch(name, args, cx),
            "rm" => self.cmd_rm(name, args, cx),
            "cp" => self.cmd_cp(name, args, cx),
            "mv" => self.cmd_mv(name, args, cx),
            "which" => self.cmd_which(name, args, cx),
            "env" => self.cmd_env(name, args, cx),
            "set" => self.cmd_set(args, cx),
            "export" => self.cmd_export(args, cx),
            "unset" => {
                let mut st = lock(&self.st);
                for a in args {
                    st.env_remove(a);
                    st.vars.remove(&a.to_ascii_lowercase());
                }
                0
            }
            "history" => self.cmd_history(name, args, cx),
            "date" => self.cmd_date(name, args, cx),
            "sleep" => self.cmd_sleep(name, args, cx),
            "grep" => self.cmd_grep(name, args, cx),
            "wc" => self.cmd_wc(name, args, cx),
            "sort" => self.cmd_sort(name, args, cx),
            "uniq" => self.cmd_uniq(name, args, cx),
            "tee" => self.cmd_tee(name, args, cx),
            "test-path" => self.cmd_test_path(name, args, cx),
            "join-path" => self.cmd_join_path(name, args, cx),
            "split-path" => self.cmd_split_path(name, args, cx),
            "get-process" => self.cmd_get_process(name, args, cx),
            "stop-process" => self.cmd_stop_process(name, args, cx),
            "web" => self.cmd_web(name, args, cx),
            "measure" => self.cmd_measure(name, args, cx),
            "true" => 0,
            "false" => 1,
            "help" => {
                cx.out_str(if is_polish() { HELP_TEXT } else { HELP_TEXT_EN });
                0
            }
            _ => {
                cx.err_line(&not_recognized(name));
                127
            }
        }
    }

    fn cmd_cd(&self, args: &[String], cx: &mut Cx) -> i32 {
        let mut a: Vec<String> = args.iter().filter(|s| !s.eq_ignore_ascii_case("/d")).cloned().collect();
        if a.len() >= 2 && (a[0].eq_ignore_ascii_case("-path") || a[0].eq_ignore_ascii_case("-literalpath")) {
            a.remove(0);
        }
        let (cwd, prev, home) = {
            let st = lock(&self.st);
            (st.cwd.clone(), st.prev_dir.clone(), st.home())
        };
        let target: PathBuf = if a.is_empty() {
            home
        } else if a.len() == 1 && a[0] == "-" {
            match prev {
                Some(p) => p,
                None => {
                    cx.err_line("cd: brak poprzedniego katalogu");
                    return 1;
                }
            }
        } else if a.len() == 1 {
            resolve_in(&cwd, &a[0], &home)
        } else {
            let joined = resolve_in(&cwd, &a.join(" "), &home);
            if joined.is_dir() {
                joined
            } else {
                cx.err_line("cd: zbyt wiele argumentów (ujmij ścieżkę w cudzysłów)");
                return 1;
            }
        };
        match canon_dir(&target) {
            Ok(r) if r.is_dir() => {
                let mut st = lock(&self.st);
                let old = std::mem::replace(&mut st.cwd, r);
                st.prev_dir = Some(old);
                0
            }
            Ok(_) => {
                cx.err_line(&format!("cd: '{}' nie jest katalogiem", target.display()));
                1
            }
            Err(_) => {
                cx.err_line(&format!("cd: nie znaleziono katalogu: {}", target.display()));
                1
            }
        }
    }

    fn cmd_ls(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &LS_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let opts = LsOpts {
            force: p.has('a'),
            recurse: p.has('R'),
            names_only: p.has('n'),
            only_dirs: p.has('d'),
            only_files: p.has('f'),
        };
        let mut targets = p.pos.clone();
        targets.extend(p.vals('p'));
        if targets.is_empty() {
            targets.push(".".into());
        }
        let mut code = 0;
        for t in &targets {
            if self.cancelled() {
                break;
            }
            let path = self.resolve(t);
            let md = match fs::metadata(&path) {
                Ok(m) => m,
                Err(e) => {
                    cx.err_line(&format!("{name}: nie można uzyskać dostępu do '{t}': {e}"));
                    code = 1;
                    continue;
                }
            };
            if md.is_dir() {
                self.ls_dir(&path, &opts, cx, "", &mut code, name);
            } else {
                let parent = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                let fname = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if opts.names_only {
                    cx.out_str(&format!("{fname}\n"));
                } else {
                    let mut s = format!("\n    Directory: {}\n\n", canon_loose(&parent).display());
                    s.push_str(&ls_header());
                    s.push_str(&ls_row(&fname, &md));
                    s.push('\n');
                    cx.out_str(&s);
                }
            }
        }
        code
    }

    fn ls_dir(&self, dir: &Path, opts: &LsOpts, cx: &mut Cx, rel: &str, code: &mut i32, name: &str) {
        if self.cancelled() {
            return;
        }
        let rd = match fs::read_dir(dir) {
            Ok(r) => r,
            Err(e) => {
                cx.err_line(&format!("{name}: nie można odczytać '{}': {e}", dir.display()));
                *code = 1;
                return;
            }
        };
        let mut entries: Vec<(String, fs::Metadata)> = Vec::new();
        for e in rd.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            let Ok(md) = e.metadata() else { continue };
            if !opts.force && is_hidden(&fname, &md) {
                continue;
            }
            let is_dir = md.is_dir() || fs::metadata(e.path()).map(|m| m.is_dir()).unwrap_or(false);
            if opts.only_dirs && !is_dir {
                continue;
            }
            if opts.only_files && is_dir {
                continue;
            }
            entries.push((fname, md));
        }
        entries.sort_by_key(|(n, _)| n.to_lowercase());
        if !entries.is_empty() {
            let mut s = String::new();
            if opts.names_only {
                for (n, _) in &entries {
                    s.push_str(&format!("{rel}{n}\n"));
                }
            } else {
                s.push_str(&format!("\n    Directory: {}\n\n", canon_loose(dir).display()));
                s.push_str(&ls_header());
                for (n, md) in &entries {
                    s.push_str(&ls_row(n, md));
                }
                s.push('\n');
            }
            cx.out_str(&s);
        }
        if opts.recurse {
            for (n, md) in &entries {
                if md.is_dir() && !md.file_type().is_symlink() {
                    let sub = format!("{rel}{n}{}", std::path::MAIN_SEPARATOR);
                    self.ls_dir(&dir.join(n), opts, cx, &sub, code, name);
                }
            }
        }
    }

    /// Wczytuje źródła tekstu: pliki albo dane z potoku.
    fn read_sources(&self, name: &str, files: &[String], cx: &mut Cx, code: &mut i32) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if files.is_empty() {
            match cx.input.take() {
                Some(b) => out.push(("-".to_string(), decode_file_bytes(&b))),
                None => {
                    cx.err_line(&format!("{name}: brak danych wejściowych (podaj plik lub użyj potoku)"));
                    *code = 2;
                }
            }
            return out;
        }
        for f in files {
            if self.cancelled() {
                break;
            }
            match read_text_file(&self.resolve(f)) {
                Ok(t) => out.push((f.clone(), t)),
                Err(e) => {
                    cx.err_line(&format!("{name}: {f}: {e}"));
                    *code = 1;
                }
            }
        }
        out
    }

    fn cmd_cat(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &CAT_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut files = p.pos.clone();
        files.extend(p.vals('p'));
        let head = p.val('h').and_then(|v| v.parse::<usize>().ok());
        let tail = p.val('t').and_then(|v| v.parse::<usize>().ok());
        let mut code = 0;
        let srcs = self.read_sources(name, &files, cx, &mut code);
        for (_, text) in srcs {
            let mut lines: Vec<&str> = text.lines().collect();
            if let Some(h) = head {
                lines.truncate(h);
            }
            if let Some(t) = tail {
                let skip = lines.len().saturating_sub(t);
                lines.drain(..skip);
            }
            if head.is_none() && tail.is_none() && !p.has('n') {
                cx.out_str(&text);
                if !text.is_empty() && !text.ends_with('\n') {
                    cx.out_str("\n");
                }
                continue;
            }
            let mut s = String::new();
            for (i, l) in lines.iter().enumerate() {
                if p.has('n') {
                    s.push_str(&format!("{:>6}  {l}\n", i + 1));
                } else {
                    s.push_str(l);
                    s.push('\n');
                }
            }
            cx.out_str(&s);
        }
        code
    }

    fn cmd_headtail(&self, is_head: bool, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &HEAD_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let n_str = p.val('n').map(|s| s.to_string()).or(p.num.clone());
        let n = match n_str {
            Some(s) => match s.trim_start_matches('+').parse::<usize>() {
                Ok(v) => v,
                Err(_) => {
                    cx.err_line(&format!("{name}: nieprawidłowa liczba wierszy: '{s}'"));
                    return 2;
                }
            },
            None => 10,
        };
        let mut code = 0;
        let srcs = self.read_sources(name, &p.pos, cx, &mut code);
        let multi = srcs.len() > 1;
        for (i, (fname, text)) in srcs.iter().enumerate() {
            let lines: Vec<&str> = text.lines().collect();
            let sel: &[&str] = if is_head {
                &lines[..n.min(lines.len())]
            } else {
                &lines[lines.len().saturating_sub(n)..]
            };
            let mut s = String::new();
            if multi {
                if i > 0 {
                    s.push('\n');
                }
                s.push_str(&format!("==> {fname} <==\n"));
            }
            for l in sel {
                s.push_str(l);
                s.push('\n');
            }
            cx.out_str(&s);
        }
        code
    }

    fn cmd_mkdir(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &MKDIR_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut targets = p.pos.clone();
        targets.extend(p.vals('P'));
        if let Some(n) = p.val('N') {
            targets = if targets.is_empty() {
                vec![n.to_string()]
            } else {
                targets.iter().map(|t| format!("{}{}{n}", t.trim_end_matches(['/', '\\']), std::path::MAIN_SEPARATOR)).collect()
            };
        }
        if targets.is_empty() {
            cx.err_line(&format!("{name}: brak operandu"));
            return 1;
        }
        let tolerant = p.has('p') || p.has('f');
        let mut code = 0;
        for t in targets {
            let path = self.resolve(&t);
            if path.is_dir() && tolerant {
                continue;
            }
            if path.exists() {
                cx.err_line(&format!("{name}: '{t}' już istnieje"));
                code = 1;
                continue;
            }
            if let Err(e) = fs::create_dir_all(&path) {
                cx.err_line(&format!("{name}: nie można utworzyć '{t}': {e}"));
                code = 1;
            }
        }
        code
    }

    fn cmd_new_item(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &NEWITEM_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut base = p.val('P').map(|s| s.to_string()).or_else(|| p.pos.first().cloned());
        if let Some(n) = p.val('N') {
            base = Some(match base {
                Some(b) => format!("{}{}{n}", b.trim_end_matches(['/', '\\']), std::path::MAIN_SEPARATOR),
                None => n.to_string(),
            });
        }
        let Some(target) = base else {
            cx.err_line(&format!("{name}: brak parametru -Path"));
            return 1;
        };
        let kind = p.val('t').unwrap_or("file").to_ascii_lowercase();
        let path = self.resolve(&target);
        let force = p.has('f');
        let is_dir = matches!(kind.as_str(), "directory" | "dir" | "d" | "folder");
        if !is_dir && !matches!(kind.as_str(), "file" | "f") {
            cx.err_line(&format!("{name}: nieobsługiwany typ elementu '{kind}' (użyj File lub Directory)"));
            return 1;
        }
        if path.exists() && !(force && is_dir && path.is_dir()) && !(force && !is_dir && path.is_file()) {
            cx.err_line(&format!("{name}: element '{target}' już istnieje"));
            return 1;
        }
        let res = if is_dir {
            fs::create_dir_all(&path)
        } else {
            if force {
                if let Some(par) = path.parent() {
                    let _ = fs::create_dir_all(par);
                }
            }
            fs::write(&path, p.val('v').unwrap_or("").as_bytes())
        };
        match res {
            Ok(()) => 0,
            Err(e) => {
                cx.err_line(&format!("{name}: {target}: {e}"));
                1
            }
        }
    }

    fn cmd_touch(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &TOUCH_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        if p.pos.is_empty() {
            cx.err_line(&format!("{name}: brak operandu"));
            return 1;
        }
        let mut code = 0;
        for t in &p.pos {
            let path = self.resolve(t);
            if path.is_dir() {
                if let Ok(f) = fs::File::open(&path) {
                    let _ = f.set_modified(SystemTime::now());
                }
                continue;
            }
            if !path.exists() && p.has('c') {
                continue;
            }
            let r = fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|f| f.set_modified(SystemTime::now()));
            if let Err(e) = r {
                cx.err_line(&format!("{name}: {t}: {e}"));
                code = 1;
            }
        }
        code
    }

    fn cmd_rm(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &RM_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let recurse = p.has('r');
        let force = p.has('f');
        let mut targets = p.pos.clone();
        targets.extend(p.vals('p'));
        if targets.is_empty() {
            cx.err_line(&format!("{name}: brak operandu"));
            return 1;
        }
        let cwd = self.cwd();
        let mut code = 0;
        for t in targets {
            if self.cancelled() {
                break;
            }
            let path = self.resolve(&t);
            let md = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) => {
                    if force && e.kind() == std::io::ErrorKind::NotFound {
                        continue;
                    }
                    cx.err_line(&format!("{name}: nie można usunąć '{t}': {e}"));
                    code = 1;
                    continue;
                }
            };
            let canon = canon_loose(&path);
            if canon.parent().is_none() {
                cx.err_line(&format!("{name}: odmowa usunięcia katalogu głównego '{t}'"));
                code = 1;
                continue;
            }
            let is_real_dir = md.is_dir() && !md.file_type().is_symlink();
            if is_real_dir {
                if cwd.starts_with(&canon) {
                    cx.err_line(&format!("{name}: nie można usunąć bieżącego katalogu ani jego przodka: '{t}'"));
                    code = 1;
                    continue;
                }
                let r = if recurse { fs::remove_dir_all(&path) } else { fs::remove_dir(&path) };
                if let Err(e) = r {
                    let hint = if !recurse { tr(" (dla niepustego katalogu użyj -r)") } else { String::new() };
                    cx.err_line(&format!("{name}: nie można usunąć '{t}': {e}{hint}"));
                    code = 1;
                }
            } else {
                let mut r = fs::remove_file(&path);
                if r.is_err() && md.file_type().is_symlink() {
                    r = fs::remove_dir(&path);
                }
                if r.is_err() && force {
                    if let Ok(m) = fs::metadata(&path) {
                        let mut perm = m.permissions();
                        #[allow(clippy::permissions_set_readonly_false)]
                        perm.set_readonly(false);
                        let _ = fs::set_permissions(&path, perm);
                        r = fs::remove_file(&path);
                    }
                }
                if let Err(e) = r {
                    cx.err_line(&format!("{name}: nie można usunąć '{t}': {e}"));
                    code = 1;
                }
            }
        }
        code
    }

    fn split_src_dest(&self, name: &str, p: &Parsed, cx: &mut Cx) -> Option<(Vec<String>, String)> {
        let mut srcs = p.pos.clone();
        srcs.extend(p.vals('p'));
        let dest = if let Some(d) = p.val('d') {
            d.to_string()
        } else if srcs.len() >= 2 {
            srcs.pop().unwrap_or_default()
        } else {
            cx.err_line(&format!("{name}: brak miejsca docelowego (użyj: {name} źródło cel)"));
            return None;
        };
        if srcs.is_empty() {
            cx.err_line(&format!("{name}: brak źródła"));
            return None;
        }
        Some((srcs, dest))
    }

    fn cmd_cp(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &CP_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let Some((srcs, dest)) = self.split_src_dest(name, &p, cx) else { return 1 };
        let dest_path = self.resolve(&dest);
        let dest_is_dir = dest_path.is_dir();
        if srcs.len() > 1 && !dest_is_dir {
            cx.err_line(&format!("{name}: cel '{dest}' musi być istniejącym katalogiem"));
            return 1;
        }
        let mut code = 0;
        for s in &srcs {
            if self.cancelled() {
                break;
            }
            let sp = self.resolve(s);
            let md = match fs::metadata(&sp) {
                Ok(m) => m,
                Err(e) => {
                    cx.err_line(&format!("{name}: nie można odczytać '{s}': {e}"));
                    code = 1;
                    continue;
                }
            };
            let sp_c = canon_loose(&sp);
            let target = if dest_is_dir {
                match sp_c.file_name() {
                    Some(n) => dest_path.join(n),
                    None => {
                        cx.err_line(&format!("{name}: nieprawidłowa ścieżka '{s}'"));
                        code = 1;
                        continue;
                    }
                }
            } else {
                dest_path.clone()
            };
            let r = if md.is_dir() {
                if !p.has('r') {
                    cx.err_line(&format!("{name}: '{s}' jest katalogiem (użyj -r)"));
                    code = 1;
                    continue;
                }
                if canon_loose(&target).starts_with(&sp_c) {
                    cx.err_line(&format!("{name}: nie można skopiować katalogu '{s}' do jego wnętrza"));
                    code = 1;
                    continue;
                }
                copy_recursive(&sp, &target, &self.cancel)
            } else {
                fs::copy(&sp, &target).map(|_| ())
            };
            if let Err(e) = r {
                cx.err_line(&format!("{name}: nie można skopiować '{s}': {e}"));
                code = 1;
            }
        }
        code
    }

    fn cmd_mv(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &MV_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let Some((srcs, dest)) = self.split_src_dest(name, &p, cx) else { return 1 };
        let is_rename = matches!(name, "ren" | "rni" | "rename-item");
        let dest_path = self.resolve(&dest);
        let dest_is_dir = !is_rename && dest_path.is_dir();
        if srcs.len() > 1 && !dest_is_dir {
            cx.err_line(&format!("{name}: cel '{dest}' musi być istniejącym katalogiem"));
            return 1;
        }
        let mut code = 0;
        for s in &srcs {
            let sp = self.resolve(s);
            if fs::symlink_metadata(&sp).is_err() {
                cx.err_line(&format!("{name}: nie znaleziono '{s}'"));
                code = 1;
                continue;
            }
            let sp_c = canon_loose(&sp);
            let target = if dest_is_dir {
                match sp_c.file_name() {
                    Some(n) => dest_path.join(n),
                    None => {
                        cx.err_line(&format!("{name}: nieprawidłowa ścieżka '{s}'"));
                        code = 1;
                        continue;
                    }
                }
            } else if is_rename && !dest.contains('/') && !dest.contains('\\') {
                sp_c.parent().map(|par| par.join(&dest)).unwrap_or_else(|| dest_path.clone())
            } else {
                dest_path.clone()
            };
            if sp.is_dir() && canon_loose(&target).starts_with(&sp_c) {
                cx.err_line(&format!("{name}: nie można przenieść katalogu '{s}' do jego wnętrza"));
                code = 1;
                continue;
            }
            if let Err(first) = fs::rename(&sp, &target) {
                let r = if sp.is_dir() {
                    copy_recursive(&sp, &target, &self.cancel).and_then(|_| fs::remove_dir_all(&sp))
                } else {
                    fs::copy(&sp, &target).and_then(|_| fs::remove_file(&sp))
                };
                if r.is_err() {
                    cx.err_line(&format!("{name}: nie można przenieść '{s}': {first}"));
                    code = 1;
                }
            }
        }
        code
    }

    fn cmd_which(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &WHICH_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        if p.pos.is_empty() {
            cx.err_line(&format!("{name}: brak operandu"));
            return 1;
        }
        let (cwd, path_var, pathext, home) = {
            let st = lock(&self.st);
            (
                st.cwd.clone(),
                st.env_get("PATH").unwrap_or_default(),
                st.env_get("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_string()),
                st.home(),
            )
        };
        let mut code = 0;
        for n in &p.pos {
            let mut found = false;
            if canon_builtin(&n.to_lowercase()).is_some() {
                cx.out_str(&format!("{}\n", tr(&format!("{n}: polecenie wbudowane"))));
                found = true;
            }
            if let Some(path) = find_executable(n, &cwd, &path_var, &pathext, &home) {
                cx.out_str(&format!("{}\n", path.display()));
                found = true;
            }
            if !found {
                cx.err_line(&format!("{name}: nie znaleziono '{n}'"));
                code = 1;
            }
        }
        code
    }

    fn cmd_env(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let st = lock(&self.st);
        if name == "printenv" && !args.is_empty() {
            let mut code = 0;
            for a in args {
                match st.env_get(a) {
                    Some(v) => cx.out_str(&format!("{v}\n")),
                    None => code = 1,
                }
            }
            return code;
        }
        let mut list = st.env.clone();
        list.sort_by_key(|(k, _)| k.to_lowercase());
        let mut s = String::new();
        for (k, v) in list {
            s.push_str(&format!("{k}={v}\n"));
        }
        cx.out_str(&s);
        0
    }

    fn cmd_set(&self, args: &[String], cx: &mut Cx) -> i32 {
        if args.is_empty() {
            return self.cmd_env("env", &[], cx);
        }
        if args.len() == 1 {
            if let Some((k, v)) = args[0].split_once('=') {
                if k.is_empty() {
                    cx.err_line("set: nieprawidłowa nazwa zmiennej");
                    return 1;
                }
                let mut st = lock(&self.st);
                if v.is_empty() {
                    st.env_remove(k);
                } else {
                    st.env_set(k, v);
                }
                return 0;
            }
            let st = lock(&self.st);
            let mut list: Vec<&(String, String)> = st.env.iter().filter(|(k, _)| starts_with_names(k, &args[0])).collect();
            list.sort_by_key(|(k, _)| k.to_lowercase());
            let mut s = String::new();
            for (k, v) in list {
                s.push_str(&format!("{k}={v}\n"));
            }
            cx.out_str(&s);
            return 0;
        }
        // Set-Variable nazwa wartość
        let mut st = lock(&self.st);
        st.vars.insert(args[0].trim_start_matches('$').to_ascii_lowercase(), args[1..].join(" "));
        0
    }

    fn cmd_export(&self, args: &[String], cx: &mut Cx) -> i32 {
        if args.is_empty() {
            return self.cmd_env("env", &[], cx);
        }
        let mut code = 0;
        for a in args {
            let mut st = lock(&self.st);
            match a.split_once('=') {
                Some((k, v)) if !k.is_empty() => st.env_set(k, v),
                Some(_) => {
                    cx.err_line("export: nieprawidłowa nazwa zmiennej");
                    code = 1;
                }
                None => {
                    if let Some(v) = st.vars.get(&a.to_ascii_lowercase()).cloned() {
                        st.env_set(a, &v);
                    }
                }
            }
        }
        code
    }

    fn cmd_history(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &HISTORY_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut st = lock(&self.st);
        if p.has('c') {
            st.history.clear();
            return 0;
        }
        let mut s = String::new();
        for (i, h) in st.history.iter().enumerate() {
            s.push_str(&format!("{:>5}  {h}\n", i + 1));
        }
        cx.out_str(&s);
        0
    }

    fn cmd_date(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &DATE_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let fmt = p
            .val('F')
            .map(|s| s.to_string())
            .or_else(|| p.pos.iter().find_map(|a| a.strip_prefix('+').map(|s| s.to_string())))
            .unwrap_or_else(|| "%Y-%m-%d %H:%M:%S".to_string());
        use std::fmt::Write as _;
        let mut s = String::new();
        if write!(s, "{}", chrono::Local::now().format(&fmt)).is_err() {
            cx.err_line(&format!("{name}: nieprawidłowy format daty '{fmt}' (składnia strftime, np. %Y-%m-%d)"));
            return 1;
        }
        cx.out_str(&format!("{s}\n"));
        0
    }

    fn cmd_sleep(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &SLEEP_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut total_ms: f64 = 0.0;
        let mut any = false;
        let mut push = |s: &str, mult: f64, cx: &mut Cx| -> bool {
            match s.replace(',', ".").parse::<f64>() {
                Ok(v) if v >= 0.0 && v.is_finite() => {
                    total_ms += v * mult;
                    any = true;
                    true
                }
                _ => {
                    cx.err_line(&format!("{name}: nieprawidłowy czas: '{s}'"));
                    false
                }
            }
        };
        for s in p.vals('s') {
            if !push(&s, 1000.0, cx) {
                return 1;
            }
        }
        for s in p.vals('m') {
            if !push(&s, 1.0, cx) {
                return 1;
            }
        }
        if let Some(s) = p.pos.first() {
            if !push(s, 1000.0, cx) {
                return 1;
            }
        }
        if !any {
            cx.err_line(&format!("{name}: podaj czas (np. {name} 2)"));
            return 1;
        }
        let end = std::time::Instant::now() + Duration::from_millis(total_ms as u64);
        while std::time::Instant::now() < end {
            if self.cancelled() {
                return 130;
            }
            thread::sleep(Duration::from_millis(15));
        }
        0
    }

    fn collect_files(&self, path: &Path, out: &mut Vec<PathBuf>) {
        if self.cancelled() || out.len() > 50_000 {
            return;
        }
        let Ok(rd) = fs::read_dir(path) else { return };
        let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        v.sort();
        for p in v {
            match fs::symlink_metadata(&p) {
                Ok(m) if m.is_dir() => self.collect_files(&p, out),
                Ok(m) if m.is_file() => out.push(p),
                _ => {}
            }
        }
    }

    fn cmd_grep(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &GREP_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let ps_style = matches!(name, "sls" | "select-string");
        let mut pats = p.vals('e');
        let mut files: Vec<String> = p.pos.clone();
        if pats.is_empty() {
            if files.is_empty() {
                cx.err_line(&format!("{name}: brak wzorca"));
                return 2;
            }
            pats.push(files.remove(0));
        }
        files.extend(p.vals('p'));
        let ci = if ps_style { !p.has('C') } else { p.has('i') };
        let invert = p.has('v');
        let mut pat = pats
            .iter()
            .map(|x| if p.has('F') { regex::escape(x) } else { x.clone() })
            .map(|x| if pats.len() > 1 { format!("(?:{x})") } else { x })
            .collect::<Vec<_>>()
            .join("|");
        if p.has('w') {
            pat = format!(r"\b(?:{pat})\b");
        }
        let re = match regex::RegexBuilder::new(&pat).case_insensitive(ci).build() {
            Ok(r) => r,
            Err(e) => {
                cx.err_line(&format!("{name}: nieprawidłowe wyrażenie regularne: {e}"));
                return 2;
            }
        };
        let mut code = 0;
        let mut sources: Vec<(String, String)> = Vec::new();
        if files.is_empty() {
            sources = self.read_sources(name, &[], cx, &mut code);
            if code != 0 {
                return code;
            }
        } else {
            for f in &files {
                let path = self.resolve(f);
                if path.is_dir() {
                    if p.has('r') {
                        let mut list = Vec::new();
                        self.collect_files(&path, &mut list);
                        for fp in list {
                            if let Ok(b) = fs::read(&fp) {
                                let shown = fp.strip_prefix(self.cwd()).map(|r| r.display().to_string()).unwrap_or_else(|_| fp.display().to_string());
                                sources.push((shown, decode_file_bytes(&b)));
                            }
                        }
                    } else {
                        cx.err_line(&format!("{name}: {f}: jest katalogiem (użyj -r)"));
                        code = 2;
                    }
                    continue;
                }
                match read_text_file(&path) {
                    Ok(t) => sources.push((f.clone(), t)),
                    Err(e) => {
                        cx.err_line(&format!("{name}: {f}: {e}"));
                        code = 2;
                    }
                }
            }
        }
        let multi = files.len() > 1 || p.has('r');
        let mut any = false;
        for (fname, text) in &sources {
            if self.cancelled() {
                return 130;
            }
            let mut count = 0usize;
            let mut buf = String::new();
            for (i, line) in text.lines().enumerate() {
                if re.is_match(line) != invert {
                    count += 1;
                    any = true;
                    if p.has('l') {
                        break;
                    }
                    if !p.has('c') {
                        if multi {
                            buf.push_str(fname);
                            buf.push(':');
                        }
                        if p.has('n') {
                            buf.push_str(&format!("{}:", i + 1));
                        }
                        buf.push_str(line);
                        buf.push('\n');
                    }
                }
            }
            if p.has('l') {
                if count > 0 {
                    buf.push_str(&format!("{fname}\n"));
                }
            } else if p.has('c') {
                buf = if multi { format!("{fname}:{count}\n") } else { format!("{count}\n") };
            }
            cx.out_str(&buf);
        }
        if code != 0 {
            code
        } else if any {
            0
        } else {
            1
        }
    }

    fn cmd_wc(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &WC_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let (l, w, c) = (p.has('l'), p.has('w'), p.has('c'));
        let all = !l && !w && !c;
        let mut code = 0;
        let srcs = self.read_sources(name, &p.pos, cx, &mut code);
        let mut total = (0usize, 0usize, 0usize);
        let fmt = |t: (usize, usize, usize), label: &str| -> String {
            let mut s = String::new();
            if all || l {
                s.push_str(&format!("{:>7} ", t.0));
            }
            if all || w {
                s.push_str(&format!("{:>7} ", t.1));
            }
            if all || c {
                s.push_str(&format!("{:>7} ", t.2));
            }
            format!("{}{}\n", s, if label == "-" { "" } else { label })
        };
        for (fname, text) in &srcs {
            let t = (text.matches('\n').count(), text.split_whitespace().count(), text.len());
            total = (total.0 + t.0, total.1 + t.1, total.2 + t.2);
            cx.out_str(&fmt(t, fname));
        }
        if srcs.len() > 1 {
            cx.out_str(&fmt(total, "razem"));
        }
        code
    }

    fn cmd_sort(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &SORT_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut code = 0;
        let srcs = self.read_sources(name, &p.pos, cx, &mut code);
        let mut lines: Vec<String> = srcs.iter().flat_map(|(_, t)| t.lines().map(|l| l.to_string()).collect::<Vec<_>>()).collect();
        let num = |s: &str| -> f64 {
            let t: String = s.trim_start().chars().take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+')).collect();
            t.parse::<f64>().unwrap_or(0.0)
        };
        if p.has('n') {
            lines.sort_by(|a, b| num(a).partial_cmp(&num(b)).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.cmp(b)));
        } else if p.has('C') {
            lines.sort();
        } else {
            lines.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
        }
        if p.has('r') {
            lines.reverse();
        }
        if p.has('u') {
            lines.dedup();
        }
        let mut s = String::new();
        for l in lines {
            s.push_str(&l);
            s.push('\n');
        }
        cx.out_str(&s);
        code
    }

    fn cmd_uniq(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &UNIQ_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut code = 0;
        let srcs = self.read_sources(name, &p.pos, cx, &mut code);
        let mut runs: Vec<(String, usize)> = Vec::new();
        for (_, t) in &srcs {
            for l in t.lines() {
                match runs.last_mut() {
                    Some((last, n)) if last == l => *n += 1,
                    _ => runs.push((l.to_string(), 1)),
                }
            }
        }
        let mut s = String::new();
        for (l, n) in runs {
            if p.has('c') {
                s.push_str(&format!("{n:>7} {l}\n"));
            } else {
                s.push_str(&format!("{l}\n"));
            }
        }
        cx.out_str(&s);
        code
    }

    fn cmd_tee(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &TEE_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut files = p.pos.clone();
        files.extend(p.vals('p'));
        let Some(data) = cx.input.take() else {
            cx.err_line(&format!("{name}: brak danych wejściowych (użyj potoku)"));
            return 2;
        };
        let mut code = 0;
        for f in &files {
            let path = self.resolve(f);
            let mut oo = fs::OpenOptions::new();
            oo.create(true).write(true);
            if p.has('a') {
                oo.append(true);
            } else {
                oo.truncate(true);
            }
            match oo.open(&path).and_then(|mut fh| fh.write_all(&data)) {
                Ok(()) => {}
                Err(e) => {
                    cx.err_line(&format!("{name}: {f}: {e}"));
                    code = 1;
                }
            }
        }
        cx.out_bytes(&data);
        code
    }
}


static TESTPATH_SPEC: Spec = Spec {
    flags: &[],
    vals: &[("path", 'p'), ("literalpath", 'p'), ("pathtype", 't')],
    shorts: &[],
    vshorts: &[],
    numeric: false,
};
static SPLITPATH_SPEC: Spec = Spec {
    flags: &[("parent", 'P'), ("leaf", 'l'), ("leafbase", 'b'), ("extension", 'e'), ("qualifier", 'q'), ("isabsolute", 'a'), ("resolve", 'r')],
    vals: &[("path", 'p'), ("literalpath", 'p')],
    shorts: &[],
    vshorts: &[],
    numeric: false,
};
static JOINPATH_SPEC: Spec = Spec {
    flags: &[],
    vals: &[("path", 'p'), ("childpath", 'c'), ("additionalchildpath", 'c')],
    shorts: &[],
    vshorts: &[],
    numeric: false,
};
static GETPROC_SPEC: Spec = Spec { flags: &[], vals: &[("name", 'n'), ("id", 'i')], shorts: &[], vshorts: &[], numeric: false };
static STOPPROC_SPEC: Spec = Spec {
    flags: &[("force", 'f'), ("passthru", 'x')],
    vals: &[("name", 'n'), ("id", 'i')],
    shorts: &[('f', 'f'), ('9', 'f')],
    vshorts: &[],
    numeric: true,
};
static WEB_SPEC: Spec = Spec {
    flags: &[("usebasicparsing", 'x'), ("includeheaders", 'i'), ("skipcertificatecheck", 'x'), ("allowunencryptedauthentication", 'x')],
    vals: &[
        ("uri", 'u'),
        ("method", 'm'),
        ("outfile", 'o'),
        ("body", 'b'),
        ("contenttype", 'c'),
        ("useragent", 'a'),
        ("timeoutsec", 't'),
        ("header", 'h'),
    ],
    shorts: &[('i', 'i')],
    vshorts: &[('H', 'h'), ('X', 'm'), ('o', 'o'), ('d', 'b')],
    numeric: false,
};
static MEASURE_SPEC: Spec = Spec {
    flags: &[("line", 'L'), ("word", 'W'), ("character", 'C'), ("sum", 'S'), ("average", 'A'), ("maximum", 'X'), ("minimum", 'N')],
    vals: &[("property", 'p')],
    shorts: &[],
    vshorts: &[],
    numeric: false,
};

struct Proc {
    pid: u32,
    name: String,
    mem_kb: u64,
}

#[cfg(windows)]
fn list_processes() -> Result<Vec<Proc>, String> {
    use std::os::windows::process::CommandExt;
    let out = Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| e.to_string())?;
    let mut d = Decoder::default();
    let mut text = d.feed(&out.stdout);
    text.push_str(&d.finish());
    let mut v = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.trim().trim_matches('"').split("\",\"").collect();
        if f.len() < 5 {
            continue;
        }
        let Ok(pid) = f[1].trim().parse::<u32>() else { continue };
        let name = f[0];
        let name = if name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") { &name[..name.len() - 4] } else { name };
        let mem_kb: u64 = f[4].chars().filter(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0);
        v.push(Proc { pid, name: name.to_string(), mem_kb });
    }
    Ok(v)
}

#[cfg(unix)]
fn list_processes() -> Result<Vec<Proc>, String> {
    let mut v = Vec::new();
    for e in fs::read_dir("/proc").map_err(|e| e.to_string())?.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let name = fs::read_to_string(e.path().join("comm")).unwrap_or_default().trim().to_string();
        if name.is_empty() {
            continue;
        }
        let pages: u64 = fs::read_to_string(e.path().join("statm"))
            .ok()
            .and_then(|s| s.split_whitespace().nth(1).and_then(|x| x.parse().ok()))
            .unwrap_or(0);
        v.push(Proc { pid, name, mem_kb: pages * 4 });
    }
    Ok(v)
}

#[cfg(not(any(unix, windows)))]
fn list_processes() -> Result<Vec<Proc>, String> {
    Err("unsupported platform".into())
}

#[cfg(unix)]
fn kill_pid(pid: u32) -> Result<(), String> {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // SAFETY: zwykłe wywołanie libc::kill dla jednego procesu.
    let r = unsafe { kill(pid as i32, 9) };
    if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error().to_string()) }
}

#[cfg(windows)]
fn kill_pid(pid: u32) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let out = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let mut d = Decoder::default();
    let mut msg = d.feed(&out.stderr);
    msg.push_str(&d.feed(&out.stdout));
    msg.push_str(&d.finish());
    Err(msg.trim().to_string())
}

#[cfg(not(any(unix, windows)))]
fn kill_pid(_pid: u32) -> Result<(), String> {
    Err("unsupported platform".into())
}

fn name_matches(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    glob_match(&p, &n, true)
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{v}") }
}

fn is_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

fn split_parent(p: &str) -> String {
    let t = p.trim_end_matches(is_sep);
    match t.rfind(is_sep) {
        Some(i) => {
            let par = &t[..i];
            let sepch = &t[i..=i];
            if par.is_empty() || par.ends_with(':') { format!("{par}{sepch}") } else { par.to_string() }
        }
        None => String::new(),
    }
}

fn split_leaf(p: &str) -> String {
    let t = p.trim_end_matches(is_sep);
    match t.rfind(is_sep) {
        Some(i) => t[i + 1..].to_string(),
        None => {
            let b = t.as_bytes();
            if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() { t[2..].to_string() } else { t.to_string() }
        }
    }
}

/// Wybiera adres proxy dla `url` na podstawie zmiennych sesji (HTTPS_PROXY, HTTP_PROXY, NO_PROXY).
fn proxy_for(url: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let https = url.starts_with("https://");
    let host_port = url.split("://").nth(1)?.split('/').next()?;
    let host_port = host_port.rsplit('@').next()?;
    let host = if host_port.starts_with('[') {
        host_port.split(']').next()?.trim_start_matches('[')
    } else {
        host_port.split(':').next()?
    }
    .to_ascii_lowercase();
    let mut no_proxy = String::from("localhost,127.0.0.1,::1");
    if let Some(n) = env("NO_PROXY").or_else(|| env("no_proxy")) {
        no_proxy.push(',');
        no_proxy.push_str(&n);
    }
    for entry in no_proxy.split(',').map(|e| e.trim().to_ascii_lowercase()).filter(|e| !e.is_empty()) {
        let e = entry.trim_start_matches("*.").trim_start_matches('.');
        if entry == "*" || host == e || host.ends_with(&format!(".{e}")) {
            return None;
        }
    }
    let names: &[&str] = if https { &["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] } else { &["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] };
    names.iter().find_map(|n| env(n)).filter(|v| !v.is_empty())
}

impl Inner {
    fn cmd_test_path(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &TESTPATH_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut targets = p.pos.clone();
        targets.extend(p.vals('p'));
        if targets.is_empty() {
            cx.err_line(&format!("{name}: brak parametru -Path"));
            return 1;
        }
        let kind = p.val('t').unwrap_or("Any").to_ascii_lowercase();
        if !matches!(kind.as_str(), "any" | "container" | "leaf") {
            cx.err_line(&format!("{name}: nieprawidłowy parametr -PathType '{}' (Any, Container lub Leaf)", p.val('t').unwrap_or("")));
            return 1;
        }
        let (cwd, home) = {
            let st = lock(&self.st);
            (st.cwd.clone(), st.home())
        };
        let mut all = true;
        for t in &targets {
            let matches: Vec<PathBuf> = if t.contains('*') || t.contains('?') {
                glob_expand(&cwd, &home, t).into_iter().map(|m| resolve_in(&cwd, &m, &home)).collect()
            } else {
                vec![resolve_in(&cwd, t, &home)]
            };
            let ok = matches.iter().any(|m| match fs::metadata(m) {
                Ok(md) => match kind.as_str() {
                    "container" => md.is_dir(),
                    "leaf" => !md.is_dir(),
                    _ => true,
                },
                Err(_) => false,
            });
            all &= ok;
            cx.out_str(if ok { "True\n" } else { "False\n" });
        }
        if all { 0 } else { 1 }
    }

    fn cmd_join_path(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &JOINPATH_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut parts: Vec<String> = p.vals('p');
        parts.extend(p.pos.iter().cloned());
        parts.extend(p.vals('c'));
        if parts.len() < 2 {
            cx.err_line(&format!("{name}: brak parametru -Path"));
            return 1;
        }
        let sep = std::path::MAIN_SEPARATOR;
        let mut acc = parts[0].clone();
        for next in &parts[1..] {
            let a = acc.trim_end_matches(is_sep).to_string();
            let b = next.trim_start_matches(is_sep);
            acc = format!("{a}{sep}{b}");
        }
        cx.out_str(&format!("{acc}\n"));
        0
    }

    fn cmd_split_path(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &SPLITPATH_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut targets = p.pos.clone();
        targets.extend(p.vals('p'));
        if targets.is_empty() {
            cx.err_line(&format!("{name}: brak parametru -Path"));
            return 1;
        }
        for t in &targets {
            let t = if p.has('r') { self.resolve(t).display().to_string() } else { t.clone() };
            let leaf = split_leaf(&t);
            let out = if p.has('a') {
                if Path::new(&t).is_absolute() { "True".to_string() } else { "False".to_string() }
            } else if p.has('q') {
                let b = t.as_bytes();
                if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() { t[..2].to_string() } else { String::new() }
            } else if p.has('l') {
                leaf
            } else if p.has('b') {
                match leaf.rfind('.') {
                    Some(i) if i > 0 => leaf[..i].to_string(),
                    _ => leaf,
                }
            } else if p.has('e') {
                match leaf.rfind('.') {
                    Some(i) if i > 0 => leaf[i..].to_string(),
                    _ => String::new(),
                }
            } else {
                split_parent(&t)
            };
            cx.out_str(&format!("{out}\n"));
        }
        0
    }

    fn cmd_get_process(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &GETPROC_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let procs = match list_processes() {
            Ok(v) => v,
            Err(e) => {
                cx.err_line(&format!("{name}: nie można pobrać listy procesów: {e}"));
                return 1;
            }
        };
        let mut names = p.pos.clone();
        names.extend(p.vals('n'));
        let ids: Vec<u32> = p.vals('i').iter().filter_map(|s| s.parse().ok()).collect();
        let mut code = 0;
        let mut shown: Vec<&Proc> = Vec::new();
        if names.is_empty() && ids.is_empty() {
            shown.extend(procs.iter());
        } else {
            for n in &names {
                let found: Vec<&Proc> = procs.iter().filter(|x| name_matches(n, &x.name)).collect();
                if found.is_empty() {
                    cx.err_line(&format!("{name}: nie można znaleźć procesu '{n}'"));
                    code = 1;
                }
                shown.extend(found);
            }
            for id in &ids {
                match procs.iter().find(|x| x.pid == *id) {
                    Some(x) => shown.push(x),
                    None => {
                        cx.err_line(&format!("{name}: nie można znaleźć procesu '{id}'"));
                        code = 1;
                    }
                }
            }
        }
        shown.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.pid.cmp(&b.pid)));
        shown.dedup_by_key(|x| x.pid);
        if !shown.is_empty() {
            let mut s = format!("\n{:>7} {:<28} {:>11}\n{:>7} {:<28} {:>11}\n", "Id", "ProcessName", "Memory(MB)", "--", "-----------", "----------");
            for x in shown {
                s.push_str(&format!("{:>7} {:<28} {:>11.1}\n", x.pid, x.name, x.mem_kb as f64 / 1024.0));
            }
            s.push('\n');
            cx.out_str(&s);
        }
        code
    }

    fn cmd_stop_process(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &STOPPROC_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut names: Vec<String> = p.vals('n');
        let mut ids: Vec<u32> = p.vals('i').iter().filter_map(|s| s.parse().ok()).collect();
        for a in &p.pos {
            match a.parse::<u32>() {
                Ok(n) => ids.push(n),
                Err(_) => names.push(a.clone()),
            }
        }
        if names.is_empty() && ids.is_empty() {
            cx.err_line(&format!("{name}: brak operandu"));
            return 1;
        }
        let procs = match list_processes() {
            Ok(v) => v,
            Err(e) => {
                cx.err_line(&format!("{name}: nie można pobrać listy procesów: {e}"));
                return 1;
            }
        };
        let mut targets: Vec<(u32, String)> = Vec::new();
        let mut code = 0;
        for n in &names {
            let found: Vec<&Proc> = procs.iter().filter(|x| name_matches(n, &x.name)).collect();
            if found.is_empty() {
                cx.err_line(&format!("{name}: nie można znaleźć procesu '{n}'"));
                code = 1;
            }
            targets.extend(found.into_iter().map(|x| (x.pid, x.name.clone())));
        }
        for id in ids {
            match procs.iter().find(|x| x.pid == id) {
                Some(x) => targets.push((x.pid, x.name.clone())),
                None => {
                    cx.err_line(&format!("{name}: nie można znaleźć procesu '{id}'"));
                    code = 1;
                }
            }
        }
        targets.sort();
        targets.dedup();
        let me = std::process::id();
        for (pid, pname) in targets {
            if pid == me {
                cx.err_line(&format!("{name}: odmowa zatrzymania procesu rterm ({pid})"));
                code = 1;
                continue;
            }
            if let Err(e) = kill_pid(pid) {
                cx.err_line(&format!("{name}: nie można zatrzymać procesu '{pname}' ({pid}): {e}"));
                code = 1;
            }
        }
        code
    }

    fn cmd_web(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &WEB_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let Some(mut url) = p.val('u').map(|s| s.to_string()).or_else(|| p.pos.first().cloned()) else {
            cx.err_line(&format!("{name}: brak parametru -Uri"));
            return 1;
        };
        if !url.contains("://") {
            url = format!("https://{url}");
        }
        let body = p.val('b').map(|s| s.to_string());
        let method = p
            .val('m')
            .map(|m| m.to_ascii_uppercase())
            .unwrap_or_else(|| if body.is_some() { "POST".to_string() } else { "GET".to_string() });
        let timeout = p.val('t').and_then(|s| s.parse::<u64>().ok()).filter(|&n| n > 0).unwrap_or(100);
        let mut builder = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(30))
            .timeout_read(Duration::from_secs(timeout))
            .timeout_write(Duration::from_secs(timeout))
            .user_agent(p.val('a').unwrap_or("rterm"));
        let proxy = {
            let st = lock(&self.st);
            proxy_for(&url, &|k| st.env_get(k))
        };
        if let Some(px) = proxy {
            if let Ok(px) = ureq::Proxy::new(px) {
                builder = builder.proxy(px);
            }
        }
        let agent = builder.build();
        let mut req = agent.request(&method, &url);
        for h in p.vals('h') {
            match h.split_once(':') {
                Some((k, v)) if !k.trim().is_empty() => req = req.set(k.trim(), v.trim()),
                _ => {
                    cx.err_line(&format!("{name}: nieprawidłowy nagłówek '{h}' (użyj 'Nazwa: wartość')"));
                    return 1;
                }
            }
        }
        if let Some(ct) = p.val('c') {
            req = req.set("Content-Type", ct);
        }
        let result = match &body {
            Some(b) => req.send_string(b),
            None => req.call(),
        };
        let resp = match result {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                cx.err_line(&format!("{name}: błąd HTTP {code} {}", r.status_text()));
                return 1;
            }
            Err(e) => {
                cx.err_line(&format!("{name}: błąd połączenia: {e}"));
                return 1;
            }
        };
        if p.has('i') {
            let mut s = format!("{} {}\n", resp.status(), resp.status_text());
            for h in resp.headers_names() {
                if let Some(v) = resp.header(&h) {
                    s.push_str(&format!("{h}: {v}\n"));
                }
            }
            s.push('\n');
            cx.out_str(&s);
        }
        let mut out_file = match p.val('o') {
            Some(f) => match fs::File::create(self.resolve(f)) {
                Ok(fh) => Some((f.to_string(), fh)),
                Err(e) => {
                    cx.err_line(&format!("{name}: nie można zapisać '{f}': {e}"));
                    return 1;
                }
            },
            None => None,
        };
        let mut reader = resp.into_reader();
        let mut buf = [0u8; 16 * 1024];
        loop {
            if self.cancelled() {
                return 130;
            }
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => match &mut out_file {
                    Some((f, fh)) => {
                        if let Err(e) = fh.write_all(&buf[..n]) {
                            cx.err_line(&format!("{name}: nie można zapisać '{f}': {e}"));
                            return 1;
                        }
                    }
                    None => cx.out_bytes(&buf[..n]),
                },
                Err(e) => {
                    cx.err_line(&format!("{name}: błąd połączenia: {e}"));
                    return 1;
                }
            }
        }
        0
    }

    fn cmd_measure(&self, name: &str, args: &[String], cx: &mut Cx) -> i32 {
        let p = match parse_args(args, &MEASURE_SPEC) {
            Ok(p) => p,
            Err(e) => {
                cx.err_line(&format!("{name}: {e}"));
                return 2;
            }
        };
        let mut code = 0;
        let srcs = self.read_sources(name, &p.pos, cx, &mut code);
        if code != 0 && srcs.is_empty() {
            return code;
        }
        let text: String = srcs.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("");
        let lines: Vec<&str> = text.lines().collect();
        if p.has('L') || p.has('W') || p.has('C') {
            let mut s = String::new();
            if p.has('L') {
                s.push_str(&format!("Lines      : {}\n", lines.len()));
            }
            if p.has('W') {
                s.push_str(&format!("Words      : {}\n", text.split_whitespace().count()));
            }
            if p.has('C') {
                s.push_str(&format!("Characters : {}\n", text.chars().filter(|c| *c != '\n' && *c != '\r').count()));
            }
            cx.out_str(&format!("\n{s}\n"));
            return code;
        }
        let want_stats = p.has('S') || p.has('A') || p.has('X') || p.has('N');
        let mut nums: Vec<f64> = Vec::new();
        if want_stats {
            for l in lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
                match l.replace(',', ".").parse::<f64>() {
                    Ok(v) => nums.push(v),
                    Err(_) => {
                        cx.err_line(&format!("{name}: nie można zinterpretować '{l}' jako liczby"));
                        return 1;
                    }
                }
            }
        }
        let mut s = format!("Count    : {}\n", if want_stats { nums.len() } else { lines.len() });
        if want_stats {
            let sum: f64 = nums.iter().sum();
            if p.has('A') {
                let v = if nums.is_empty() { String::new() } else { fmt_num(sum / nums.len() as f64) };
                s.push_str(&format!("Average  : {v}\n"));
            }
            if p.has('S') {
                s.push_str(&format!("Sum      : {}\n", fmt_num(sum)));
            }
            if p.has('X') {
                let v = nums.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
                s.push_str(&format!("Maximum  : {}\n", if nums.is_empty() { String::new() } else { fmt_num(v) }));
            }
            if p.has('N') {
                let v = nums.iter().cloned().fold(f64::INFINITY, f64::min);
                s.push_str(&format!("Minimum  : {}\n", if nums.is_empty() { String::new() } else { fmt_num(v) }));
            }
        }
        cx.out_str(&format!("\n{s}\n"));
        code
    }
}

fn ls_header() -> String {
    format!("{:<5} {:<16} {:>12} {}\n{:<5} {:<16} {:>12} {}\n", "Mode", "LastWriteTime", "Length", "Name", "----", "-------------", "------", "----")
}

fn ls_row(name: &str, md: &fs::Metadata) -> String {
    let len = if md.is_dir() { String::new() } else { md.len().to_string() };
    format!("{:<5} {:<16} {:>12} {}\n", mode_str(md), fmt_time(md.modified().ok()), len, name)
}

// ---------------------------------------------------------------------------
// Uzupełnianie (Tab)
// ---------------------------------------------------------------------------

impl Inner {
    fn say_prompt(&self) {
        if !self.at_line_start.load(Ordering::SeqCst) {
            self.say("\n");
        }
        let p = lock(&self.st).prompt();
        self.say(&p);
    }

    fn process_line(&self, line: &str) -> bool {
        let t = line.trim();
        let mut exit = false;
        if !t.is_empty() {
            {
                let mut st = lock(&self.st);
                if st.history.last().map(|h| h != t).unwrap_or(true) {
                    st.history.push(t.to_string());
                    if st.history.len() > 1000 {
                        st.history.remove(0);
                    }
                }
            }
            exit = self.execute(t);
        }
        if !exit {
            self.say_prompt();
            // tekst wpisany w trakcie działania polecenia (type-ahead)
            let ed = lock(&self.editor);
            if !ed.buf.is_empty() {
                let typed: String = ed.buf.iter().collect();
                drop(ed);
                self.say(&typed);
            }
        }
        exit
    }

    /// Przerysowuje linię poleceń: prompt + zawartość bufora + pozycja kursora.
    fn draw_line(&self, ed: &Editor) {
        let prompt = lock(&self.st).prompt();
        let mut s = format!("\r\x1b[2K{prompt}");
        s.extend(ed.buf.iter());
        let back = ed.buf.len() - ed.pos;
        if back > 0 {
            s.push_str(&format!("\x1b[{back}D"));
        }
        self.say(&s);
    }

    /// Zwraca (nowa linia, lista opcji do wyświetlenia).
    fn complete(&self, line: &str) -> (String, Vec<String>) {
        let mut cmd_pos = true;
        let mut word_start = 0usize;
        let mut in_q: Option<char> = None;
        let mut token_has = false;
        for (i, c) in line.char_indices() {
            if let Some(q) = in_q {
                if c == q {
                    in_q = None;
                }
                continue;
            }
            match c {
                '"' | '\'' => {
                    in_q = Some(c);
                    token_has = true;
                }
                c if c.is_whitespace() => {
                    if token_has {
                        cmd_pos = false;
                        token_has = false;
                    }
                    word_start = i + c.len_utf8();
                }
                '|' | ';' | '&' => {
                    cmd_pos = true;
                    token_has = false;
                    word_start = i + 1;
                }
                _ => token_has = true,
            }
        }
        let head = &line[..word_start];
        let word = &line[word_start..];
        let (qchar, partial) = match word.chars().next() {
            Some(q @ ('"' | '\'')) => (Some(q), &word[1..]),
            _ => (None, word),
        };
        let sep = std::path::MAIN_SEPARATOR;
        let (cwd, home, path_var, pathext) = {
            let st = lock(&self.st);
            (
                st.cwd.clone(),
                st.home(),
                st.env_get("PATH").unwrap_or_default(),
                st.env_get("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_string()),
            )
        };
        let has_sep = partial.contains('/') || partial.contains('\\');
        let mut cands: Vec<(String, bool)> = Vec::new(); // (pełny tekst kandydata, czy katalog)
        if cmd_pos && !has_sep && !partial.starts_with('.') && !partial.starts_with('~') {
            for b in BUILTIN_NAMES {
                if starts_with_names(b, partial) {
                    cands.push((b.to_string(), false));
                }
            }
            for n in list_path_executables(&path_var, &pathext, partial) {
                cands.push((n, false));
            }
        } else {
            let cut = partial.rfind(['/', '\\']).map(|i| i + 1).unwrap_or(0);
            let (dir_part, prefix) = partial.split_at(cut);
            let dir = if dir_part.is_empty() { cwd.clone() } else { resolve_in(&cwd, dir_part, &home) };
            if let Ok(rd) = fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') && !prefix.starts_with('.') {
                        continue;
                    }
                    if !starts_with_names(&name, prefix) {
                        continue;
                    }
                    let is_dir = fs::metadata(e.path()).map(|m| m.is_dir()).unwrap_or(false);
                    cands.push((format!("{dir_part}{name}"), is_dir));
                }
            }
        }
        cands.sort_by_key(|(c, _)| c.to_lowercase());
        cands.dedup_by(|a, b| names_eq(&a.0, &b.0));
        if cands.is_empty() {
            return (line.to_string(), Vec::new());
        }
        let quote_needed = |s: &str| qchar.is_none() && s.chars().any(|c| c.is_whitespace() || c == '&' || c == ';' || c == '|' || c == '(' || c == ')');
        let build = |text: &str, finish_quote: bool| -> String {
            let mut s = String::from(head);
            if let Some(q) = qchar {
                s.push(q);
                s.push_str(text);
                if finish_quote {
                    s.push(q);
                }
            } else if quote_needed(text) {
                s.push('"');
                s.push_str(text);
                if finish_quote {
                    s.push('"');
                }
            } else {
                s.push_str(text);
            }
            s
        };
        if cands.len() == 1 {
            let (text, is_dir) = &cands[0];
            if *is_dir {
                let t = format!("{text}{sep}");
                return (build(&t, false), Vec::new());
            }
            let mut out = build(text, true);
            out.push(' ');
            return (out, Vec::new());
        }
        // wspólny prefiks
        let first: Vec<char> = cands[0].0.chars().collect();
        let mut common = first.len();
        for (c, _) in &cands[1..] {
            let cc: Vec<char> = c.chars().collect();
            let mut k = 0;
            while k < common && k < cc.len() && (first[k] == cc[k] || (cfg!(windows) && first[k].to_lowercase().eq(cc[k].to_lowercase()))) {
                k += 1;
            }
            common = k;
        }
        let common_text: String = first[..common].iter().collect();
        let new_line = if common_text.chars().count() > partial.chars().count() { build(&common_text, false) } else { line.to_string() };
        let shown: Vec<String> = cands
            .iter()
            .take(200)
            .map(|(c, d)| {
                let base = c.rsplit(['/', '\\']).next().unwrap_or(c);
                if *d { format!("{base}{sep}") } else { base.to_string() }
            })
            .collect();
        (new_line, shown)
    }
}

// ---------------------------------------------------------------------------
// Publiczny uchwyt sesji
// ---------------------------------------------------------------------------

enum Msg {
    Line(String, usize),
}

/// Sesja wbudowanej powłoki. Usunięcie uchwytu kończy wątek roboczy i ubija
/// aktualnie działający program.
pub struct Handle {
    inner: Arc<Inner>,
    tx: Mutex<Sender<Msg>>,
}

impl Handle {
    pub fn new(sink: Sink, on_exit: ExitCb) -> Handle {
        let at_line_start = Arc::new(AtomicBool::new(true));
        let wrapped: Sink = {
            let flag = at_line_start.clone();
            Arc::new(move |s: String| {
                if let Some(c) = s.chars().last() {
                    flag.store(c == '\n', Ordering::SeqCst);
                }
                sink(s)
            })
        };
        let inner = Arc::new(Inner {
            st: Mutex::new(ShellState::new()),
            sink: wrapped,
            cancel: AtomicBool::new(false),
            child_pid: AtomicU32::new(0),
            child_stdin: Mutex::new(None),
            epoch: AtomicUsize::new(0),
            pending: AtomicUsize::new(0),
            at_line_start,
            editor: Mutex::new(Editor::default()),
        });
        let (tx, rx) = mpsc::channel::<Msg>();
        if is_polish() {
            inner.say("rTERM Rust Shell\r\nWpisz 'help', aby zobaczyć dostępne polecenia.\r\n");
        } else {
            inner.say("rTERM Rust Shell\r\nType 'help' to see the available commands.\r\n");
        }
        inner.say_prompt();
        let worker = inner.clone();
        thread::spawn(move || {
            for msg in rx {
                let Msg::Line(line, ep) = msg;
                if ep != worker.epoch.load(Ordering::SeqCst) {
                    worker.pending.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                worker.cancel.store(false, Ordering::SeqCst);
                let exit = worker.process_line(&line);
                worker.pending.fetch_sub(1, Ordering::SeqCst);
                if exit {
                    on_exit();
                    break;
                }
            }
        });
        Handle { inner, tx: Mutex::new(tx) }
    }

    /// Surowe wejście z klawiatury (jak z terminala): znaki, `\r`/`\n` = Enter,
    /// `\x7f` = Backspace, `\t` = Tab, sekwencje ESC (strzałki, Home, End, Del),
    /// `\x03` = Ctrl+C, `\x04` = Ctrl+D. Linia jest edytowana i echo-wana tutaj.
    pub fn input(&self, data: &str) {
        let mut ed = lock(&self.inner.editor);
        for ch in data.chars() {
            if !ed.esc.is_empty() {
                ed.esc.push(ch);
                let n = ed.esc.chars().count();
                let done = if n == 2 {
                    ch != '[' && ch != 'O'
                } else if ed.esc.starts_with("\x1b[") {
                    ('@'..='~').contains(&ch)
                } else {
                    true
                };
                if done {
                    let seq = std::mem::take(&mut ed.esc);
                    self.on_seq(&mut ed, &seq);
                }
                continue;
            }
            if ch == '\x1b' {
                ed.esc.push(ch);
                continue;
            }
            self.on_char(&mut ed, ch);
        }
    }

    fn busy(&self) -> bool {
        self.inner.pending.load(Ordering::SeqCst) > 0
    }

    fn enter(&self, ed: &mut Editor) {
        self.inner.say("\r\n");
        let line: String = ed.buf.drain(..).collect();
        ed.pos = 0;
        ed.hist_idx = None;
        {
            let mut g = lock(&self.inner.child_stdin);
            if let Some(si) = g.as_mut() {
                let _ = si.write_all(format!("{line}\n").as_bytes());
                let _ = si.flush();
                return;
            }
        }
        self.inner.pending.fetch_add(1, Ordering::SeqCst);
        let ep = self.inner.epoch.load(Ordering::SeqCst);
        if lock(&self.tx).send(Msg::Line(line, ep)).is_err() {
            self.inner.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn on_char(&self, ed: &mut Editor, ch: char) {
        let inner = &self.inner;
        match ch {
            '\r' => {
                ed.last_cr = true;
                self.enter(ed);
                return;
            }
            '\n' => {
                if ed.last_cr {
                    ed.last_cr = false;
                } else {
                    self.enter(ed);
                }
                return;
            }
            _ => ed.last_cr = false,
        }
        let busy = self.busy();
        match ch {
            '\x03' => {
                ed.buf.clear();
                ed.pos = 0;
                ed.hist_idx = None;
                if busy {
                    self.interrupt();
                } else {
                    inner.say("^C\r\n");
                    inner.say_prompt();
                }
            }
            '\x04' => {
                *lock(&inner.child_stdin) = None;
            }
            '\x7f' | '\x08' => {
                if ed.pos > 0 {
                    let at_end = ed.pos == ed.buf.len();
                    ed.pos -= 1;
                    ed.buf.remove(ed.pos);
                    if busy || at_end {
                        inner.say("\x08 \x08");
                    } else {
                        inner.draw_line(ed);
                    }
                }
            }
            '\t' if !busy => self.tab_complete(ed),
            '\x0c' if !busy => {
                inner.say("\x1b[H\x1b[2J\x1b[3J");
                inner.draw_line(ed);
            }
            '\x01' if !busy => self.move_to(ed, 0),
            '\x05' if !busy => self.move_to(ed, ed.buf.len()),
            '\x02' if !busy => self.move_to(ed, ed.pos.saturating_sub(1)),
            '\x06' if !busy => self.move_to(ed, (ed.pos + 1).min(ed.buf.len())),
            '\x15' if !busy => {
                ed.buf.drain(..ed.pos);
                ed.pos = 0;
                inner.draw_line(ed);
            }
            '\x0b' if !busy => {
                ed.buf.truncate(ed.pos);
                inner.draw_line(ed);
            }
            '\x17' if !busy => {
                let mut start = ed.pos;
                while start > 0 && ed.buf[start - 1].is_whitespace() {
                    start -= 1;
                }
                while start > 0 && !ed.buf[start - 1].is_whitespace() {
                    start -= 1;
                }
                ed.buf.drain(start..ed.pos);
                ed.pos = start;
                inner.draw_line(ed);
            }
            c if c >= ' ' && c != '\x7f' => {
                let at_end = ed.pos == ed.buf.len();
                ed.buf.insert(ed.pos, c);
                ed.pos += 1;
                if busy || at_end {
                    inner.say(&c.to_string());
                } else {
                    inner.draw_line(ed);
                }
            }
            _ => {}
        }
    }

    fn move_to(&self, ed: &mut Editor, pos: usize) {
        ed.pos = pos.min(ed.buf.len());
        self.inner.draw_line(ed);
    }

    fn on_seq(&self, ed: &mut Editor, seq: &str) {
        if self.busy() {
            return;
        }
        let inner = &self.inner;
        match seq {
            "\x1b[A" | "\x1bOA" => {
                let n = lock(&inner.st).history.len();
                if n == 0 {
                    return;
                }
                let idx = match ed.hist_idx {
                    None => {
                        ed.saved = ed.buf.clone();
                        n - 1
                    }
                    Some(i) => i.saturating_sub(1),
                };
                ed.hist_idx = Some(idx);
                let line = lock(&inner.st).history.get(idx).cloned().unwrap_or_default();
                ed.buf = line.chars().collect();
                ed.pos = ed.buf.len();
                inner.draw_line(ed);
            }
            "\x1b[B" | "\x1bOB" => {
                if let Some(i) = ed.hist_idx {
                    let n = lock(&inner.st).history.len();
                    if i + 1 < n {
                        ed.hist_idx = Some(i + 1);
                        let line = lock(&inner.st).history.get(i + 1).cloned().unwrap_or_default();
                        ed.buf = line.chars().collect();
                    } else {
                        ed.hist_idx = None;
                        ed.buf = ed.saved.clone();
                    }
                    ed.pos = ed.buf.len();
                    inner.draw_line(ed);
                }
            }
            "\x1b[C" | "\x1bOC" => self.move_to(ed, (ed.pos + 1).min(ed.buf.len())),
            "\x1b[D" | "\x1bOD" => self.move_to(ed, ed.pos.saturating_sub(1)),
            "\x1b[H" | "\x1bOH" | "\x1b[1~" => self.move_to(ed, 0),
            "\x1b[F" | "\x1bOF" | "\x1b[4~" => self.move_to(ed, ed.buf.len()),
            "\x1b[3~" => {
                if ed.pos < ed.buf.len() {
                    ed.buf.remove(ed.pos);
                    inner.draw_line(ed);
                }
            }
            "\x1b[1;5C" => {
                let mut p = ed.pos;
                while p < ed.buf.len() && !ed.buf[p].is_whitespace() {
                    p += 1;
                }
                while p < ed.buf.len() && ed.buf[p].is_whitespace() {
                    p += 1;
                }
                self.move_to(ed, p);
            }
            "\x1b[1;5D" => {
                let mut p = ed.pos;
                while p > 0 && ed.buf[p - 1].is_whitespace() {
                    p -= 1;
                }
                while p > 0 && !ed.buf[p - 1].is_whitespace() {
                    p -= 1;
                }
                self.move_to(ed, p);
            }
            _ => {}
        }
    }

    fn tab_complete(&self, ed: &mut Editor) {
        let inner = &self.inner;
        ed.pos = ed.buf.len();
        let line: String = ed.buf.iter().collect();
        let (new_line, options) = inner.complete(&line);
        if !options.is_empty() {
            inner.say(&format!("\r\n{}\r\n", options.join("  ")));
        }
        if new_line != line {
            ed.buf = new_line.chars().collect();
            ed.pos = ed.buf.len();
        }
        inner.draw_line(ed);
    }

    /// Ctrl+C: przerywa działające polecenie i odrzuca zakolejkowane.
    pub fn interrupt(&self) {
        let i = &self.inner;
        if i.pending.load(Ordering::SeqCst) > 0 {
            i.epoch.fetch_add(1, Ordering::SeqCst);
            i.cancel.store(true, Ordering::SeqCst);
            let pid = i.child_pid.load(Ordering::SeqCst);
            if pid != 0 {
                kill_tree(pid);
            }
            *lock(&i.child_stdin) = None;
            i.say("^C\n");
        }
    }

    /// Uzupełnianie Tab: (nowa zawartość linii, opcje, prompt do ponownego wypisania).
    pub fn complete(&self, line: &str) -> (String, Vec<String>, String) {
        let (l, o) = self.inner.complete(line);
        let prompt = lock(&self.inner.st).prompt();
        (l, o, prompt)
    }

    #[allow(dead_code)]
    pub fn is_idle(&self) -> bool {
        self.inner.pending.load(Ordering::SeqCst) == 0
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let i = &self.inner;
        i.epoch.fetch_add(1, Ordering::SeqCst);
        i.cancel.store(true, Ordering::SeqCst);
        let pid = i.child_pid.load(Ordering::SeqCst);
        if pid != 0 {
            kill_tree(pid);
        }
    }
}

// ---------------------------------------------------------------------------
// Testy
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> (Handle, Arc<Mutex<String>>, Arc<AtomicBool>) {
        let out = Arc::new(Mutex::new(String::new()));
        let o2 = out.clone();
        let exited = Arc::new(AtomicBool::new(false));
        let e2 = exited.clone();
        let h = Handle::new(
            Arc::new(move |s| o2.lock().unwrap().push_str(&s)),
            Arc::new(move || e2.store(true, Ordering::SeqCst)),
        );
        (h, out, exited)
    }

    fn wait(h: &Handle) {
        let start = std::time::Instant::now();
        while !h.is_idle() {
            assert!(start.elapsed() < Duration::from_secs(20), "timeout");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Wykonuje linie i zwraca wyjście bez echa komend/promptów.
    fn run(lines: &[&str]) -> String {
        let (h, out, _) = session();
        wait(&h);
        out.lock().unwrap().clear();
        let mut res = String::new();
        for l in lines {
            h.input(&format!("{l}\n"));
            wait(&h);
            let mut o = out.lock().unwrap();
            let s = std::mem::take(&mut *o);
            // usuń echo (pierwsza linia) i końcowy prompt
            let body = s.split_once('\n').map(|x| x.1).unwrap_or("");
            let body = match body.rfind("PS ") {
                Some(i) if body[i..].ends_with("> ") => &body[..i],
                _ => body,
            };
            res.push_str(body);
        }
        res
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("rterm-test-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        canon_dir(&d).unwrap()
    }

    #[test]
    fn tokenizer_quotes_and_ops() {
        let t = tokenize(r#"echo 'a b' "c $x" d`e | grep x && ls; 2>&1 >> f"#).unwrap();
        assert!(t.contains(&Tok::Pipe));
        assert!(t.contains(&Tok::And));
        assert!(t.contains(&Tok::Semi));
        assert!(t.contains(&Tok::Dup { from: 2, to: 1 }));
        assert!(t.contains(&Tok::RedirOut { fd: 1, append: true }));
        assert!(tokenize("echo 'abc").is_err());
        assert!(tokenize("echo \"abc").is_err());
        assert!(parse(tokenize("a |").unwrap()).is_err());
        assert!(parse(tokenize("| a").unwrap()).is_err());
        assert!(parse(tokenize("a &&").unwrap()).is_err());
        assert_eq!(parse(tokenize(";;a;;").unwrap()).unwrap().len(), 1);
    }

    #[test]
    fn echo_quotes_vars() {
        let o = run(&[
            "echo 'a  b' \"c  d\"",
            "$env:FOO = 'bar'",
            "echo $env:FOO ${env:FOO} \"x$($env:FOO)y\"",
            "$n = 5",
            "echo $n $?",
            "echo `$notvar 'it''s' \"say \"\"hi\"\"\"",
            "echo",
        ]);
        assert_eq!(o, "a  b c  d\nbar bar xbary\n5 True\n$notvar it's say \"hi\"\n\n");
    }

    #[test]
    fn expression_statement_and_unset_var() {
        let o = run(&["$env:NOPE_X", "$env:FOO='1'", "$env:FOO", "$env:FOO=''", "$env:FOO"]);
        assert_eq!(o, "1\n");
    }

    #[test]
    fn file_commands_pipes_redirects() {
        let d = tmp();
        let ds = d.display().to_string();
        let o = run(&[
            &format!("cd '{ds}'"),
            "mkdir a/b",
            "echo hello > a/f.txt",
            "echo world >> a/f.txt",
            "cat a/f.txt",
            "cat a/f.txt | grep wor",
            "cat a/f.txt | wc -l",
            "cp a/f.txt a/g.txt",
            "mv a/g.txt a/b/",
            "ls -Name -R a",
            "rm a/f.txt",
            "cat a/f.txt",
            "echo $?",
        ]);
        assert!(o.contains("hello\nworld\n"), "{o}");
        assert!(o.contains("world\n"));
        assert!(o.contains("      2 \n") || o.contains("2"), "{o}");
        assert!(o.contains("f.txt\n") && o.contains("b/g.txt") || o.contains(&format!("b{}g.txt", std::path::MAIN_SEPARATOR)), "{o}");
        assert!(o.ends_with("False\n"), "{o}");
        assert!(!d.join("a/f.txt").exists());
        assert!(d.join("a/b/g.txt").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn globbing_and_cd_dash() {
        let d = tmp();
        fs::write(d.join("x1.txt"), "1\n").unwrap();
        fs::write(d.join("x2.txt"), "2\n").unwrap();
        fs::write(d.join("y.log"), "3\n").unwrap();
        fs::create_dir_all(d.join("sub")).unwrap();
        let ds = d.display().to_string();
        let o = run(&[&format!("cd '{ds}'"), "cat x*.txt", "cd sub", "cd -", "pwd", "ls -Name"]);
        assert!(o.starts_with("1\n2\n"), "{o}");
        assert!(o.contains(&format!("{ds}\n")), "{o}");
        assert!(o.contains("y.log\n"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn logic_operators() {
        let o = run(&["false && echo no", "true && echo yes", "false || echo alt", "true || echo no2", "echo a ; echo b"]);
        assert_eq!(o, "yes\nalt\na\nb\n");
    }

    #[test]
    fn subexpression_capture() {
        let o = run(&["echo \"pwd=$(pwd)\"", "echo $(echo hi there)"]);
        assert!(o.starts_with("pwd=/") || o.contains("pwd="), "{o}");
        assert!(o.ends_with("hi there\n"), "{o}");
    }

    #[cfg(unix)]
    #[test]
    fn external_commands_and_stderr() {
        let o = run(&["printf 'a\\nb\\n' | grep b", "sh -c 'echo out; echo err 1>&2'", "sh -c 'exit 3'", "echo $LASTEXITCODE", "nosuchcmd_xyz", "echo $?"]);
        assert!(o.contains("b\n"), "{o}");
        assert!(o.contains("out\n") && o.contains("err\n"), "{o}");
        assert!(o.contains("3\n"));
        assert!(o.contains("nie jest rozpoznawany") || o.contains("is not recognized"));
        assert!(o.ends_with("False\n"), "{o}");
    }

    #[cfg(unix)]
    #[test]
    fn stderr_redirect_dup() {
        let d = tmp();
        let ds = d.display().to_string();
        let o = run(&[&format!("cd '{ds}'"), "sh -c 'echo out; echo err 1>&2' 2>&1 | grep err", "sh -c 'echo gone 1>&2' 2> /dev/null", "sh -c 'echo e2 1>&2' 2> e.txt", "cat e.txt"]);
        assert!(o.contains("err\n"), "{o}");
        assert!(!o.contains("gone"), "{o}");
        assert!(o.contains("e2\n"), "{o}");
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn interactive_stdin_and_ctrl_c() {
        let (h, out, _) = session();
        wait(&h);
        out.lock().unwrap().clear();
        h.input("cat\n");
        thread::sleep(Duration::from_millis(300));
        // cat bez argumentów to builtin; użyj zewnętrznego
        h.input("\x03");
        wait(&h);
        out.lock().unwrap().clear();
        h.input("sleep 30\n");
        thread::sleep(Duration::from_millis(300));
        let t0 = std::time::Instant::now();
        h.input("\x03");
        wait(&h);
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert!(out.lock().unwrap().contains("^C"));
        out.lock().unwrap().clear();
        h.input("/bin/cat\n");
        thread::sleep(Duration::from_millis(300));
        h.input("hello\n");
        thread::sleep(Duration::from_millis(300));
        h.input("\x04");
        wait(&h);
        let o = out.lock().unwrap().clone();
        assert!(o.matches("hello").count() >= 2, "{o}");
    }

    #[test]
    fn sleep_builtin_cancel() {
        let (h, _out, _) = session();
        wait(&h);
        h.input("sleep 30\n");
        thread::sleep(Duration::from_millis(200));
        let t0 = std::time::Instant::now();
        h.interrupt();
        wait(&h);
        assert!(t0.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn exit_and_history() {
        let (h, out, exited) = session();
        wait(&h);
        h.input("echo one\nhistory\nexit\n");
        let start = std::time::Instant::now();
        while !exited.load(Ordering::SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(5));
        }
        assert!(out.lock().unwrap().contains("    1  echo one"));
    }

    #[test]
    fn grep_variants() {
        let d = tmp();
        fs::write(d.join("t.txt"), "Alpha\nbeta\nGamma\n").unwrap();
        let ds = d.display().to_string();
        let o = run(&[&format!("cd '{ds}'"), "grep -i alpha t.txt", "grep -c a t.txt", "sls GAMMA t.txt", "grep -vn beta t.txt", "grep zzz t.txt", "echo $?"]);
        assert!(o.contains("Alpha\n"), "{o}");
        assert!(o.contains("3\n"), "{o}");
        assert!(o.contains("Gamma\n"));
        assert!(o.contains("1:Alpha\n3:Gamma\n"), "{o}");
        assert!(o.ends_with("False\n"), "{o}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn rm_safety_and_errors() {
        let d = tmp();
        fs::create_dir_all(d.join("full")).unwrap();
        fs::write(d.join("full/x"), "x").unwrap();
        let ds = d.display().to_string();
        let o = run(&[&format!("cd '{ds}'"), "rm full", "rm -r full", "rm -f nothere", "rm nothere", "rm -WhatIf full", "cd full", "rm ..\\full"]);
        assert!(o.contains("użyj -r") || o.contains("use -r") || o.contains("not empty") || o.contains("niepustego"), "{o}");
        assert!(!d.join("full").exists() || cfg!(windows));
        assert!(o.contains("nieznany parametr") || o.contains("unknown parameter"), "{o}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn completion() {
        let d = tmp();
        fs::create_dir_all(d.join("Documents")).unwrap();
        fs::write(d.join("My File.txt"), "").unwrap();
        fs::write(d.join("notes.md"), "").unwrap();
        let (h, _o, _) = session();
        wait(&h);
        h.input(&format!("cd '{}'\n", d.display()));
        wait(&h);
        let (l, opts, _) = h.complete("cat not");
        assert_eq!(l, "cat notes.md ");
        assert!(opts.is_empty());
        let (l, _, _) = h.complete("cd Doc");
        assert!(l.starts_with("cd Documents"), "{l}");
        let (l, _, _) = h.complete("cat My");
        assert_eq!(l, "cat \"My File.txt\" ");
        let (l, opts, _) = h.complete("ec");
        assert!(l.starts_with("echo"), "{l}");
        assert!(opts.is_empty());
        let (_, opts, _) = h.complete("cat ");
        assert!(opts.len() >= 3, "{opts:?}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn decoder_splits_utf8() {
        let mut d = Decoder::default();
        let bytes = "zażółć".as_bytes();
        let mut s = String::new();
        for b in bytes {
            s.push_str(&d.feed(&[*b]));
        }
        s.push_str(&d.finish());
        assert_eq!(s, "zażółć");
    }

    #[test]
    fn help_and_which() {
        let o = run(&["help", "which ls", "which"]);
        assert!(o.contains("rTERM"), "{o}");
        assert!(o.contains("polecenie wbudowane") || o.contains("builtin command"));
    }

    #[test]
    fn touch_new_item_mkdir() {
        let d = tmp();
        let ds = d.display().to_string();
        let o = run(&[&format!("cd '{ds}'"), "touch a.txt", "new-item -ItemType Directory -Name dd", "ni f.txt -Value hello", "cat f.txt", "ls -Name"]);
        assert!(o.contains("hello\n"), "{o}");
        assert!(o.contains("a.txt\n") && o.contains("dd\n"), "{o}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn line_editor_keys() {
        let (h, out, _) = session();
        wait(&h);
        // backspace
        h.input("echoo\x7f hi\r");
        wait(&h);
        assert!(out.lock().unwrap().contains("hi\n"), "{}", out.lock().unwrap());
        out.lock().unwrap().clear();
        // historia: strzałka w górę ponawia poprzednie polecenie
        h.input("\x1b[A\r");
        wait(&h);
        assert!(out.lock().unwrap().contains("hi\n"), "{}", out.lock().unwrap());
        out.lock().unwrap().clear();
        // kursor w lewo i wstawianie: "echo ac" -> "echo abc"
        h.input("echo ac\x1b[Db\r");
        wait(&h);
        assert!(out.lock().unwrap().contains("abc\n"), "{}", out.lock().unwrap());
        out.lock().unwrap().clear();
        // Delete i Home
        h.input("xecho zz\x1b[H\x1b[3~\r");
        wait(&h);
        assert!(out.lock().unwrap().contains("zz\n"), "{}", out.lock().unwrap());
        out.lock().unwrap().clear();
        // Ctrl+C na pustym promptcie
        h.input("abc\x03");
        thread::sleep(Duration::from_millis(50));
        assert!(out.lock().unwrap().contains("^C\r\n"));
        out.lock().unwrap().clear();
        h.input("echo ok\r");
        wait(&h);
        assert!(out.lock().unwrap().contains("ok\n"));
    }

    #[test]
    fn tab_completes_inline() {
        let d = tmp();
        fs::write(d.join("zzunique_file.txt"), "hello\n").unwrap();
        let (h, out, _) = session();
        wait(&h);
        h.input(&format!("cd '{}'\r", d.display()));
        wait(&h);
        out.lock().unwrap().clear();
        h.input("cat zzun\t\r");
        wait(&h);
        assert!(out.lock().unwrap().contains("hello\n"), "{}", out.lock().unwrap());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn message_translation() {
        set_lang("en");
        assert_eq!(tr("ls: nie można uzyskać dostępu do 'x': No such file"), "ls: cannot access 'x': No such file");
        assert_eq!(tr("cd: nie znaleziono katalogu: /tmp/a"), "cd: directory not found: /tmp/a");
        assert_eq!(tr("cd: '/x' nie jest katalogiem"), "cd: '/x' is not a directory");
        assert_eq!(
            tr("foo: Termin 'foo' nie jest rozpoznawany jako nazwa polecenia, funkcji, pliku skryptu lub programu wykonywalnego."),
            "foo: The term 'foo' is not recognized as the name of a cmdlet, function, script file, or executable program."
        );
        let hint = tr(" (dla niepustego katalogu użyj -r)");
        assert_eq!(tr(&format!("rm: nie można usunąć 'd': boom{hint}")), "rm: cannot remove 'd': boom (use -r for a non-empty directory)");
        assert_eq!(tr("nieznana wiadomość"), "nieznana wiadomość");
        set_lang("pl-PL");
        assert_eq!(tr("cd: brak poprzedniego katalogu"), "cd: brak poprzedniego katalogu");
        set_lang("en");
        let o = run(&["cd /definitely/not/here", "help"]);
        assert!(o.contains("directory not found"), "{o}");
        assert!(o.contains("built-in shell"), "{o}");
    }

    #[test]
    fn path_commands() {
        let d = tmp();
        fs::write(d.join("a.txt"), "x").unwrap();
        fs::create_dir_all(d.join("sub")).unwrap();
        let ds = d.display().to_string();
        let sep = std::path::MAIN_SEPARATOR;
        let o = run(&[
            &format!("cd '{ds}'"),
            "test-path a.txt",
            "test-path nope.txt",
            "test-path sub -PathType Container",
            "test-path sub -PathType Leaf",
            "test-path *.txt",
            "test-path nope.txt || echo missing",
            "join-path /tmp 'a b' c.txt",
            "join-path C:\\x\\ \\y",
            "split-path /usr/lib/file.tar.gz",
            "split-path /usr/lib/file.tar.gz -Leaf",
            "split-path /usr/lib/file.tar.gz -Extension",
            "split-path /usr/lib/file.tar.gz -LeafBase",
            "split-path C:\\dir\\f.txt -Qualifier",
            "split-path C:\\dir\\f.txt",
            "split-path /top",
            "split-path rel/x -IsAbsolute",
        ]);
        let lines: Vec<&str> = o.lines().collect();
        assert_eq!(&lines[..5], ["True", "False", "True", "False", "True"], "{o}");
        assert_eq!(lines[5], "False");
        assert_eq!(lines[6], "missing");
        assert_eq!(lines[7], format!("/tmp{sep}a b{sep}c.txt"));
        assert_eq!(lines[8], format!("C:\\x{sep}y"));
        assert_eq!(lines[9], "/usr/lib");
        assert_eq!(lines[10], "file.tar.gz");
        assert_eq!(lines[11], ".gz");
        assert_eq!(lines[12], "file.tar");
        assert_eq!(lines[13], "C:");
        assert_eq!(lines[14], "C:\\dir");
        assert_eq!(lines[15], "/");
        assert_eq!(lines[16], "False");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn measure_object() {
        let d = tmp();
        fs::write(d.join("n.txt"), "1\n2\n3\n4.5\n").unwrap();
        fs::write(d.join("t.txt"), "one two\nthree\n").unwrap();
        let ds = d.display().to_string();
        let o = run(&[
            &format!("cd '{ds}'"),
            "cat n.txt | measure-object",
            "cat n.txt | measure -Sum -Average -Maximum -Minimum",
            "cat t.txt | measure-object -Line -Word -Character",
            "echo abc | measure -Sum",
        ]);
        assert!(o.contains("Count    : 4"), "{o}");
        assert!(o.contains("Sum      : 10.5"), "{o}");
        assert!(o.contains("Average  : 2.625"), "{o}");
        assert!(o.contains("Maximum  : 4.5"), "{o}");
        assert!(o.contains("Minimum  : 1"), "{o}");
        assert!(o.contains("Lines      : 2") && o.contains("Words      : 3") && o.contains("Characters : 12"), "{o}");
        assert!(o.contains("abc"), "{o}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn process_commands() {
        let me = std::process::id();
        let o = run(&[&format!("get-process -Id {me}"), "get-process definitely_no_such_process_xyz"]);
        assert!(o.contains("ProcessName"), "{o}");
        assert!(o.contains(&me.to_string()), "{o}");
        assert!(o.contains("definitely_no_such_process_xyz"), "{o}");
        // własny proces nie może zostać zatrzymany
        let o = run(&[&format!("stop-process -Id {me}")]);
        assert!(o.contains(&me.to_string()), "{o}");
        // zatrzymanie procesu potomnego
        #[cfg(unix)]
        {
            let mut child = Command::new("sleep").arg("60").spawn().unwrap();
            let pid = child.id();
            let o = run(&[&format!("stop-process -Id {pid}")]);
            assert!(o.trim().is_empty() || !o.contains("cannot"), "{o}");
            let start = std::time::Instant::now();
            loop {
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(5), "child still alive");
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    #[test]
    fn proxy_selection() {
        let env = |k: &str| match k {
            "HTTPS_PROXY" => Some("http://proxy:8080".to_string()),
            "NO_PROXY" => Some("internal.example.com,.corp".to_string()),
            _ => None,
        };
        assert_eq!(proxy_for("https://example.com/x", &env).as_deref(), Some("http://proxy:8080"));
        assert_eq!(proxy_for("http://example.com/x", &env), None);
        assert_eq!(proxy_for("https://localhost:3000/", &env), None);
        assert_eq!(proxy_for("https://a.internal.example.com/", &env), None);
        assert_eq!(proxy_for("https://x.corp/", &env), None);
    }

    #[test]
    fn web_requests_against_local_server() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap_or(0);
                let mut len = 0usize;
                let mut xcustom = String::new();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    let l = h.to_ascii_lowercase();
                    if let Some(v) = l.strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                    if let Some(v) = h.strip_prefix("X-Custom:") {
                        xcustom = v.trim().to_string();
                    }
                }
                let mut body = vec![0u8; len];
                let _ = std::io::Read::read_exact(&mut reader, &mut body);
                let (status, text) = if first.contains("/missing") {
                    ("404 Not Found", "nope".to_string())
                } else {
                    ("200 OK", format!("{} | custom={} | body={}", first.trim(), xcustom, String::from_utf8_lossy(&body)))
                };
                let resp = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{text}", text.len());
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let d = tmp();
        let ds = d.display().to_string();
        let base = format!("http://127.0.0.1:{port}");
        let o = run(&[
            &format!("cd '{ds}'"),
            &format!("iwr {base}/hello"),
            &format!("invoke-restmethod -Uri {base}/post -Method POST -Body 'a=1' -H 'X-Custom: yes'"),
            &format!("irm {base}/save -OutFile out.txt"),
            "cat out.txt",
            &format!("iwr {base}/missing"),
            &format!("iwr {base}/hello -i"),
            "iwr",
        ]);
        assert!(o.contains("GET /hello HTTP/1.1 | custom= | body="), "{o}");
        assert!(o.contains("POST /post HTTP/1.1 | custom=yes | body=a=1"), "{o}");
        assert!(o.contains("GET /save"), "{o}");
        assert!(o.contains("404") , "{o}");
        assert!(o.contains("200 OK") && o.contains("content-type: text/plain") || o.contains("Content-Type: text/plain"), "{o}");
        assert!(o.contains("-Uri") , "{o}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn clear_wipes_scrollback_too() {
        let (h, out, _) = session();
        wait(&h);
        out.lock().unwrap().clear();
        h.input("cls\r");
        wait(&h);
        assert!(out.lock().unwrap().contains("\x1b[2J") && out.lock().unwrap().contains("\x1b[3J"));
    }
}
