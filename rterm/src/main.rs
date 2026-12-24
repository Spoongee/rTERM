mod i18n;
mod screen;
mod settings;
mod themes;

use leptos::prelude::*;
use leptos::{ev, html};
use screen::{Run, RunLine, Screen, Style};
use serde::{Deserialize, Serialize};
use settings::*;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use i18n::LANGS;
use themes::{builtin_themes, color_css, find_theme, theme_vars, Theme, CUSTOM_THEME};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::KeyboardEvent;

// ---------------------------------------------------------------------------
// Most do Tauri
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct CreateArgs {
    shell: Option<String>,
    cols: u16,
    rows: u16,
    lang: String,
}

#[derive(Serialize)]
struct LangArgs {
    lang: String,
}

#[derive(Serialize)]
struct WriteArgs {
    id: String,
    data: String,
}

#[derive(Serialize)]
struct IdArgs {
    id: String,
}

#[derive(Serialize)]
struct ResizeArgs {
    id: String,
    cols: u16,
    rows: u16,
}

#[derive(Clone, Deserialize)]
struct PtyOutput {
    id: String,
    data: String,
}

fn log_err(msg: &str) {
    web_sys::console::error_1(&JsValue::from_str(msg));
}

async fn tauri_invoke(cmd: &str, args: JsValue) -> Result<JsValue, String> {
    let win = web_sys::window().ok_or("brak window")?;
    let tauri = js_sys::Reflect::get(&win, &"__TAURI__".into()).map_err(|_| "brak __TAURI__")?;
    let core = js_sys::Reflect::get(&tauri, &"core".into()).map_err(|_| "brak core")?;
    let invoke_val = js_sys::Reflect::get(&core, &"invoke".into()).map_err(|_| "brak invoke")?;
    let invoke_fn: js_sys::Function = invoke_val.dyn_into().map_err(|_| "invoke nie jest funkcją")?;
    let promise = invoke_fn.call2(&core, &JsValue::from_str(cmd), &args).map_err(|e| format!("{e:?}"))?;
    let promise: js_sys::Promise = promise.dyn_into().map_err(|_| "brak Promise")?;
    JsFuture::from(promise).await.map_err(|e| e.as_string().unwrap_or_else(|| format!("{e:?}")))
}

async fn tauri_listen(event: &str, cb: &js_sys::Function) {
    let Some(win) = web_sys::window() else { return };
    let Ok(tauri) = js_sys::Reflect::get(&win, &"__TAURI__".into()) else { return };
    let Ok(ev_mod) = js_sys::Reflect::get(&tauri, &"event".into()) else { return };
    let Ok(listen_val) = js_sys::Reflect::get(&ev_mod, &"listen".into()) else { return };
    let Ok(listen_fn) = listen_val.dyn_into::<js_sys::Function>() else { return };
    if let Ok(p) = listen_fn.call2(&ev_mod, &JsValue::from_str(event), cb) {
        if let Ok(promise) = p.dyn_into::<js_sys::Promise>() {
            let _ = JsFuture::from(promise).await;
        }
    }
}

/// Zamyka okno aplikacji (Tauri 2: window.getCurrentWindow().close()).
async fn close_window() -> bool {
    let go = || -> Option<js_sys::Promise> {
        let win = web_sys::window()?;
        let tauri = js_sys::Reflect::get(&win, &"__TAURI__".into()).ok()?;
        let w = js_sys::Reflect::get(&tauri, &"window".into()).ok()?;
        let get = js_sys::Reflect::get(&w, &"getCurrentWindow".into()).ok()?.dyn_into::<js_sys::Function>().ok()?;
        let cur = get.call0(&w).ok()?;
        let close = js_sys::Reflect::get(&cur, &"close".into()).ok()?.dyn_into::<js_sys::Function>().ok()?;
        close.call0(&cur).ok()?.dyn_into::<js_sys::Promise>().ok()
    };
    match go() {
        Some(p) => JsFuture::from(p).await.is_ok(),
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Układ paneli
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Dir {
    /// Panele obok siebie (pionowy separator).
    Row,
    /// Panele jeden pod drugim (poziomy separator).
    Col,
}

#[derive(Clone)]
enum Node {
    Leaf(u32),
    Split { dir: Dir, ratio: RwSignal<f64>, a: Box<Node>, b: Box<Node> },
}

fn leaves(n: &Node) -> Vec<u32> {
    match n {
        Node::Leaf(k) => vec![*k],
        Node::Split { a, b, .. } => {
            let mut v = leaves(a);
            v.extend(leaves(b));
            v
        }
    }
}

fn split_leaf(n: &Node, target: u32, dir: Dir, new_key: u32) -> Node {
    match n {
        Node::Leaf(k) if *k == target => Node::Split {
            dir,
            ratio: RwSignal::new(0.5),
            a: Box::new(Node::Leaf(*k)),
            b: Box::new(Node::Leaf(new_key)),
        },
        Node::Leaf(k) => Node::Leaf(*k),
        Node::Split { dir: d, ratio, a, b } => Node::Split {
            dir: *d,
            ratio: *ratio,
            a: Box::new(split_leaf(a, target, dir, new_key)),
            b: Box::new(split_leaf(b, target, dir, new_key)),
        },
    }
}

/// Usuwa liść; None = to był jedyny liść.
fn remove_leaf(n: &Node, target: u32) -> Option<Node> {
    match n {
        Node::Leaf(k) => {
            if *k == target {
                None
            } else {
                Some(Node::Leaf(*k))
            }
        }
        Node::Split { dir, ratio, a, b } => {
            let na = remove_leaf(a, target);
            let nb = remove_leaf(b, target);
            match (na, nb) {
                (Some(x), Some(y)) => Some(Node::Split { dir: *dir, ratio: *ratio, a: Box::new(x), b: Box::new(y) }),
                (Some(x), None) => Some(x),
                (None, Some(y)) => Some(y),
                (None, None) => None,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Stan aplikacji
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Tab {
    id: u32,
    root: RwSignal<Node>,
    focus: RwSignal<u32>,
}

#[derive(Clone, Copy)]
struct Pane {
    key: u32,
    profile: StoredValue<String>,
    backend: RwSignal<Option<String>>,
    screen: StoredValue<Screen>,
    version: RwSignal<u64>,
    sb_stamp: RwSignal<u64>,
    title: RwSignal<String>,
    /// (licznik, kierunek): 0 = na dół, -1 = strona w górę, 1 = strona w dół
    scroll_cmd: RwSignal<(u32, i32)>,
    size: StoredValue<(usize, usize)>,
}

#[derive(Clone)]
struct Drag {
    ratio: RwSignal<f64>,
    dir: Dir,
    left: f64,
    top: f64,
    w: f64,
    h: f64,
}

#[derive(Clone, Copy)]
struct Term {
    settings: RwSignal<Settings>,
    tabs: RwSignal<Vec<Tab>>,
    active: RwSignal<Option<u32>>,
    panes: StoredValue<HashMap<u32, Pane>>,
    by_backend: StoredValue<HashMap<String, u32>>,
    early: StoredValue<HashMap<String, String>>,
    queue: StoredValue<Vec<(u32, String)>>,
    scheduled: StoredValue<bool>,
    next_id: StoredValue<u32>,
    drag: StoredValue<Option<Drag>>,
    show_settings: RwSignal<bool>,
    menu_open: RwSignal<bool>,
    sessions: RwSignal<BTreeMap<String, SavedSession>>,
}

fn navigator_language() -> String {
    web_sys::window().and_then(|w| w.navigator().language()).unwrap_or_default()
}

fn line_px(s: &Settings) -> f64 {
    (s.font_size as f64 * s.line_height as f64).round().max(8.0)
}

fn focus_dom_input() {
    if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
        if let Ok(Some(el)) = doc.query_selector(".pane.focused .term-input") {
            if let Ok(h) = el.dyn_into::<web_sys::HtmlElement>() {
                let _ = h.focus();
            }
        }
    }
}

fn schedule_focus() {
    set_timeout(focus_dom_input, Duration::from_millis(0));
}

fn selection_text() -> String {
    web_sys::window()
        .and_then(|w| w.get_selection().ok().flatten())
        .map(|s| String::from(s.to_string()))
        .unwrap_or_default()
}

fn copy_selection() -> bool {
    if selection_text().is_empty() {
        return false;
    }
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.dyn_into::<web_sys::HtmlDocument>().ok())
        .map(|d| d.exec_command("copy").unwrap_or(false))
        .unwrap_or(false)
}

impl Term {
    fn new() -> Term {
        let settings = load_settings();
        Term {
            settings: RwSignal::new(settings),
            tabs: RwSignal::new(Vec::new()),
            active: RwSignal::new(None),
            panes: StoredValue::new(HashMap::new()),
            by_backend: StoredValue::new(HashMap::new()),
            early: StoredValue::new(HashMap::new()),
            queue: StoredValue::new(Vec::new()),
            scheduled: StoredValue::new(false),
            next_id: StoredValue::new(0),
            drag: StoredValue::new(None),
            show_settings: RwSignal::new(false),
            menu_open: RwSignal::new(false),
            sessions: RwSignal::new(load_sessions()),
        }
    }

    fn alloc_id(&self) -> u32 {
        self.next_id.update_value(|n| *n += 1);
        self.next_id.get_value()
    }

    fn pane(&self, key: u32) -> Option<Pane> {
        self.panes.with_value(|m| m.get(&key).copied())
    }

    fn active_tab(&self) -> Option<Tab> {
        let id = self.active.get_untracked()?;
        self.tabs.with_untracked(|t| t.iter().copied().find(|x| x.id == id))
    }

    fn focused_pane(&self) -> Option<Pane> {
        let tab = self.active_tab()?;
        self.pane(tab.focus.get_untracked())
    }

    fn is_focused(&self, tab: Tab, key: u32) -> bool {
        self.active.get() == Some(tab.id) && tab.focus.get() == key
    }

    /// Aktualny język interfejsu (śledzony reaktywnie).
    fn lang(&self) -> &'static str {
        let setting = self.settings.with(|s| s.language.clone());
        i18n::resolve(&setting, &navigator_language())
    }

    fn lang_now(&self) -> &'static str {
        let setting = self.settings.with_untracked(|s| s.language.clone());
        i18n::resolve(&setting, &navigator_language())
    }

    fn t(&self, key: &str) -> String {
        i18n::t(self.lang(), key)
    }

    fn default_profile(&self) -> String {
        self.settings.with_untracked(|s| s.default_profile.clone())
    }

    // ----- panele i karty -------------------------------------------------

    fn new_pane(&self, profile_id: &str) -> u32 {
        let key = self.alloc_id();
        let scrollback = self.settings.with_untracked(|s| s.scrollback);
        let pane = Pane {
            key,
            profile: StoredValue::new(profile_id.to_string()),
            backend: RwSignal::new(None),
            screen: StoredValue::new(Screen::new(120, 30, scrollback)),
            version: RwSignal::new(0),
            sb_stamp: RwSignal::new(0),
            title: RwSignal::new(String::new()),
            scroll_cmd: RwSignal::new((0, 0)),
            size: StoredValue::new((120, 30)),
        };
        self.panes.update_value(|m| {
            m.insert(key, pane);
        });
        self.spawn(pane);
        key
    }

    fn spawn(&self, pane: Pane) {
        let term = *self;
        let (_, cmd) = self.settings.with_untracked(|s| resolve_profile(s, &pane.profile.get_value()));
        let (cols, rows) = pane.size.get_value();
        wasm_bindgen_futures::spawn_local(async move {
            let args = match serde_wasm_bindgen::to_value(&CreateArgs { shell: Some(cmd.clone()), cols: cols as u16, rows: rows as u16, lang: term.lang_now().to_string() }) {
                Ok(a) => a,
                Err(e) => {
                    log_err(&e.to_string());
                    return;
                }
            };
            match tauri_invoke("create_terminal", args).await {
                Ok(v) => {
                    let Some(id) = v.as_string() else { return };
                    if term.pane(pane.key).is_none() {
                        // panel zamknięto w trakcie uruchamiania
                        term.close_backend(id);
                        return;
                    }
                    pane.backend.set(Some(id.clone()));
                    term.by_backend.update_value(|m| {
                        m.insert(id.clone(), pane.key);
                    });
                    if let Some(early) = term.early.try_update_value(|m| m.remove(&id)).flatten() {
                        term.queue_output(pane.key, early);
                    }
                    let (c, r) = pane.size.get_value();
                    if (c, r) != (cols, rows) {
                        term.resize_backend(id, c, r);
                    }
                }
                Err(e) => {
                    let msg = format!("\x1b[31m{} '{cmd}': {e}\x1b[0m\r\n", i18n::t(term.lang_now(), "Nie można uruchomić"));
                    term.queue_output(pane.key, msg);
                }
            }
        });
    }

    fn close_backend(&self, id: String) {
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(args) = serde_wasm_bindgen::to_value(&IdArgs { id }) {
                let _ = tauri_invoke("close_terminal", args).await;
            }
        });
    }

    fn resize_backend(&self, id: String, cols: usize, rows: usize) {
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(args) = serde_wasm_bindgen::to_value(&ResizeArgs { id, cols: cols as u16, rows: rows as u16 }) {
                let _ = tauri_invoke("resize_terminal", args).await;
            }
        });
    }

    fn send(&self, pane: Pane, data: String) {
        let Some(id) = pane.backend.get_untracked() else { return };
        wasm_bindgen_futures::spawn_local(async move {
            let args = match serde_wasm_bindgen::to_value(&WriteArgs { id, data }) {
                Ok(a) => a,
                Err(e) => {
                    log_err(&e.to_string());
                    return;
                }
            };
            if let Err(e) = tauri_invoke("write_terminal", args).await {
                log_err(&e);
            }
        });
    }

    fn open_tab_with(&self, root: Node, focus: u32) {
        let tab = Tab { id: self.alloc_id(), root: RwSignal::new(root), focus: RwSignal::new(focus) };
        self.tabs.update(|t| t.push(tab));
        self.active.set(Some(tab.id));
        schedule_focus();
    }

    fn open_tab(&self, profile: &str) {
        let k = self.new_pane(profile);
        self.open_tab_with(Node::Leaf(k), k);
        self.persist();
    }

    fn dispose_pane(&self, key: u32) {
        if let Some(p) = self.pane(key) {
            if let Some(id) = p.backend.get_untracked() {
                self.by_backend.update_value(|m| {
                    m.remove(&id);
                });
                self.close_backend(id);
            }
            self.panes.update_value(|m| {
                m.remove(&key);
            });
        }
    }

    fn close_tab(&self, id: u32) {
        let Some(tab) = self.tabs.with_untracked(|t| t.iter().copied().find(|x| x.id == id)) else { return };
        for k in leaves(&tab.root.get_untracked()) {
            self.dispose_pane(k);
        }
        let old = self.tabs.get_untracked();
        let pos = old.iter().position(|t| t.id == id).unwrap_or(0);
        self.tabs.update(|t| t.retain(|x| x.id != id));
        let remaining = self.tabs.get_untracked();
        if remaining.is_empty() {
            self.active.set(None);
            wasm_bindgen_futures::spawn_local(async {
                close_window().await;
            });
            return;
        }
        if self.active.get_untracked() == Some(id) {
            let next = remaining[pos.min(remaining.len() - 1)];
            self.active.set(Some(next.id));
        }
        self.persist();
        schedule_focus();
    }

    fn close_pane(&self, key: u32) {
        let Some(tab) = self.tabs.with_untracked(|t| t.iter().copied().find(|t| leaves(&t.root.get_untracked()).contains(&key))) else {
            self.dispose_pane(key);
            return;
        };
        let root = tab.root.get_untracked();
        match remove_leaf(&root, key) {
            None => self.close_tab(tab.id),
            Some(new_root) => {
                if tab.focus.get_untracked() == key {
                    let old = leaves(&root);
                    let now = leaves(&new_root);
                    let pos = old.iter().position(|k| *k == key).unwrap_or(0);
                    let target = now[pos.saturating_sub(1).min(now.len() - 1)];
                    tab.focus.set(target);
                }
                tab.root.set(new_root);
                self.dispose_pane(key);
                self.persist();
                schedule_focus();
            }
        }
    }

    fn split(&self, dir: Dir) {
        let Some(tab) = self.active_tab() else { return };
        let key = tab.focus.get_untracked();
        let Some(p) = self.pane(key) else { return };
        let new_key = self.new_pane(&p.profile.get_value());
        tab.root.update(|r| *r = split_leaf(r, key, dir, new_key));
        tab.focus.set(new_key);
        self.persist();
        schedule_focus();
    }

    fn focus_pane(&self, tab: Tab, key: u32) {
        let changed = self.active.get_untracked() != Some(tab.id) || tab.focus.get_untracked() != key;
        self.active.set(Some(tab.id));
        tab.focus.set(key);
        if changed {
            self.persist();
        }
    }

    fn cycle_tab(&self, delta: i32) {
        let tabs = self.tabs.get_untracked();
        if tabs.is_empty() {
            return;
        }
        let cur = self.active.get_untracked().and_then(|id| tabs.iter().position(|t| t.id == id)).unwrap_or(0) as i32;
        let n = tabs.len() as i32;
        let next = ((cur + delta) % n + n) % n;
        self.active.set(Some(tabs[next as usize].id));
        self.persist();
        schedule_focus();
    }

    fn select_tab_index(&self, i: usize) {
        let tabs = self.tabs.get_untracked();
        if let Some(t) = tabs.get(i) {
            self.active.set(Some(t.id));
            self.persist();
            schedule_focus();
        }
    }

    fn move_focus(&self, delta: i32) {
        let Some(tab) = self.active_tab() else { return };
        let ls = leaves(&tab.root.get_untracked());
        if ls.len() < 2 {
            return;
        }
        let cur = ls.iter().position(|k| *k == tab.focus.get_untracked()).unwrap_or(0) as i32;
        let n = ls.len() as i32;
        let next = ((cur + delta) % n + n) % n;
        tab.focus.set(ls[next as usize]);
        schedule_focus();
    }

    fn tab_title(&self, tab: Tab) -> String {
        let key = tab.focus.get();
        match self.pane(key) {
            Some(p) => {
                let t = p.title.get();
                if t.is_empty() {
                    let settings = self.settings.get();
                    self.t(&resolve_profile(&settings, &p.profile.get_value()).0)
                } else {
                    t
                }
            }
            None => String::new(),
        }
    }

    // ----- wyjście procesów -----------------------------------------------

    fn on_output(&self, id: String, data: String) {
        let key = self.by_backend.with_value(|m| m.get(&id).copied());
        match key {
            Some(k) => self.queue_output(k, data),
            None => self.early.update_value(|m| m.entry(id).or_default().push_str(&data)),
        }
    }

    fn queue_output(&self, key: u32, data: String) {
        self.queue.update_value(|q| q.push((key, data)));
        if !self.scheduled.get_value() {
            self.scheduled.set_value(true);
            let t = *self;
            set_timeout(move || t.flush(), Duration::from_millis(12));
        }
    }

    fn refresh_pane(&self, p: Pane) {
        let (stamp, title, resp) = p
            .screen
            .try_update_value(|s| (s.sb_stamp(), s.take_title(), s.take_responses()))
            .unwrap_or_default();
        for r in resp {
            self.send(p, r);
        }
        if let Some(t) = title {
            p.title.set(t);
        }
        if p.sb_stamp.get_untracked() != stamp {
            p.sb_stamp.set(stamp);
        }
        p.version.update(|v| *v += 1);
    }

    fn flush(&self) {
        self.scheduled.set_value(false);
        let items = self.queue.try_update_value(std::mem::take).unwrap_or_default();
        let mut touched: Vec<u32> = Vec::new();
        for (key, data) in items {
            if let Some(p) = self.pane(key) {
                p.screen.update_value(|s| s.feed(&data));
                if !touched.contains(&key) {
                    touched.push(key);
                }
            }
        }
        for key in touched {
            if let Some(p) = self.pane(key) {
                self.refresh_pane(p);
            }
        }
    }

    fn on_exit(&self, id: String) {
        let key = self.by_backend.with_value(|m| m.get(&id).copied());
        if let Some(k) = key {
            self.flush();
            self.close_pane(k);
        }
    }

    fn pane_resized(&self, key: u32, cols: usize, rows: usize) {
        let Some(p) = self.pane(key) else { return };
        if cols < 2 || rows < 2 || p.size.get_value() == (cols, rows) {
            return;
        }
        p.size.set_value((cols, rows));
        p.screen.update_value(|s| s.resize(cols, rows));
        self.refresh_pane(p);
        if let Some(id) = p.backend.get_untracked() {
            self.resize_backend(id, cols, rows);
        }
    }

    // ----- sesje ----------------------------------------------------------

    fn snap_node(&self, n: &Node) -> SavedNode {
        match n {
            Node::Leaf(k) => SavedNode::Leaf {
                profile: self.pane(*k).map(|p| p.profile.get_value()).unwrap_or_else(|| "builtin".into()),
            },
            Node::Split { dir, ratio, a, b } => SavedNode::Split {
                vertical: *dir == Dir::Row,
                ratio: ratio.get_untracked(),
                a: Box::new(self.snap_node(a)),
                b: Box::new(self.snap_node(b)),
            },
        }
    }

    fn snapshot(&self) -> SavedSession {
        let tabs = self.tabs.get_untracked();
        let active_id = self.active.get_untracked();
        let mut out = Vec::new();
        let mut active = 0;
        for (i, t) in tabs.iter().enumerate() {
            let root = t.root.get_untracked();
            let ls = leaves(&root);
            let focus = ls.iter().position(|k| *k == t.focus.get_untracked()).unwrap_or(0);
            out.push(SavedTab { root: self.snap_node(&root), focus });
            if Some(t.id) == active_id {
                active = i;
            }
        }
        SavedSession { tabs: out, active }
    }

    fn persist(&self) {
        if self.tabs.with_untracked(|t| t.is_empty()) {
            return;
        }
        save_last_session(&self.snapshot());
    }

    fn build_node(&self, n: &SavedNode, found: &mut Vec<u32>) -> Node {
        match n {
            SavedNode::Leaf { profile } => {
                let k = self.new_pane(profile);
                found.push(k);
                Node::Leaf(k)
            }
            SavedNode::Split { vertical, ratio, a, b } => {
                let na = self.build_node(a, found);
                let nb = self.build_node(b, found);
                Node::Split {
                    dir: if *vertical { Dir::Row } else { Dir::Col },
                    ratio: RwSignal::new(ratio.clamp(0.1, 0.9)),
                    a: Box::new(na),
                    b: Box::new(nb),
                }
            }
        }
    }

    fn restore(&self, s: &SavedSession) -> bool {
        let mut created: Vec<Tab> = Vec::new();
        for t in &s.tabs {
            let mut found = Vec::new();
            let root = self.build_node(&t.root, &mut found);
            let Some(first) = found.first().copied() else { continue };
            let focus = found.get(t.focus).copied().unwrap_or(first);
            created.push(Tab { id: self.alloc_id(), root: RwSignal::new(root), focus: RwSignal::new(focus) });
        }
        if created.is_empty() {
            return false;
        }
        let active = created[s.active.min(created.len() - 1)].id;
        self.tabs.update(|t| t.extend(created));
        self.active.set(Some(active));
        schedule_focus();
        true
    }

    fn load_session(&self, s: &SavedSession) {
        for t in self.tabs.get_untracked() {
            for k in leaves(&t.root.get_untracked()) {
                self.dispose_pane(k);
            }
        }
        self.tabs.set(Vec::new());
        self.active.set(None);
        if !self.restore(s) {
            self.open_tab(&self.default_profile());
        }
        self.persist();
    }

    fn save_named(&self, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let snap = self.snapshot();
        self.sessions.update(|m| {
            m.insert(name.to_string(), snap);
        });
        save_sessions(&self.sessions.get_untracked());
    }

    fn delete_named(&self, name: &str) {
        self.sessions.update(|m| {
            m.remove(name);
        });
        save_sessions(&self.sessions.get_untracked());
    }
}

// ---------------------------------------------------------------------------
// Klawiatura
// ---------------------------------------------------------------------------

/// Zamienia zdarzenie klawiatury na bajty wysyłane do powłoki (jak xterm).
fn encode_key(ev: &KeyboardEvent) -> Option<String> {
    if ev.is_composing() || ev.meta_key() {
        return None;
    }
    let key = ev.key();
    let (ctrl, alt, shift) = (ev.ctrl_key(), ev.alt_key(), ev.shift_key());
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    let csi = |c: &str| if m > 1 { format!("\x1b[1;{m}{c}") } else { format!("\x1b[{c}") };
    let tilde = |n: u8| if m > 1 { format!("\x1b[{n};{m}~") } else { format!("\x1b[{n}~") };
    let ss3 = |c: &str| if m > 1 { format!("\x1b[1;{m}{c}") } else { format!("\x1bO{c}") };
    let named = match key.as_str() {
        "Enter" => Some(if alt { "\x1b\r".to_string() } else { "\r".to_string() }),
        "Backspace" => Some(if ctrl {
            "\x17".to_string()
        } else if alt {
            "\x1b\x7f".to_string()
        } else {
            "\x7f".to_string()
        }),
        "Tab" => Some(if shift { "\x1b[Z".to_string() } else { "\t".to_string() }),
        "Escape" => Some("\x1b".to_string()),
        "ArrowUp" => Some(csi("A")),
        "ArrowDown" => Some(csi("B")),
        "ArrowRight" => Some(csi("C")),
        "ArrowLeft" => Some(csi("D")),
        "Home" => Some(csi("H")),
        "End" => Some(csi("F")),
        "Delete" => Some(tilde(3)),
        "Insert" => Some(tilde(2)),
        "PageUp" => Some(tilde(5)),
        "PageDown" => Some(tilde(6)),
        "F1" => Some(ss3("P")),
        "F2" => Some(ss3("Q")),
        "F3" => Some(ss3("R")),
        "F4" => Some(ss3("S")),
        "F5" => Some(tilde(15)),
        "F6" => Some(tilde(17)),
        "F7" => Some(tilde(18)),
        "F8" => Some(tilde(19)),
        "F9" => Some(tilde(20)),
        "F10" => Some(tilde(21)),
        "F11" => Some(tilde(23)),
        "F12" => Some(tilde(24)),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let mut chars = key.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None; // Shift, Control, Dead, Process, ...
    }
    if ctrl && alt {
        return Some(c.to_string()); // AltGr
    }
    if ctrl {
        if shift {
            return None;
        }
        let code = match c {
            'a'..='z' => Some(c as u8 - b'a' + 1),
            'A'..='Z' => Some(c as u8 - b'A' + 1),
            ' ' | '@' | '2' => Some(0),
            '[' => Some(27),
            '\\' => Some(28),
            ']' => Some(29),
            '^' | '6' => Some(30),
            '_' | '-' | '/' => Some(31),
            _ => None,
        };
        return code.map(|b| (b as char).to_string());
    }
    if alt {
        return Some(format!("\x1b{c}"));
    }
    Some(c.to_string())
}

fn profile_by_index(term: Term, i: usize) -> Option<String> {
    let s = term.settings.get_untracked();
    all_profiles(&s).get(i).map(|p| p.0.clone())
}

/// Skróty aplikacji. Zwraca true, gdy zdarzenie zostało obsłużone.
fn handle_shortcut(term: Term, ev: &KeyboardEvent) -> bool {
    let (ctrl, alt, shift) = (ev.ctrl_key(), ev.alt_key(), ev.shift_key());
    let code = ev.code();
    let key = ev.key().to_lowercase();

    if ctrl && shift && !alt {
        match key.as_str() {
            "t" => {
                term.open_tab(&term.default_profile());
                return true;
            }
            "w" => {
                if let Some(p) = term.focused_pane() {
                    term.close_pane(p.key);
                }
                return true;
            }
            "c" => {
                copy_selection();
                return true;
            }
            "arrowup" | "arrowdown" => {
                if let Some(p) = term.focused_pane() {
                    let dir = if key == "arrowup" { -1 } else { 1 };
                    p.scroll_cmd.update(|c| *c = (c.0 + 1, dir));
                }
                return true;
            }
            _ => {}
        }
        if let Some(d) = code.strip_prefix("Digit").and_then(|d| d.parse::<usize>().ok()) {
            if d >= 1 {
                if let Some(id) = profile_by_index(term, d - 1) {
                    term.open_tab(&id);
                }
                return true;
            }
        }
    }
    if ctrl && alt && !shift {
        if let Some(d) = code.strip_prefix("Digit").and_then(|d| d.parse::<usize>().ok()) {
            if d >= 1 {
                term.select_tab_index(d - 1);
                return true;
            }
        }
    }
    if ctrl && !alt && key == "tab" {
        term.cycle_tab(if shift { -1 } else { 1 });
        return true;
    }
    if alt && shift && !ctrl {
        match code.as_str() {
            "Minus" => {
                term.split(Dir::Col);
                return true;
            }
            "Equal" => {
                term.split(Dir::Row);
                return true;
            }
            "KeyD" => {
                // jak w Windows Terminal: dzieli w dłuższym kierunku
                let wide = web_sys::window()
                    .and_then(|w| w.document())
                    .and_then(|d| d.query_selector(".pane.focused").ok().flatten())
                    .map(|e| e.client_width() >= e.client_height())
                    .unwrap_or(true);
                term.split(if wide { Dir::Row } else { Dir::Col });
                return true;
            }
            _ => {}
        }
    }
    if alt && !shift && !ctrl {
        match key.as_str() {
            "arrowleft" | "arrowup" => {
                term.move_focus(-1);
                return true;
            }
            "arrowright" | "arrowdown" => {
                term.move_focus(1);
                return true;
            }
            _ => {}
        }
    }
    if ctrl && !alt && !shift {
        let delta: Option<i32> = match key.as_str() {
            "=" | "+" => Some(1),
            "-" => Some(-1),
            "0" => Some(0),
            _ => None,
        };
        if let Some(d) = delta {
            term.settings.update(|s| {
                s.font_size = if d == 0 { 14 } else { (s.font_size as i32 + d).clamp(6, 72) as u32 };
            });
            return true;
        }
        if key == "c" && !selection_text().is_empty() {
            copy_selection();
            return true;
        }
    }
    if shift && !ctrl && !alt && (key == "pageup" || key == "pagedown") {
        if let Some(p) = term.focused_pane() {
            let dir = if key == "pageup" { -1 } else { 1 };
            p.scroll_cmd.update(|c| *c = (c.0 + 1, dir));
        }
        return true;
    }
    false
}

fn on_global_key(term: Term, ev: &KeyboardEvent) {
    let in_form = ev
        .target()
        .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
        .map(|e| {
            let tag = e.tag_name();
            tag == "INPUT" || tag == "SELECT" || (tag == "TEXTAREA" && !e.class_list().contains("term-input"))
        })
        .unwrap_or(false);
    let key = ev.key();
    if key == "Escape" && (term.show_settings.get_untracked() || term.menu_open.get_untracked()) {
        term.show_settings.set(false);
        term.menu_open.set(false);
        ev.prevent_default();
        schedule_focus();
        return;
    }
    if ev.ctrl_key() && !ev.alt_key() && !ev.shift_key() && key == "," {
        ev.prevent_default();
        term.show_settings.update(|v| *v = !*v);
        return;
    }
    if in_form || term.show_settings.get_untracked() {
        return;
    }
    if term.menu_open.get_untracked() {
        term.menu_open.set(false);
    }
    // wklejanie obsługuje zdarzenie paste w ukrytym polu tekstowym
    if ev.ctrl_key() && !ev.alt_key() && key.eq_ignore_ascii_case("v") {
        focus_dom_input();
        return;
    }
    if handle_shortcut(term, ev) {
        ev.prevent_default();
        return;
    }
    let Some(pane) = term.focused_pane() else { return };
    if let Some(seq) = encode_key(ev) {
        ev.prevent_default();
        if !selection_text().is_empty() {
            focus_dom_input();
        }
        pane.scroll_cmd.update(|c| *c = (c.0 + 1, 0));
        term.send(pane, seq);
    }
}

// ---------------------------------------------------------------------------
// Widoki
// ---------------------------------------------------------------------------

fn style_css(st: &Style) -> String {
    let mut fg = color_css(st.fg);
    let mut bg = color_css(st.bg);
    if st.inverse {
        let nfg = bg.take().or_else(|| Some("var(--bg)".to_string()));
        let nbg = fg.take().or_else(|| Some("var(--fg)".to_string()));
        fg = nfg;
        bg = nbg;
    }
    let mut s = String::new();
    if let Some(f) = fg {
        s.push_str(&format!("color:{f};"));
    }
    if let Some(b) = bg {
        s.push_str(&format!("background:{b};"));
    }
    if st.bold {
        s.push_str("font-weight:700;");
    }
    if st.dim {
        s.push_str("opacity:.65;");
    }
    if st.italic {
        s.push_str("font-style:italic;");
    }
    match (st.underline, st.strike) {
        (true, true) => s.push_str("text-decoration:underline line-through;"),
        (true, false) => s.push_str("text-decoration:underline;"),
        (false, true) => s.push_str("text-decoration:line-through;"),
        _ => {}
    }
    s
}

/// Klucz wiersza: zmienia się tylko, gdy zmieni się jego zawartość, dzięki czemu
/// przy każdym odświeżeniu przerysowywane są wyłącznie zmienione wiersze.
fn row_key(idx: usize, runs: &[Run]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    idx.hash(&mut h);
    runs.hash(&mut h);
    h.finish()
}

fn runs_view(runs: &[Run]) -> impl IntoView + use<> {
    runs.iter()
        .map(|r| {
            let cls = if r.cursor { "cursor" } else { "" };
            view! { <span class=cls style=style_css(&r.style)>{r.text.clone()}</span> }
        })
        .collect_view()
}

#[component]
fn PaneView(term: Term, tab: Tab, pane_key: u32) -> impl IntoView {
    let Some(pane) = term.pane(pane_key) else {
        return view! { <div class="pane dead"></div> }.into_any();
    };
    let host = NodeRef::<html::Div>::new();
    let vp = NodeRef::<html::Div>::new();
    let measure = NodeRef::<html::Span>::new();
    let box_size = RwSignal::new((0.0f64, 0.0f64));
    let stick = StoredValue::new(true);

    // obserwacja rozmiaru panelu
    Effect::new(move |installed: Option<bool>| {
        if installed == Some(true) {
            return true;
        }
        let Some(el) = host.get() else { return false };
        let cb = Closure::<dyn FnMut()>::new(move || {
            if let Some(h) = host.get_untracked() {
                box_size.set((h.client_width() as f64, h.client_height() as f64));
            }
        });
        if let Ok(obs) = web_sys::ResizeObserver::new(cb.as_ref().unchecked_ref()) {
            obs.observe(&el);
        }
        box_size.set((el.client_width() as f64, el.client_height() as f64));
        cb.forget();
        true
    });

    // przeliczanie liczby kolumn/wierszy
    Effect::new(move |_| {
        let (w, h) = box_size.get();
        let s = term.settings.get();
        let Some(m) = measure.get() else { return };
        let cw = m.get_bounding_client_rect().width() / 10.0;
        if cw <= 0.0 || w <= 0.0 || h <= 0.0 {
            return;
        }
        let pad = s.padding as f64;
        let cols = ((w - 2.0 * pad - 12.0) / cw).floor();
        let rows = ((h - 2.0 * pad) / line_px(&s)).floor();
        if cols >= 2.0 && rows >= 2.0 {
            term.pane_resized(pane_key, cols as usize, rows as usize);
        }
    });

    // podążanie za kursorem przy nowym wyjściu (ustawiane tuż przed malowaniem klatki)
    Effect::new(move |_| {
        pane.version.track();
        if stick.get_value() {
            request_animation_frame(move || {
                let Some(v) = vp.get_untracked() else { return };
                let s = term.settings.get_untracked();
                let max = (v.scroll_height() - v.client_height()).max(0);
                let (alt, cur_line, cur_row) = pane.screen.with_value(|sc| (sc.is_alt(), sc.cursor_line(), sc.cursor_row()));
                let target = if alt {
                    max
                } else {
                    let lh = line_px(&s);
                    let pad = s.padding as f64;
                    // góra siatki ekranu (tuż pod historią) i dolna krawędź linii kursora
                    let grid_top = (cur_line - cur_row) as f64 * lh;
                    let cursor_bottom = (cur_line as f64 + 1.0) * lh + 2.0 * pad;
                    let needed = cursor_bottom - v.client_height() as f64;
                    (grid_top.max(needed).ceil() as i32).clamp(0, max)
                };
                if v.scroll_top() != target {
                    v.set_scroll_top(target);
                }
            });
        }
    });

    // polecenia przewijania (PageUp/PageDown, wpisywanie)
    Effect::new(move |_| {
        let (tick, dir) = pane.scroll_cmd.get();
        if tick == 0 {
            return;
        }
        if let Some(v) = vp.get_untracked() {
            if dir == 0 {
                if !stick.get_value() {
                    v.set_scroll_top(v.scroll_height());
                    stick.set_value(true);
                }
            } else {
                let page = (v.client_height() as f64 * 0.9) as i32;
                v.set_scroll_top(v.scroll_top() + dir * page);
            }
        }
    });

    let on_paste = move |ev: ev::ClipboardEvent| {
        ev.prevent_default();
        if let Some(dt) = ev.clipboard_data() {
            if let Ok(text) = dt.get_data("text") {
                let text = text.replace("\r\n", "\r").replace('\n', "\r");
                if !text.is_empty() {
                    pane.scroll_cmd.update(|c| *c = (c.0 + 1, 0));
                    term.send(pane, text);
                }
            }
        }
    };
    let on_compose_end = move |ev: ev::CompositionEvent| {
        if let Some(d) = ev.data() {
            if !d.is_empty() {
                term.send(pane, d);
            }
        }
        if let Some(t) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlTextAreaElement>().ok()) {
            t.set_value("");
        }
    };

    view! {
        <div
            class="pane"
            class:focused=move || term.is_focused(tab, pane_key)
            node_ref=host
            on:mousedown=move |_| term.focus_pane(tab, pane_key)
            on:mouseup=move |_| {
                let sel = selection_text();
                if sel.is_empty() {
                    schedule_focus();
                } else if term.settings.with_untracked(|s| s.copy_on_select) {
                    copy_selection();
                }
            }
        >
            <div
                class="viewport"
                node_ref=vp
                on:scroll=move |_| {
                    if let Some(v) = vp.get_untracked() {
                        let at_bottom = v.scroll_top() + v.client_height() >= v.scroll_height() - 4;
                        stick.set_value(at_bottom);
                    }
                }
            >
                <For
                    each=move || {
                        pane.sb_stamp.track();
                        pane.screen.with_value(|s| s.scrollback_entries())
                    }
                    key=|e: &(u64, RunLine)| e.0
                    children=move |(_, line): (u64, RunLine)| {
                        view! { <div class="ln">{runs_view(&line)}</div> }
                    }
                />
                <For
                    each=move || {
                        pane.version.track();
                        pane.screen
                            .with_value(|s| s.viewport(true))
                            .into_iter()
                            .enumerate()
                            .map(|(i, l)| (row_key(i, &l), l))
                            .collect::<Vec<_>>()
                    }
                    key=|e: &(u64, Vec<Run>)| e.0
                    children=move |(_, line): (u64, Vec<Run>)| {
                        view! { <div class="ln">{runs_view(&line)}</div> }
                    }
                />
            </div>
            <textarea
                class="term-input"
                autocomplete="off"
                autocapitalize="off"
                spellcheck="false"
                on:paste=on_paste
                on:compositionend=on_compose_end
            ></textarea>
            <span class="measure" node_ref=measure>"MMMMMMMMMM"</span>
        </div>
    }
    .into_any()
}

fn render_node(term: Term, tab: Tab, node: Node) -> AnyView {
    match node {
        Node::Leaf(key) => view! { <PaneView term=term tab=tab pane_key=key /> }.into_any(),
        Node::Split { dir, ratio, a, b } => {
            let container = NodeRef::<html::Div>::new();
            let cls = if dir == Dir::Row { "split sp-row" } else { "split sp-col" };
            let first = render_node(term, tab, *a);
            let second = render_node(term, tab, *b);
            view! {
                <div class=cls node_ref=container>
                    <div class="sp-child" style:flex=move || format!("{} 1 0%", ratio.get())>{first}</div>
                    <div
                        class="divider"
                        on:mousedown=move |ev: ev::MouseEvent| {
                            ev.prevent_default();
                            if let Some(c) = container.get_untracked() {
                                let r = c.get_bounding_client_rect();
                                term.drag.set_value(Some(Drag {
                                    ratio,
                                    dir,
                                    left: r.left(),
                                    top: r.top(),
                                    w: r.width(),
                                    h: r.height(),
                                }));
                            }
                        }
                    ></div>
                    <div class="sp-child" style:flex=move || format!("{} 1 0%", 1.0 - ratio.get())>{second}</div>
                </div>
            }
            .into_any()
        }
    }
}

#[component]
fn TabContent(term: Term, tab: Tab) -> impl IntoView {
    view! {
        <div class="tabcontent" class:hidden=move || term.active.get() != Some(tab.id)>
            {move || render_node(term, tab, tab.root.get())}
        </div>
    }
}

#[component]
fn TabBar(term: Term) -> impl IntoView {
    view! {
        <div class="tabbar">
            <div class="tabs">
                <For
                    each=move || term.tabs.get()
                    key=|t| t.id
                    children=move |tab| {
                        view! {
                            <div
                                class="tab"
                                class:active=move || term.active.get() == Some(tab.id)
                                on:mousedown=move |ev: ev::MouseEvent| ev.prevent_default()
                                on:click=move |_| {
                                    term.active.set(Some(tab.id));
                                    term.persist();
                                    schedule_focus();
                                }
                            >
                                <span class="tab-title">{move || term.tab_title(tab)}</span>
                                <button
                                    class="tab-close"
                                    title=move || term.t("Zamknij kartę")
                                    on:mousedown=move |ev: ev::MouseEvent| ev.prevent_default()
                                    on:click=move |ev: ev::MouseEvent| {
                                        ev.stop_propagation();
                                        term.close_tab(tab.id);
                                    }
                                >
                                    "✕"
                                </button>
                            </div>
                        }
                    }
                />
            </div>
            <button
                class="tb-btn"
                title=move || term.t("Nowa karta (Ctrl+Shift+T)")
                on:mousedown=move |ev: ev::MouseEvent| ev.prevent_default()
                on:click=move |_| term.open_tab(&term.default_profile())
            >
                "+"
            </button>
            <button
                class="tb-btn"
                title=move || term.t("Menu")
                on:mousedown=move |ev: ev::MouseEvent| ev.prevent_default()
                on:click=move |_| term.menu_open.update(|v| *v = !*v)
            >
                "⌄"
            </button>
            <div class="tb-spacer"></div>
            <button
                class="tb-btn"
                title=move || term.t("Podziel w prawo (Alt+Shift+=)")
                on:mousedown=move |ev: ev::MouseEvent| ev.prevent_default()
                on:click=move |_| term.split(Dir::Row)
            >
                "▥"
            </button>
            <button
                class="tb-btn"
                title=move || term.t("Podziel w dół (Alt+Shift+-)")
                on:mousedown=move |ev: ev::MouseEvent| ev.prevent_default()
                on:click=move |_| term.split(Dir::Col)
            >
                "▤"
            </button>
            <button
                class="tb-btn"
                title=move || term.t("Ustawienia (Ctrl+,)")
                on:mousedown=move |ev: ev::MouseEvent| ev.prevent_default()
                on:click=move |_| term.show_settings.set(true)
            >
                "⚙"
            </button>
        </div>
    }
}

#[component]
fn DropMenu(term: Term) -> impl IntoView {
    let close = move || term.menu_open.set(false);
    view! {
        <Show when=move || term.menu_open.get()>
            <div class="menu-backdrop" on:click=move |_| close()></div>
            <div class="menu">
                {move || {
                    let s = term.settings.get();
                    all_profiles(&s)
                        .into_iter()
                        .enumerate()
                        .map(|(i, (id, name, _))| {
                            let hint = if i < 9 { format!("Ctrl+Shift+{}", i + 1) } else { String::new() };
                            view! {
                                <button
                                    class="mi"
                                    on:click=move |_| {
                                        close();
                                        term.open_tab(&id);
                                    }
                                >
                                    <span>{move || term.t(&name)}</span>
                                    <span class="hint">{hint}</span>
                                </button>
                            }
                        })
                        .collect_view()
                }}
                <div class="sep"></div>
                <button class="mi" on:click=move |_| { close(); term.split(Dir::Row); }>
                    <span>{move || term.t("Podziel w prawo")}</span>
                    <span class="hint">"Alt+Shift+="</span>
                </button>
                <button class="mi" on:click=move |_| { close(); term.split(Dir::Col); }>
                    <span>{move || term.t("Podziel w dół")}</span>
                    <span class="hint">"Alt+Shift+-"</span>
                </button>
                <button
                    class="mi"
                    on:click=move |_| {
                        close();
                        if let Some(p) = term.focused_pane() {
                            term.close_pane(p.key);
                        }
                    }
                >
                    <span>{move || term.t("Zamknij panel")}</span>
                    <span class="hint">"Ctrl+Shift+W"</span>
                </button>
                {move || {
                    let names: Vec<String> = term.sessions.get().keys().cloned().collect();
                    if names.is_empty() {
                        ().into_any()
                    } else {
                        view! {
                            <div class="sep"></div>
                            <div class="mi-label">{move || term.t("Sesje")}</div>
                            {names
                                .into_iter()
                                .map(|n| {
                                    let n2 = n.clone();
                                    view! {
                                        <button
                                            class="mi"
                                            on:click=move |_| {
                                                close();
                                                if let Some(s) = term.sessions.get_untracked().get(&n2).cloned() {
                                                    term.load_session(&s);
                                                }
                                            }
                                        >
                                            <span>{n}</span>
                                        </button>
                                    }
                                })
                                .collect_view()}
                        }
                        .into_any()
                    }
                }}
                <div class="sep"></div>
                <button class="mi" on:click=move |_| { close(); term.show_settings.set(true); }>
                    <span>{move || term.t("Ustawienia")}</span>
                    <span class="hint">"Ctrl+,"</span>
                </button>
            </div>
        </Show>
    }
}

// ---------------------------------------------------------------------------
// Ustawienia
// ---------------------------------------------------------------------------

fn hex6(s: &str) -> String {
    s.chars().take(7).collect()
}

#[component]
fn SettingsView(term: Term) -> impl IntoView {
    let section = RwSignal::new(0u8);
    let new_name = RwSignal::new(String::new());
    let new_cmd = RwSignal::new(String::new());
    let session_name = RwSignal::new(String::new());

    let nav = move |label: &'static str, idx: u8| {
        view! {
            <button class="nav-item" class:active=move || section.get() == idx on:click=move |_| section.set(idx)>
                {move || term.t(label)}
            </button>
        }
    };

    view! {
        <Show when=move || term.show_settings.get()>
            <div class="settings-overlay">
                <div class="settings">
                    <div class="settings-nav">
                        <div class="settings-title">{move || term.t("Ustawienia")}</div>
                        {nav("Wygląd", 0)}
                        {nav("Kolory", 1)}
                        {nav("Profile", 2)}
                        {nav("Uruchamianie", 3)}
                        {nav("Sesje", 4)}
                        {nav("Skróty", 5)}
                        <div class="nav-spacer"></div>
                        <button
                            class="nav-item"
                            on:click=move |_| {
                                term.show_settings.set(false);
                                schedule_focus();
                            }
                        >
                            {move || term.t("← Zamknij")}
                        </button>
                    </div>
                    <div class="settings-body">
                        {move || match { term.lang(); section.get() } {
                            0 => appearance_section(term).into_any(),
                            1 => colors_section(term).into_any(),
                            2 => profiles_section(term, new_name, new_cmd).into_any(),
                            3 => startup_section(term).into_any(),
                            4 => sessions_section(term, session_name).into_any(),
                            _ => shortcuts_section(term).into_any(),
                        }}
                    </div>
                </div>
            </div>
        </Show>
    }
}

fn appearance_section(term: Term) -> impl IntoView {
    let settings = term.settings;
    view! {
        <h2>{move || term.t("Wygląd")}</h2>
        <label class="row">
            <span>{move || term.t("Język")}</span>
            <select on:change=move |ev| settings.update(|s| s.language = event_target_value(&ev))>
                <option value="auto" selected=move || settings.get().language == "auto">
                    {move || term.t("Automatycznie (język systemu)")}
                </option>
                {LANGS
                    .iter()
                    .map(|(code, name)| {
                        view! {
                            <option value=*code selected=move || settings.get().language == *code>
                                {*name}
                            </option>
                        }
                    })
                    .collect_view()}
            </select>
        </label>
        <label class="row">
            <span>{move || term.t("Czcionka")}</span>
            <input
                type="text"
                prop:value=move || settings.get().font_family
                on:change=move |ev| settings.update(|s| s.font_family = event_target_value(&ev))
            />
        </label>
        <label class="row">
            <span>{move || term.t("Rozmiar czcionki (px)")}</span>
            <input
                type="number"
                min="6"
                max="72"
                prop:value=move || settings.get().font_size
                on:change=move |ev| {
                    if let Ok(v) = event_target_value(&ev).parse::<u32>() {
                        settings.update(|s| s.font_size = v.clamp(6, 72));
                    }
                }
            />
        </label>
        <label class="row">
            <span>{move || term.t("Wysokość linii")}</span>
            <input
                type="range"
                min="1.0"
                max="2.0"
                step="0.05"
                prop:value=move || settings.get().line_height
                on:input=move |ev| {
                    if let Ok(v) = event_target_value(&ev).parse::<f32>() {
                        settings.update(|s| s.line_height = v.clamp(1.0, 2.0));
                    }
                }
            />
            <em>{move || format!("{:.2}", settings.get().line_height)}</em>
        </label>
        <label class="row">
            <span>{move || term.t("Kształt kursora")}</span>
            <select on:change=move |ev| settings.update(|s| s.cursor_shape = event_target_value(&ev))>
                {["bar", "block", "underline"]
                    .into_iter()
                    .map(|v| {
                        let label = match v {
                            "bar" => "Pionowa kreska",
                            "block" => "Blok",
                            _ => "Podkreślenie",
                        };
                        view! {
                            <option value=v selected=move || settings.get().cursor_shape == v>
                                {move || term.t(label)}
                            </option>
                        }
                    })
                    .collect_view()}
            </select>
        </label>
        <label class="row">
            <span>{move || term.t("Miganie kursora")}</span>
            <input
                type="checkbox"
                prop:checked=move || settings.get().cursor_blink
                on:change=move |ev| settings.update(|s| s.cursor_blink = event_target_checked(&ev))
            />
        </label>
        <label class="row">
            <span>{move || term.t("Margines wewnętrzny (px)")}</span>
            <input
                type="number"
                min="0"
                max="48"
                prop:value=move || settings.get().padding
                on:change=move |ev| {
                    if let Ok(v) = event_target_value(&ev).parse::<u32>() {
                        settings.update(|s| s.padding = v.clamp(0, 48));
                    }
                }
            />
        </label>
        <label class="row">
            <span>{move || term.t("Historia (linie)")}</span>
            <input
                type="number"
                min="100"
                max="50000"
                step="100"
                prop:value=move || settings.get().scrollback
                on:change=move |ev| {
                    if let Ok(v) = event_target_value(&ev).parse::<usize>() {
                        settings.update(|s| s.scrollback = v.clamp(100, 50_000));
                    }
                }
            />
        </label>
        <label class="row">
            <span>{move || term.t("Kopiuj po zaznaczeniu")}</span>
            <input
                type="checkbox"
                prop:checked=move || settings.get().copy_on_select
                on:change=move |ev| settings.update(|s| s.copy_on_select = event_target_checked(&ev))
            />
        </label>
    }
}

fn startup_section(term: Term) -> impl IntoView {
    let settings = term.settings;
    view! {
        <h2>{move || term.t("Uruchamianie")}</h2>
        <label class="row">
            <span>{move || term.t("Domyślny profil")}</span>
            <select on:change=move |ev| settings.update(|s| s.default_profile = event_target_value(&ev))>
                {move || {
                    let s = settings.get();
                    all_profiles(&s)
                        .into_iter()
                        .map(|(id, name, _)| {
                            let id2 = id.clone();
                            view! {
                                <option value=id selected=move || settings.get().default_profile == id2>
                                    {term.t(&name)}
                                </option>
                            }
                        })
                        .collect_view()
                }}
            </select>
        </label>
        <label class="row">
            <span>{move || term.t("Przywracaj ostatnią sesję przy starcie")}</span>
            <input
                type="checkbox"
                prop:checked=move || settings.get().restore_session
                on:change=move |ev| settings.update(|s| s.restore_session = event_target_checked(&ev))
            />
        </label>
        <p class="note">{move || term.t("Przywracane są karty, podział na panele i profile; procesy uruchamiają się od nowa.")}</p>
    }
}

fn colors_section(term: Term) -> impl IntoView {
    let settings = term.settings;
    view! {
        <h2>{move || term.t("Kolory")}</h2>
        <div class="theme-grid">
            {move || {
                let s = settings.get();
                let mut list: Vec<Theme> = builtin_themes();
                list.push(s.custom_theme.clone());
                list.into_iter()
                    .map(|t| {
                        let name = t.name.clone();
                        let selected = s.theme == t.name;
                        view! {
                            <button
                                class="theme-card"
                                class:selected=selected
                                style=format!("background:{};color:{}", t.bg, t.fg)
                                on:click=move |_| settings.update(|s| s.theme = name.clone())
                            >
                                <div class="tc-name">{term.t(&t.name)}</div>
                                <div class="tc-swatch">
                                    {t.ansi.iter().map(|c| view! { <i style=format!("background:{c}")></i> }).collect_view()}
                                </div>
                            </button>
                        }
                    })
                    .collect_view()
            }}
        </div>
        <Show when=move || settings.get().theme == CUSTOM_THEME>
            <h3>{move || term.t("Edytor motywu „Własny”")}</h3>
            <div class="copy-from">
                <span>{move || term.t("Zacznij od motywu:")}</span>
                {builtin_themes()
                    .into_iter()
                    .map(|t| {
                        let t2 = t.clone();
                        view! {
                            <button
                                class="btn small"
                                on:click=move |_| {
                                    settings.update(|s| {
                                        let mut c = t2.clone();
                                        c.name = CUSTOM_THEME.to_string();
                                        s.custom_theme = c;
                                    })
                                }
                            >
                                {t.name.clone()}
                            </button>
                        }
                    })
                    .collect_view()}
            </div>
            <div class="color-grid">
                {color_field(term, "Tło", settings, |t| t.bg.clone(), |t, v| t.bg = v)}
                {color_field(term, "Tekst", settings, |t| t.fg.clone(), |t, v| t.fg = v)}
                {color_field(term, "Kursor", settings, |t| t.cursor.clone(), |t, v| t.cursor = v)}
                {color_field(term, "Zaznaczenie", settings, |t| t.selection.clone(), |t, v| t.selection = format!("{v}66"))}
                {(0..16usize)
                    .map(|i| {
                        let label: &'static str = [
                            "Czarny", "Czerwony", "Zielony", "Żółty", "Niebieski", "Fioletowy", "Cyjan", "Biały", "Jasny czarny", "Jasny czerwony", "Jasny zielony", "Jasny żółty", "Jasny niebieski", "Jasny fioletowy", "Jasny cyjan", "Jasny biały",
                        ][i];
                        color_field(
                            term,
                            label,
                            settings,
                            move |t| t.ansi.get(i).cloned().unwrap_or_default(),
                            move |t, v| {
                                if i < t.ansi.len() {
                                    t.ansi[i] = v;
                                }
                            },
                        )
                    })
                    .collect_view()}
            </div>
        </Show>
    }
}

fn color_field(
    term: Term,
    label: &'static str,
    settings: RwSignal<Settings>,
    get: impl Fn(&Theme) -> String + Copy + Send + Sync + 'static,
    set: impl Fn(&mut Theme, String) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    view! {
        <label class="color-field">
            <input
                type="color"
                prop:value=move || hex6(&get(&settings.get().custom_theme))
                on:input=move |ev| {
                    let v = event_target_value(&ev);
                    settings.update(|s| set(&mut s.custom_theme, v));
                }
            />
            <span>{move || term.t(label)}</span>
        </label>
    }
}

fn profiles_section(term: Term, new_name: RwSignal<String>, new_cmd: RwSignal<String>) -> impl IntoView {
    let settings = term.settings;
    view! {
        <h2>{move || term.t("Profile")}</h2>
        <div class="plist">
            {move || {
                let s = settings.get();
                all_profiles(&s)
                    .into_iter()
                    .map(|(id, name, cmd)| {
                        let is_custom = id.starts_with("custom:");
                        let id_default = id.clone();
                        let id_remove = id.clone();
                        let is_default = s.default_profile == id;
                        view! {
                            <div class="prow">
                                <div class="pinfo">
                                    <strong>{term.t(&name)}</strong>
                                    <code>{cmd}</code>
                                </div>
                                <button
                                    class="btn small"
                                    disabled=is_default
                                    on:click=move |_| settings.update(|s| s.default_profile = id_default.clone())
                                >
                                    {term.t(if is_default { "Domyślny" } else { "Ustaw jako domyślny" })}
                                </button>
                                {is_custom
                                    .then(|| {
                                        view! {
                                            <button
                                                class="btn small danger"
                                                on:click=move |_| {
                                                    let rid = id_remove.clone();
                                                    settings.update(|s| {
                                                        s.custom_profiles.retain(|p| format!("custom:{}", p.name) != rid);
                                                        if s.default_profile == rid {
                                                            s.default_profile = "builtin".into();
                                                        }
                                                    });
                                                }
                                            >
                                                {move || term.t("Usuń")}
                                            </button>
                                        }
                                    })}
                            </div>
                        }
                    })
                    .collect_view()
            }}
        </div>
        <h3>{move || term.t("Dodaj własny profil")}</h3>
        <div class="addp">
            <input type="text" placeholder=move || term.t("Nazwa, np. Ubuntu") prop:value=move || new_name.get() on:input=move |ev| new_name.set(event_target_value(&ev)) />
            <input
                type="text"
                placeholder=move || term.t("Polecenie, np. wsl.exe -d Ubuntu")
                prop:value=move || new_cmd.get()
                on:input=move |ev| new_cmd.set(event_target_value(&ev))
            />
            <button
                class="btn"
                on:click=move |_| {
                    let n = new_name.get_untracked().trim().to_string();
                    let c = new_cmd.get_untracked().trim().to_string();
                    if n.is_empty() || c.is_empty() {
                        return;
                    }
                    settings.update(|s| {
                        if !s.custom_profiles.iter().any(|p| p.name == n) {
                            s.custom_profiles.push(CustomProfile { name: n.clone(), command: c.clone() });
                        }
                    });
                    new_name.set(String::new());
                    new_cmd.set(String::new());
                }
            >
                {move || term.t("Dodaj")}
            </button>
        </div>
    }
}

fn sessions_section(term: Term, name: RwSignal<String>) -> impl IntoView {
    view! {
        <h2>{move || term.t("Sesje")}</h2>
        <p class="note">{move || term.t("Zapisz bieżący układ kart i paneli pod nazwą i wczytaj go później (menu ⌄ lub poniżej).")}</p>
        <div class="addp">
            <input type="text" placeholder=move || term.t("Nazwa sesji") prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev)) />
            <button
                class="btn"
                on:click=move |_| {
                    term.save_named(&name.get_untracked());
                    name.set(String::new());
                }
            >
                {move || term.t("Zapisz bieżącą sesję")}
            </button>
        </div>
        <div class="plist">
            {move || {
                let map = term.sessions.get();
                if map.is_empty() {
                    view! { <p class="note">{move || term.t("Brak zapisanych sesji.")}</p> }.into_any()
                } else {
                    map.into_iter()
                        .map(|(n, s)| {
                            let n_del = n.clone();
                            let s_load = s.clone();
                            let tabs_count: usize = s.tabs.len();
                            view! {
                                <div class="prow">
                                    <div class="pinfo">
                                        <strong>{n}</strong>
                                        <code>{format!("{} {tabs_count}", term.t("kart:"))}</code>
                                    </div>
                                    <button
                                        class="btn small"
                                        on:click=move |_| {
                                            term.load_session(&s_load);
                                            term.show_settings.set(false);
                                        }
                                    >
                                        {move || term.t("Wczytaj")}
                                    </button>
                                    <button class="btn small danger" on:click=move |_| term.delete_named(&n_del)>
                                        {move || term.t("Usuń")}
                                    </button>
                                </div>
                            }
                        })
                        .collect_view()
                        .into_any()
                }
            }}
        </div>
    }
}

fn shortcuts_section(term: Term) -> impl IntoView {
    let list: &[(&str, &str)] = &[
        ("Nowa karta (profil domyślny)", "Ctrl+Shift+T"),
        ("Nowa karta z profilem N", "Ctrl+Shift+1…9"),
        ("Przełącz kartę", "Ctrl+Tab / Ctrl+Shift+Tab"),
        ("Karta nr N", "Ctrl+Alt+1…9"),
        ("Podziel panel w prawo", "Alt+Shift+="),
        ("Podziel panel w dół", "Alt+Shift+-"),
        ("Podziel w dłuższym kierunku", "Alt+Shift+D"),
        ("Przełącz panel", "Alt+strzałki"),
        ("Zamknij panel", "Ctrl+Shift+W"),
        ("Kopiuj", "Ctrl+Shift+C (lub Ctrl+C przy zaznaczeniu)"),
        ("Wklej", "Ctrl+V / Ctrl+Shift+V"),
        ("Przewiń o stronę", "Shift+PageUp / Shift+PageDown"),
        ("Powiększ / pomniejsz / reset czcionki", "Ctrl+= / Ctrl+- / Ctrl+0"),
        ("Ustawienia", "Ctrl+,"),
        ("Przerwij polecenie", "Ctrl+C"),
    ];
    view! {
        <h2>{move || term.t("Skróty klawiszowe")}</h2>
        <div class="plist">
            {list
                .iter()
                .map(|(a, b)| view! { <div class="prow"><div class="pinfo"><strong>{term.t(a)}</strong></div><code>{term.t(b)}</code></div> })
                .collect_view()}
        </div>
    }
}

// ---------------------------------------------------------------------------
// Aplikacja
// ---------------------------------------------------------------------------

#[component]
fn App() -> impl IntoView {
    // Wszystkie sygnały stanu powstają tutaj (właścicielem jest komponent główny),
    // więc żyją tak długo, jak aplikacja.
    let term = Term::new();

    if term.settings.get_untracked().restore_session {
        if let Some(last) = load_last_session() {
            term.restore(&last);
        }
    }
    if term.tabs.with_untracked(|t| t.is_empty()) {
        term.open_tab(&term.default_profile());
    }

    // zdarzenia z backendu
    Effect::new(move |installed: Option<bool>| {
        if installed == Some(true) {
            return true;
        }
        let cb = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
            if let Ok(payload) = js_sys::Reflect::get(&ev, &"payload".into()) {
                if let Ok(out) = serde_wasm_bindgen::from_value::<PtyOutput>(payload) {
                    term.on_output(out.id, out.data);
                }
            }
        });
        let func: js_sys::Function = cb.into_js_value().unchecked_into();
        wasm_bindgen_futures::spawn_local(async move {
            tauri_listen("pty-output", &func).await;
        });
        let cb_exit = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
            if let Ok(payload) = js_sys::Reflect::get(&ev, &"payload".into()) {
                if let Some(id) = payload.as_string() {
                    term.on_exit(id);
                }
            }
        });
        let func_exit: js_sys::Function = cb_exit.into_js_value().unchecked_into();
        wasm_bindgen_futures::spawn_local(async move {
            tauri_listen("pty-exit", &func_exit).await;
        });
        true
    });

    // zapis ustawień i zastosowanie limitu historii
    Effect::new(move |_| {
        let s = term.settings.get();
        save_settings(&s);
        let panes: Vec<Pane> = term.panes.with_value(|m| m.values().copied().collect());
        for p in panes {
            p.screen.update_value(|sc| sc.set_max_scrollback(s.scrollback));
        }
    });

    // język komunikatów wbudowanej powłoki
    Effect::new(move |_| {
        let lang = term.lang().to_string();
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(args) = serde_wasm_bindgen::to_value(&LangArgs { lang }) {
                let _ = tauri_invoke("set_language", args).await;
            }
        });
    });

    let _k = window_event_listener(ev::keydown, move |e: KeyboardEvent| on_global_key(term, &e));
    let _mm = window_event_listener(ev::mousemove, move |e: ev::MouseEvent| {
        if let Some(d) = term.drag.get_value() {
            let r = match d.dir {
                Dir::Row => (e.client_x() as f64 - d.left) / d.w.max(1.0),
                Dir::Col => (e.client_y() as f64 - d.top) / d.h.max(1.0),
            };
            d.ratio.set(r.clamp(0.1, 0.9));
        }
    });
    let _mu = window_event_listener(ev::mouseup, move |_| {
        if term.drag.get_value().is_some() {
            term.drag.set_value(None);
            term.persist();
            schedule_focus();
        }
    });

    view! {
        <div
            class=move || {
                let s = term.settings.get();
                format!("app cur-{} {}", s.cursor_shape, if s.cursor_blink { "blink" } else { "" })
            }
            style=move || {
                let s = term.settings.get();
                let t = find_theme(&s.theme, &s.custom_theme);
                format!("{}--font:{};--fs:{}px;--lh:{}px;--pad:{}px;", theme_vars(&t), s.font_family, s.font_size, line_px(&s), s.padding)
            }
        >
            <TabBar term=term />
            <DropMenu term=term />
            <div class="stage">
                <For each=move || term.tabs.get() key=|t| t.id children=move |tab| view! { <TabContent term=term tab=tab /> } />
            </div>
            <SettingsView term=term />
        </div>
    }
}

fn main() {
    console_error_panic_hook::set_once();
    mount_to_body(App);
}
