use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

/// Maksymalny rozmiar bufora jednej karty (w bajtach); starsze wyjście jest obcinane.
const MAX_BUFFER: usize = 500_000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateArgs {
    shell: Option<String>,
    cols: u16,
    rows: u16,
}

#[derive(Serialize)]
struct WriteArgs {
    id: String,
    data: String,
}

#[derive(Serialize)]
struct CloseArgs {
    id: String,
}

#[derive(Serialize)]
struct CompleteArgs {
    id: String,
    line: String,
}

#[derive(Deserialize)]
struct Completion {
    line: String,
    options: Vec<String>,
    prompt: String,
}

#[derive(Clone, Deserialize)]
struct PtyOutput {
    id: String,
    data: String,
}

#[derive(Clone, Debug)]
struct Tab {
    id: String,
    title: String,
    buffer: String,
    builtin: bool,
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

    let promise = invoke_fn
        .call2(&core, &JsValue::from_str(cmd), &args)
        .map_err(|e| format!("{e:?}"))?;
    let promise: js_sys::Promise = promise.dyn_into().map_err(|_| "brak Promise")?;
    JsFuture::from(promise).await.map_err(|e| format!("{e:?}"))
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

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                // Sekwencja CSI: ESC [ ... (kończy się literą z zakresu 0x40..=0x7E)
                Some('[') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                // Sekwencja OSC: ESC ] ... (kończy się BEL \x07 lub ESC \)
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\x07' {
                            break;
                        }
                        if n == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Dopisuje wyjście do bufora: obsługuje czyszczenie ekranu (ESC[2J / ESC[3J)
/// i ogranicza rozmiar bufora.
fn apply_output(buf: &mut String, data: &str) {
    let clear_at = [data.rfind("\x1b[2J"), data.rfind("\x1b[3J")].into_iter().flatten().max();
    let chunk = match clear_at {
        Some(pos) => {
            buf.clear();
            &data[pos + 4..]
        }
        None => data,
    };
    buf.push_str(&strip_ansi(chunk));
    if buf.len() > MAX_BUFFER {
        let mut cut = buf.len() - MAX_BUFFER * 3 / 4;
        while !buf.is_char_boundary(cut) {
            cut += 1;
        }
        buf.drain(..cut);
    }
}

#[component]
fn App() -> impl IntoView {
    let (tabs, set_tabs) = signal(Vec::<Tab>::new());
    let (active_id, set_active_id) = signal(Option::<String>::None);
    let (cmd_input, set_cmd_input) = signal(String::new());
    let (status, set_status) = signal("Gotowe".to_string());
    let (history, set_history) = signal(Vec::<String>::new());
    let (hist_idx, set_hist_idx) = signal(Option::<usize>::None);
    // Wyjście, które przyszło zanim karta została utworzona (np. powitanie i prompt).
    let pending = StoredValue::new_local(HashMap::<String, String>::new());
    let pre_ref = NodeRef::<leptos::html::Pre>::new();

    let close_tab = move |id: String| {
        set_tabs.update(|list| list.retain(|t| t.id != id));
        if active_id.get_untracked().as_deref() == Some(id.as_str()) {
            set_active_id.set(tabs.with_untracked(|l| l.last().map(|t| t.id.clone())));
        }
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(args) = serde_wasm_bindgen::to_value(&CloseArgs { id }) {
                let _ = tauri_invoke("close_terminal", args).await;
            }
        });
    };

    Effect::new(move |_| {
        let cb = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
            if let Ok(payload_js) = js_sys::Reflect::get(&ev, &"payload".into()) {
                if let Ok(out) = serde_wasm_bindgen::from_value::<PtyOutput>(payload_js) {
                    let known = tabs.with_untracked(|l| l.iter().any(|t| t.id == out.id));
                    if known {
                        set_tabs.update(|list| {
                            if let Some(t) = list.iter_mut().find(|t| t.id == out.id) {
                                apply_output(&mut t.buffer, &out.data);
                            }
                        });
                    } else {
                        pending.update_value(|m| {
                            let e = m.entry(out.id.clone()).or_default();
                            apply_output(e, &out.data);
                        });
                    }
                }
            }
        });
        let func: js_sys::Function = cb.into_js_value().unchecked_into();
        wasm_bindgen_futures::spawn_local(async move {
            tauri_listen("pty-output", &func).await;
        });

        let cb_exit = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
            if let Ok(payload_js) = js_sys::Reflect::get(&ev, &"payload".into()) {
                if let Some(id) = payload_js.as_string() {
                    close_tab(id);
                }
            }
        });
        let func_exit: js_sys::Function = cb_exit.into_js_value().unchecked_into();
        wasm_bindgen_futures::spawn_local(async move {
            tauri_listen("pty-exit", &func_exit).await;
        });
    });

    let spawn_shell = move |shell: &'static str, title: &'static str| {
        set_status.set(format!("Uruchamiam {title}..."));
        wasm_bindgen_futures::spawn_local(async move {
            let args = match serde_wasm_bindgen::to_value(&CreateArgs {
                shell: Some(shell.into()),
                cols: 120,
                rows: 36,
            }) {
                Ok(v) => v,
                Err(e) => {
                    let m = format!("Błąd serializacji: {e}");
                    log_err(&m);
                    set_status.set(m);
                    return;
                }
            };

            match tauri_invoke("create_terminal", args).await {
                Ok(id_val) => {
                    if let Some(id) = id_val.as_string() {
                        let early = pending
                            .try_update_value(|m| m.remove(&id))
                            .flatten()
                            .unwrap_or_default();
                        set_tabs.update(|list| {
                            list.push(Tab {
                                id: id.clone(),
                                title: title.into(),
                                buffer: early,
                                builtin: shell.eq_ignore_ascii_case("builtin"),
                            });
                        });
                        set_active_id.set(Some(id));
                        set_status.set(format!("Aktywna sesja: {title}"));
                    }
                }
                Err(e) => {
                    log_err(&e);
                    set_status.set(format!("Błąd: {e}"));
                }
            }
        });
    };

    let write_to_active = move |data: String| {
        let Some(id) = active_id.get_untracked() else { return };
        wasm_bindgen_futures::spawn_local(async move {
            let args = match serde_wasm_bindgen::to_value(&WriteArgs { id, data }) {
                Ok(a) => a,
                Err(e) => {
                    log_err(&format!("{e}"));
                    return;
                }
            };
            if let Err(e) = tauri_invoke("write_terminal", args).await {
                log_err(&e);
                set_status.set(format!("Błąd zapisu: {e}"));
            }
        });
    };

    let send_line = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if active_id.get_untracked().is_none() {
            set_status.set("Najpierw otwórz kartę (+ PS / + CMD / + BUILTIN / + WSL)".into());
            return;
        }
        let text = cmd_input.get_untracked();
        if !text.trim().is_empty() {
            set_history.update(|h| {
                if h.last() != Some(&text) {
                    h.push(text.clone());
                    if h.len() > 500 {
                        h.remove(0);
                    }
                }
            });
        }
        set_hist_idx.set(None);
        set_cmd_input.set(String::new());
        write_to_active(format!("{text}\r\n"));
    };

    let complete_line = move || {
        let Some(id) = active_id.get_untracked() else { return };
        let is_builtin = tabs.with_untracked(|l| l.iter().any(|t| t.id == id && t.builtin));
        if !is_builtin {
            return;
        }
        let line = cmd_input.get_untracked();
        wasm_bindgen_futures::spawn_local(async move {
            let Ok(args) = serde_wasm_bindgen::to_value(&CompleteArgs { id: id.clone(), line: line.clone() }) else { return };
            match tauri_invoke("complete_terminal", args).await {
                Ok(v) => {
                    if let Ok(c) = serde_wasm_bindgen::from_value::<Completion>(v) {
                        if !c.options.is_empty() {
                            let listing = format!("{}\n{}\n{}", line, c.options.join("  "), c.prompt);
                            set_tabs.update(|list| {
                                if let Some(t) = list.iter_mut().find(|t| t.id == id) {
                                    apply_output(&mut t.buffer, &listing);
                                }
                            });
                        }
                        set_cmd_input.set(c.line);
                    }
                }
                Err(e) => log_err(&e),
            }
        });
    };

    let on_keydown = move |ev: leptos::ev::KeyboardEvent| {
        let key = ev.key();
        if ev.ctrl_key() && !ev.shift_key() && !ev.alt_key() {
            match key.as_str() {
                "c" | "C" => {
                    // Przy zaznaczonym tekście zostaw zwykłe kopiowanie.
                    let has_selection = event_target::<web_sys::HtmlInputElement>(&ev)
                        .selection_start()
                        .ok()
                        .flatten()
                        != event_target::<web_sys::HtmlInputElement>(&ev).selection_end().ok().flatten();
                    if !has_selection {
                        ev.prevent_default();
                        set_cmd_input.set(String::new());
                        set_hist_idx.set(None);
                        write_to_active("\x03".to_string());
                    }
                }
                "d" | "D" => {
                    if cmd_input.get_untracked().is_empty() {
                        ev.prevent_default();
                        write_to_active("\x04".to_string());
                    }
                }
                "l" | "L" => {
                    ev.prevent_default();
                    if let Some(id) = active_id.get_untracked() {
                        set_tabs.update(|list| {
                            if let Some(t) = list.iter_mut().find(|t| t.id == id) {
                                t.buffer.clear();
                            }
                        });
                    }
                }
                _ => {}
            }
            return;
        }
        match key.as_str() {
            "ArrowUp" => {
                let h = history.get_untracked();
                if h.is_empty() {
                    return;
                }
                ev.prevent_default();
                let idx = match hist_idx.get_untracked() {
                    None => h.len() - 1,
                    Some(i) => i.saturating_sub(1),
                };
                set_hist_idx.set(Some(idx));
                set_cmd_input.set(h[idx].clone());
            }
            "ArrowDown" => {
                let h = history.get_untracked();
                if let Some(i) = hist_idx.get_untracked() {
                    ev.prevent_default();
                    if i + 1 < h.len() {
                        set_hist_idx.set(Some(i + 1));
                        set_cmd_input.set(h[i + 1].clone());
                    } else {
                        set_hist_idx.set(None);
                        set_cmd_input.set(String::new());
                    }
                }
            }
            "Tab" => {
                let is_builtin = active_id
                    .get_untracked()
                    .map(|id| tabs.with_untracked(|l| l.iter().any(|t| t.id == id && t.builtin)))
                    .unwrap_or(false);
                if is_builtin {
                    ev.prevent_default();
                    complete_line();
                }
            }
            _ => {}
        }
    };

    let active_buffer = Signal::derive(move || {
        let cur = active_id.get()?;
        tabs.with(|l| l.iter().find(|t| t.id == cur).map(|t| t.buffer.clone()))
    });

    // Automatyczne przewijanie na dół po każdej zmianie wyjścia.
    Effect::new(move |_| {
        active_buffer.track();
        if let Some(el) = pre_ref.get_untracked() {
            el.set_scroll_top(el.scroll_height());
        }
    });

    view! {
        <main style="display:flex;flex-direction:column;height:100vh;background:#0f1117;color:#e6edf3;font-family:'Iosevka Nerd Font','IosevkaTerm Nerd Font','Iosevka',Consolas,'Courier New',monospace;font-variant-ligatures:none;">
            <header style="display:flex;gap:8px;padding:8px;border-bottom:1px solid #262c36;align-items:center;flex-wrap:wrap;">
                <button type="button" on:click=move |_| spawn_shell("powershell.exe", "PowerShell")>"+ PS"</button>
                <button type="button" on:click=move |_| spawn_shell("cmd.exe", "CMD")>"+ CMD"</button>
                <button type="button" on:click=move |_| spawn_shell("builtin", "builtin")>"+ BUILTIN"</button>
                <button type="button" on:click=move |_| spawn_shell("wsl.exe", "WSL")>"+ WSL"</button>
                <span style="font-size:12px;color:#8b949e;margin-left:8px;">{move || status.get()}</span>
                <div style="display:flex;gap:6px;margin-left:12px;">
                    <For
                        each=move || tabs.get()
                        key=|t| t.id.clone()
                        children=move |t| {
                            let id_click = t.id.clone();
                            let id_close = t.id.clone();
                            let id_sel = t.id.clone();
                            let is_active = move || active_id.get().as_deref() == Some(id_click.as_str());
                            view! {
                                <div style=move || format!(
                                    "padding:4px 10px;border-radius:6px;cursor:pointer;background:{};",
                                    if is_active() { "#253041" } else { "#171b22" }
                                )>
                                    <span on:click=move |_| set_active_id.set(Some(id_sel.clone()))>{t.title.clone()}</span>
                                    <button type="button" style="margin-left:8px;" on:click=move |_| close_tab(id_close.clone())>"×"</button>
                                </div>
                            }
                        }
                    />
                </div>
            </header>
            <pre node_ref=pre_ref style="flex:1;overflow:auto;padding:12px;margin:0;white-space:pre-wrap;">
                {move || active_buffer.get().unwrap_or_else(|| "Kliknij + PS / + CMD / + BUILTIN / + WSL".into())}
            </pre>
            <form on:submit=send_line style="display:flex;padding:8px;border-top:1px solid #262c36;">
                <input
                    type="text"
                    placeholder="Wpisz komendę i naciśnij Enter..."
                    prop:value=move || cmd_input.get()
                    on:input=move |ev| {
                        set_hist_idx.set(None);
                        set_cmd_input.set(event_target_value(&ev));
                    }
                    on:keydown=on_keydown
                    style="flex:1;background:#171b22;color:#e6edf3;border:1px solid #30363d;padding:8px;font-family:inherit;"
                />
            </form>
        </main>
    }
}

fn main() {
    console_error_panic_hook::set_once();
    mount_to_body(App);
}