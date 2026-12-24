//! Prosty emulator terminala (podzbiór VT100/xterm) używany do wyświetlania
//! wyjścia powłok: kursor, kolory SGR, czyszczenie ekranu/linii, przewijanie,
//! ekran alternatywny, tytuł okna (OSC) oraz odpowiedzi na zapytania (CPR/DA).

use std::collections::VecDeque;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Color {
    #[default]
    Default,
    Idx(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub strike: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cell {
    pub ch: char,
    pub style: Style,
}

impl Cell {
    fn blank() -> Cell {
        Cell { ch: ' ', style: Style::default() }
    }
}

/// Fragment linii o jednolitym stylu (jednostka renderowania).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Run {
    pub text: String,
    pub style: Style,
    pub cursor: bool,
}

pub type RunLine = Arc<Vec<Run>>;

type Line = Vec<Cell>;

fn to_runs(line: &[Cell], cursor_col: Option<usize>) -> Vec<Run> {
    let mut end = line.len();
    // obetnij końcowe puste komórki o domyślnym stylu
    while end > 0 && line[end - 1].ch == ' ' && line[end - 1].style == Style::default() {
        end -= 1;
    }
    if let Some(c) = cursor_col {
        end = end.max(c + 1);
    }
    let mut runs: Vec<Run> = Vec::new();
    for i in 0..end {
        let cell = line.get(i).copied().unwrap_or_else(Cell::blank);
        if Some(i) == cursor_col {
            runs.push(Run { text: cell.ch.to_string(), style: cell.style, cursor: true });
            continue;
        }
        match runs.last_mut() {
            Some(last) if !last.cursor && last.style == cell.style => last.text.push(cell.ch),
            _ => runs.push(Run { text: cell.ch.to_string(), style: cell.style, cursor: false }),
        }
    }
    runs
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PState {
    Ground,
    Esc,
    EscSkip,
    Csi,
    Osc,
    OscEsc,
}

struct SavedMain {
    grid: Vec<Line>,
    r: usize,
    c: usize,
    style: Style,
}

pub struct Screen {
    pub cols: usize,
    pub rows: usize,
    grid: Vec<Line>,
    main_saved: Option<SavedMain>,
    sb: VecDeque<RunLine>,
    sb_first: u64,
    max_sb: usize,
    r: usize,
    c: usize,
    wrap_pending: bool,
    style: Style,
    saved_cursor: (usize, usize, Style),
    top: usize,
    bot: usize,
    pub cursor_visible: bool,
    alt: bool,
    st: PState,
    csi: String,
    osc: String,
    responses: Vec<String>,
    title: Option<String>,
}

impl Screen {
    pub fn new(cols: usize, rows: usize, max_scrollback: usize) -> Screen {
        let cols = cols.max(2);
        let rows = rows.max(2);
        Screen {
            cols,
            rows,
            grid: vec![Vec::new(); rows],
            main_saved: None,
            sb: VecDeque::new(),
            sb_first: 0,
            max_sb: max_scrollback,
            r: 0,
            c: 0,
            wrap_pending: false,
            style: Style::default(),
            saved_cursor: (0, 0, Style::default()),
            top: 0,
            bot: rows - 1,
            cursor_visible: true,
            alt: false,
            st: PState::Ground,
            csi: String::new(),
            osc: String::new(),
            responses: Vec::new(),
            title: None,
        }
    }

    pub fn set_max_scrollback(&mut self, n: usize) {
        self.max_sb = n;
        self.trim_sb();
    }

    pub fn is_alt(&self) -> bool {
        self.alt
    }

    pub fn cursor_row(&self) -> usize {
        self.r
    }

    /// Numer linii kursora liczony od początku historii.
    pub fn cursor_line(&self) -> usize {
        self.sb.len() + self.r
    }

    /// Odpowiedzi, które trzeba odesłać do procesu (np. pozycja kursora).
    pub fn take_responses(&mut self) -> Vec<String> {
        std::mem::take(&mut self.responses)
    }

    pub fn take_title(&mut self) -> Option<String> {
        self.title.take()
    }

    /// Znacznik zmiany historii (do wykrywania, czy trzeba odświeżyć listę).
    pub fn sb_stamp(&self) -> u64 {
        self.sb_first * 1_000_003 + self.sb.len() as u64
    }

    pub fn scrollback_entries(&self) -> Vec<(u64, RunLine)> {
        self.sb.iter().enumerate().map(|(i, l)| (self.sb_first + i as u64, l.clone())).collect()
    }

    pub fn viewport(&self, show_cursor: bool) -> Vec<Vec<Run>> {
        let mut out = Vec::with_capacity(self.rows);
        for (ri, line) in self.grid.iter().enumerate() {
            let cur = if show_cursor && self.cursor_visible && ri == self.r { Some(self.c.min(self.cols - 1)) } else { None };
            out.push(to_runs(line, cur));
        }
        out
    }

    /// Cała zawartość jako zwykły tekst (do testów i kopiowania).
    #[allow(dead_code)]
    pub fn text(&self) -> String {
        let mut s = String::new();
        for l in &self.sb {
            for r in l.iter() {
                s.push_str(&r.text);
            }
            s.push('\n');
        }
        for l in &self.grid {
            let t: String = to_runs(l, None).iter().map(|r| r.text.as_str()).collect();
            s.push_str(&t);
            s.push('\n');
        }
        s
    }

    fn trim_sb(&mut self) {
        while self.sb.len() > self.max_sb {
            self.sb.pop_front();
            self.sb_first += 1;
        }
    }

    fn push_sb(&mut self, line: Line) {
        self.sb.push_back(Arc::new(to_runs(&line, None)));
        self.trim_sb();
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(2);
        let rows = rows.max(2);
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.cols = cols;
        while self.grid.len() < rows {
            self.grid.push(Vec::new());
        }
        while self.grid.len() > rows {
            if self.r > 0 && !self.alt {
                let l = self.grid.remove(0);
                self.push_sb(l);
                self.r -= 1;
            } else {
                self.grid.pop();
            }
        }
        if let Some(m) = &mut self.main_saved {
            m.grid.resize(rows, Vec::new());
            m.r = m.r.min(rows - 1);
            m.c = m.c.min(cols - 1);
        }
        self.rows = rows;
        self.top = 0;
        self.bot = rows - 1;
        self.r = self.r.min(rows - 1);
        self.c = self.c.min(cols - 1);
        self.wrap_pending = false;
    }

    pub fn feed(&mut self, data: &str) {
        for ch in data.chars() {
            self.step(ch);
        }
    }

    fn step(&mut self, ch: char) {
        match self.st {
            PState::Ground => self.ground(ch),
            PState::Esc => self.esc(ch),
            PState::EscSkip => self.st = PState::Ground,
            PState::Csi => {
                if ('\x40'..='\x7e').contains(&ch) {
                    let params = std::mem::take(&mut self.csi);
                    self.st = PState::Ground;
                    self.dispatch_csi(&params, ch);
                } else if ch == '\x1b' {
                    self.csi.clear();
                    self.st = PState::Esc;
                } else if ch >= ' ' {
                    self.csi.push(ch);
                    if self.csi.len() > 128 {
                        self.csi.clear();
                        self.st = PState::Ground;
                    }
                }
            }
            PState::Osc => match ch {
                '\x07' => self.finish_osc(),
                '\x1b' => self.st = PState::OscEsc,
                c => {
                    if self.osc.len() < 4096 {
                        self.osc.push(c)
                    }
                }
            },
            PState::OscEsc => {
                // ESC \ (ST) kończy OSC; inny znak też kończy
                self.finish_osc();
            }
        }
    }

    fn finish_osc(&mut self) {
        let s = std::mem::take(&mut self.osc);
        self.st = PState::Ground;
        if let Some((code, rest)) = s.split_once(';') {
            if code == "0" || code == "2" {
                self.title = Some(rest.to_string());
            }
        }
    }

    fn ground(&mut self, ch: char) {
        match ch {
            '\x1b' => self.st = PState::Esc,
            '\n' | '\x0b' | '\x0c' => {
                self.c = 0;
                self.wrap_pending = false;
                self.index();
            }
            '\r' => {
                self.c = 0;
                self.wrap_pending = false;
            }
            '\x08' => {
                self.wrap_pending = false;
                self.c = self.c.saturating_sub(1);
            }
            '\t' => {
                self.wrap_pending = false;
                self.c = (((self.c / 8) + 1) * 8).min(self.cols - 1);
            }
            c if c < ' ' || c == '\x7f' => {}
            c => self.put_char(c),
        }
    }

    fn esc(&mut self, ch: char) {
        self.st = PState::Ground;
        match ch {
            '[' => {
                self.csi.clear();
                self.st = PState::Csi;
            }
            ']' => {
                self.osc.clear();
                self.st = PState::Osc;
            }
            '(' | ')' | '*' | '+' | '#' | '%' | ' ' => self.st = PState::EscSkip,
            '7' => self.saved_cursor = (self.r, self.c, self.style),
            '8' => {
                let (r, c, s) = self.saved_cursor;
                self.r = r.min(self.rows - 1);
                self.c = c.min(self.cols - 1);
                self.style = s;
                self.wrap_pending = false;
            }
            'M' => self.reverse_index(),
            'D' => self.index(),
            'E' => {
                self.c = 0;
                self.index();
            }
            'c' => {
                let (cols, rows, sb) = (self.cols, self.rows, self.max_sb);
                *self = Screen::new(cols, rows, sb);
            }
            '\x1b' => self.st = PState::Esc,
            _ => {}
        }
    }

    fn index(&mut self) {
        if self.r == self.bot {
            self.scroll_up(1);
        } else if self.r + 1 < self.rows {
            self.r += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.r == self.top {
            self.scroll_down(1);
        } else if self.r > 0 {
            self.r -= 1;
        }
    }

    fn scroll_up(&mut self, n: usize) {
        for _ in 0..n {
            let line = self.grid.remove(self.top);
            if !self.alt && self.top == 0 {
                self.push_sb(line);
            }
            self.grid.insert(self.bot, Vec::new());
        }
    }

    fn scroll_down(&mut self, n: usize) {
        for _ in 0..n {
            self.grid.remove(self.bot);
            self.grid.insert(self.top, Vec::new());
        }
    }

    fn put_char(&mut self, ch: char) {
        if self.wrap_pending {
            self.c = 0;
            self.wrap_pending = false;
            self.index();
        }
        let cell = Cell { ch, style: self.style };
        let c = self.c;
        let line = &mut self.grid[self.r];
        while line.len() < c {
            line.push(Cell::blank());
        }
        if line.len() == c {
            line.push(cell);
        } else {
            line[c] = cell;
        }
        if self.c + 1 >= self.cols {
            self.wrap_pending = true;
        } else {
            self.c += 1;
        }
    }

    fn dispatch_csi(&mut self, raw: &str, fin: char) {
        let private = raw.chars().next().filter(|c| "?<>=!".contains(*c));
        let body: String = raw.chars().filter(|c| c.is_ascii_digit() || *c == ';' || *c == ':').collect();
        let nums: Vec<u32> = if body.is_empty() {
            Vec::new()
        } else {
            body.split([';', ':']).map(|p| p.parse::<u32>().unwrap_or(0)).collect()
        };
        let p = |i: usize, default: usize| -> usize {
            match nums.get(i) {
                Some(&v) if v > 0 => v as usize,
                _ => default,
            }
        };
        if private.is_some() {
            if (fin == 'h' || fin == 'l') && private == Some('?') {
                let on = fin == 'h';
                for &n in &nums {
                    match n {
                        25 => self.cursor_visible = on,
                        47 | 1047 | 1049 => self.set_alt(on),
                        _ => {}
                    }
                }
            }
            return;
        }
        self.wrap_pending = false;
        match fin {
            'A' => self.r = self.r.saturating_sub(p(0, 1)),
            'B' | 'e' => self.r = (self.r + p(0, 1)).min(self.rows - 1),
            'C' | 'a' => self.c = (self.c + p(0, 1)).min(self.cols - 1),
            'D' => self.c = self.c.saturating_sub(p(0, 1)),
            'E' => {
                self.r = (self.r + p(0, 1)).min(self.rows - 1);
                self.c = 0;
            }
            'F' => {
                self.r = self.r.saturating_sub(p(0, 1));
                self.c = 0;
            }
            'G' | '`' => self.c = (p(0, 1) - 1).min(self.cols - 1),
            'H' | 'f' => {
                self.r = (p(0, 1) - 1).min(self.rows - 1);
                self.c = (p(1, 1) - 1).min(self.cols - 1);
            }
            'd' => self.r = (p(0, 1) - 1).min(self.rows - 1),
            'J' => match nums.first().copied().unwrap_or(0) {
                0 => {
                    self.grid[self.r].truncate(self.c);
                    for i in self.r + 1..self.rows {
                        self.grid[i].clear();
                    }
                }
                1 => {
                    for i in 0..self.r {
                        self.grid[i].clear();
                    }
                    self.erase_line_to(self.r, self.c);
                }
                2 => {
                    for l in &mut self.grid {
                        l.clear();
                    }
                }
                3 => {
                    for l in &mut self.grid {
                        l.clear();
                    }
                    self.sb_first += self.sb.len() as u64;
                    self.sb.clear();
                }
                _ => {}
            },
            'K' => match nums.first().copied().unwrap_or(0) {
                0 => self.grid[self.r].truncate(self.c),
                1 => self.erase_line_to(self.r, self.c),
                2 => self.grid[self.r].clear(),
                _ => {}
            },
            'L' => {
                if self.r >= self.top && self.r <= self.bot {
                    for _ in 0..p(0, 1).min(self.rows) {
                        self.grid.remove(self.bot);
                        self.grid.insert(self.r, Vec::new());
                    }
                }
            }
            'M' => {
                if self.r >= self.top && self.r <= self.bot {
                    for _ in 0..p(0, 1).min(self.rows) {
                        self.grid.remove(self.r);
                        self.grid.insert(self.bot, Vec::new());
                    }
                }
            }
            '@' => {
                let n = p(0, 1);
                let c = self.c;
                let cols = self.cols;
                let line = &mut self.grid[self.r];
                while line.len() < c {
                    line.push(Cell::blank());
                }
                for _ in 0..n {
                    line.insert(c, Cell::blank());
                }
                line.truncate(cols);
            }
            'P' => {
                let n = p(0, 1);
                let c = self.c;
                let line = &mut self.grid[self.r];
                if c < line.len() {
                    let end = (c + n).min(line.len());
                    line.drain(c..end);
                }
            }
            'X' => {
                let n = p(0, 1);
                let c = self.c;
                let line = &mut self.grid[self.r];
                for i in c..c + n {
                    if i < line.len() {
                        line[i] = Cell::blank();
                    }
                }
            }
            'S' => self.scroll_up(p(0, 1).min(self.rows)),
            'T' => self.scroll_down(p(0, 1).min(self.rows)),
            'm' => self.sgr(&nums),
            'r' => {
                let t = p(0, 1) - 1;
                let b = if nums.get(1).copied().unwrap_or(0) == 0 { self.rows - 1 } else { p(1, self.rows) - 1 };
                if t < b && b < self.rows {
                    self.top = t;
                    self.bot = b;
                    self.r = 0;
                    self.c = 0;
                }
            }
            's' => self.saved_cursor = (self.r, self.c, self.style),
            'u' => {
                let (r, c, s) = self.saved_cursor;
                self.r = r.min(self.rows - 1);
                self.c = c.min(self.cols - 1);
                self.style = s;
            }
            'n' => match nums.first().copied().unwrap_or(0) {
                5 => self.responses.push("\x1b[0n".to_string()),
                6 => self.responses.push(format!("\x1b[{};{}R", self.r + 1, self.c + 1)),
                _ => {}
            },
            'c' => {
                if nums.first().copied().unwrap_or(0) == 0 {
                    self.responses.push("\x1b[?1;2c".to_string());
                }
            }
            _ => {}
        }
    }

    fn erase_line_to(&mut self, r: usize, c: usize) {
        let line = &mut self.grid[r];
        if line.len() <= c {
            line.clear();
        } else {
            for cell in line.iter_mut().take(c + 1) {
                *cell = Cell::blank();
            }
        }
    }

    fn set_alt(&mut self, on: bool) {
        if on && !self.alt {
            let saved = SavedMain {
                grid: std::mem::replace(&mut self.grid, vec![Vec::new(); self.rows]),
                r: self.r,
                c: self.c,
                style: self.style,
            };
            self.main_saved = Some(saved);
            self.alt = true;
            self.r = 0;
            self.c = 0;
            self.top = 0;
            self.bot = self.rows - 1;
        } else if !on && self.alt {
            if let Some(m) = self.main_saved.take() {
                self.grid = m.grid;
                self.grid.resize(self.rows, Vec::new());
                self.r = m.r.min(self.rows - 1);
                self.c = m.c.min(self.cols - 1);
                self.style = m.style;
            }
            self.alt = false;
            self.top = 0;
            self.bot = self.rows - 1;
        }
    }

    fn sgr(&mut self, nums: &[u32]) {
        if nums.is_empty() {
            self.style = Style::default();
            return;
        }
        let mut i = 0;
        while i < nums.len() {
            let n = nums[i];
            match n {
                0 => self.style = Style::default(),
                1 => self.style.bold = true,
                2 => self.style.dim = true,
                3 => self.style.italic = true,
                4 => self.style.underline = true,
                7 => self.style.inverse = true,
                9 => self.style.strike = true,
                22 => {
                    self.style.bold = false;
                    self.style.dim = false;
                }
                23 => self.style.italic = false,
                24 => self.style.underline = false,
                27 => self.style.inverse = false,
                29 => self.style.strike = false,
                30..=37 => self.style.fg = Color::Idx((n - 30) as u8),
                39 => self.style.fg = Color::Default,
                40..=47 => self.style.bg = Color::Idx((n - 40) as u8),
                49 => self.style.bg = Color::Default,
                90..=97 => self.style.fg = Color::Idx((n - 90 + 8) as u8),
                100..=107 => self.style.bg = Color::Idx((n - 100 + 8) as u8),
                38 | 48 => {
                    let target_fg = n == 38;
                    let color = match nums.get(i + 1) {
                        Some(5) => {
                            let c = nums.get(i + 2).copied().unwrap_or(0).min(255) as u8;
                            i += 2;
                            Some(Color::Idx(c))
                        }
                        Some(2) => {
                            let g = |k: usize| nums.get(i + k).copied().unwrap_or(0).min(255) as u8;
                            let c = Color::Rgb(g(2), g(3), g(4));
                            i += 4;
                            Some(c)
                        }
                        _ => None,
                    };
                    if let Some(c) = color {
                        if target_fg {
                            self.style.fg = c;
                        } else {
                            self.style.bg = c;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen_text(s: &Screen) -> Vec<String> {
        s.text().lines().map(|l| l.to_string()).collect()
    }

    #[test]
    fn basic_text_and_newlines() {
        let mut s = Screen::new(20, 5, 100);
        s.feed("hello\r\nworld\nthird");
        let t = screen_text(&s);
        assert_eq!(&t[..3], ["hello", "world", "third"]);
    }

    #[test]
    fn carriage_return_overwrites_and_erase() {
        let mut s = Screen::new(20, 3, 100);
        s.feed("abcdef\rXY\x1b[K");
        assert_eq!(screen_text(&s)[0], "XY");
        s.feed("\r\n12345\x1b[3D\x1b[1K");
        assert_eq!(screen_text(&s)[1].trim_start(), "45");
    }

    #[test]
    fn cursor_positioning_and_clear() {
        let mut s = Screen::new(20, 5, 100);
        s.feed("\x1b[3;5Hx\x1b[1;1Hy");
        let t = screen_text(&s);
        assert_eq!(t[0], "y");
        assert_eq!(t[2], "    x");
        s.feed("\x1b[2J\x1b[H");
        assert!(screen_text(&s).iter().all(|l| l.is_empty()));
    }

    #[test]
    fn wraps_and_scrolls_into_scrollback() {
        let mut s = Screen::new(5, 2, 100);
        s.feed("abcdefgh\nzz\nyy");
        // wiersze: abcde / fgh / zz / yy -> 2 w historii
        assert_eq!(s.scrollback_entries().len(), 2);
        let t = screen_text(&s);
        assert_eq!(t[0], "abcde");
        assert_eq!(t[1], "fgh");
        assert_eq!(t[2], "zz");
        assert_eq!(t[3], "yy");
    }

    #[test]
    fn scrollback_limit() {
        let mut s = Screen::new(10, 2, 3);
        for i in 0..20 {
            s.feed(&format!("l{i}\r\n"));
        }
        assert_eq!(s.scrollback_entries().len(), 3);
        assert!(s.scrollback_entries()[0].0 > 0);
    }

    #[test]
    fn sgr_colors() {
        let mut s = Screen::new(30, 2, 10);
        s.feed("\x1b[31mred\x1b[0m \x1b[1;38;5;200mx\x1b[48;2;1;2;3my\x1b[0mz");
        let v = s.viewport(false);
        let runs = &v[0];
        assert_eq!(runs[0].text, "red");
        assert_eq!(runs[0].style.fg, Color::Idx(1));
        let x = runs.iter().find(|r| r.text == "x").unwrap();
        assert_eq!(x.style.fg, Color::Idx(200));
        assert!(x.style.bold);
        let y = runs.iter().find(|r| r.text == "y").unwrap();
        assert_eq!(y.style.bg, Color::Rgb(1, 2, 3));
        assert_eq!(runs.last().unwrap().style, Style::default());
    }

    #[test]
    fn title_and_responses() {
        let mut s = Screen::new(20, 3, 10);
        s.feed("\x1b]0;Moj tytul\x07abc\x1b[6n\x1b[c");
        assert_eq!(s.take_title().as_deref(), Some("Moj tytul"));
        assert_eq!(s.take_responses(), vec!["\x1b[1;4R".to_string(), "\x1b[?1;2c".to_string()]);
        s.feed("\x1b]2;inny\x1b\\");
        assert_eq!(s.take_title().as_deref(), Some("inny"));
    }

    #[test]
    fn alt_screen_restores_main() {
        let mut s = Screen::new(20, 3, 10);
        s.feed("main");
        s.feed("\x1b[?1049hALT");
        assert!(s.text().contains("ALT"));
        s.feed("\x1b[?1049l");
        let t = s.text();
        assert!(t.contains("main") && !t.contains("ALT"));
    }

    #[test]
    fn cursor_run_and_visibility() {
        let mut s = Screen::new(10, 2, 10);
        s.feed("ab");
        let v = s.viewport(true);
        assert!(v[0].iter().any(|r| r.cursor));
        s.feed("\x1b[?25l");
        assert!(!s.viewport(true)[0].iter().any(|r| r.cursor));
    }

    #[test]
    fn insert_delete_chars_and_lines() {
        let mut s = Screen::new(10, 4, 10);
        s.feed("abcdef\x1b[1;3H\x1b[2P");
        assert_eq!(screen_text(&s)[0], "abef");
        s.feed("\x1b[1;3H\x1b[2@");
        assert_eq!(screen_text(&s)[0], "ab  ef");
        s.feed("\x1b[1;1H\x1b[L");
        assert_eq!(screen_text(&s)[0], "");
        assert_eq!(screen_text(&s)[1], "ab  ef");
    }

    #[test]
    fn resize_keeps_content() {
        let mut s = Screen::new(10, 4, 10);
        s.feed("a\r\nb\r\nc\r\nd\r\ne");
        s.resize(10, 2);
        assert!(s.text().contains('a') && s.text().contains('e'));
        s.resize(20, 6);
        assert_eq!(s.rows, 6);
    }
}
