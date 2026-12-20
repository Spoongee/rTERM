mod builtin;

use portable_pty::{native_pty_system, CommandBuilder, PtyPair, PtySize};
use serde::Serialize;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::thread;
use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;

enum Backend {
    Pty {
        pair: PtyPair,
        writer: Box<dyn Write + Send>,
    },
    Builtin(Arc<builtin::Handle>),
}

struct Session {
    backend: Backend,
}

struct PtyState {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
}

#[derive(Clone, Serialize)]
struct PtyOutput {
    id: String,
    data: String,
}

#[derive(Serialize)]
struct Completion {
    line: String,
    options: Vec<String>,
    prompt: String,
}

/// Dzieli polecenie profilu na program i argumenty (obsługa cudzysłowów).
fn split_command(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut had = false;
    for c in input.chars() {
        match c {
            '"' => {
                in_q = !in_q;
                had = true;
            }
            c if c.is_whitespace() && !in_q => {
                if had || !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                    had = false;
                }
            }
            c => cur.push(c),
        }
    }
    if had || !cur.is_empty() {
        args.push(cur);
    }
    args
}

fn emit_output(app: &AppHandle, id: &str, data: impl Into<String>) {
    let _ = app.emit(
        "pty-output",
        PtyOutput {
            id: id.to_string(),
            data: data.into(),
        },
    );
}

#[tauri::command]
fn create_terminal(
    app: AppHandle,
    state: State<'_, PtyState>,
    shell: Option<String>,
    cols: u16,
    rows: u16,
    lang: Option<String>,
) -> Result<String, String> {
    if let Some(l) = lang {
        builtin::set_lang(&l);
    }
    let id = Uuid::new_v4().to_string();
    let mode = shell.unwrap_or_else(|| "builtin".to_string());

    if mode.eq_ignore_ascii_case("builtin") || mode.eq_ignore_ascii_case("rust") {
        let app_out = app.clone();
        let id_out = id.clone();
        let sink: builtin::Sink = Arc::new(move |s: String| emit_output(&app_out, &id_out, s));
        let app_exit = app.clone();
        let id_exit = id.clone();
        let on_exit: builtin::ExitCb = Arc::new(move || {
            let _ = app_exit.emit("pty-exit", id_exit.clone());
        });
        let handle = Arc::new(builtin::Handle::new(sink, on_exit));

        state.sessions.lock().map_err(|e| e.to_string())?.insert(
            id.clone(),
            Session {
                backend: Backend::Builtin(handle),
            },
        );
        return Ok(id);
    }

    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())?;

    let parts = split_command(&mode);
    let Some((program, rest)) = parts.split_first() else {
        return Err("empty profile command".to_string());
    };
    let mut cmd = CommandBuilder::new(program);
    cmd.args(rest);
    let _child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;

    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let id_thread = id.clone();

    state.sessions.lock().map_err(|e| e.to_string())?.insert(
        id.clone(),
        Session {
            backend: Backend::Pty { pair, writer },
        },
    );

    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        // niedokończony znak UTF-8 z końca poprzedniej porcji danych
        let mut carry: Vec<u8> = Vec::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    carry.extend_from_slice(&buf[..n]);
                    let valid = match std::str::from_utf8(&carry) {
                        Ok(_) => carry.len(),
                        Err(e) if e.error_len().is_none() => e.valid_up_to(),
                        Err(_) => carry.len(),
                    };
                    let rest = carry.split_off(valid);
                    let data = String::from_utf8_lossy(&carry).into_owned();
                    carry = rest;
                    if !data.is_empty() {
                        emit_output(&app, &id_thread, data);
                    }
                }
                Err(_) => break,
            }
        }
        let _ = app.emit("pty-exit", id_thread);
    });

    Ok(id)
}

#[tauri::command]
fn write_terminal(state: State<'_, PtyState>, id: String, data: String) -> Result<(), String> {
    // Uchwyt builtin klonujemy i zwalniamy blokadę mapy, żeby żadna sesja
    // nie blokowała pozostałych.
    let builtin_handle = {
        let mut sessions = state.sessions.lock().map_err(|e| e.to_string())?;
        match sessions.get_mut(&id) {
            Some(session) => match &mut session.backend {
                Backend::Pty { writer, .. } => {
                    writer
                        .write_all(data.as_bytes())
                        .map_err(|e| e.to_string())?;
                    writer.flush().map_err(|e| e.to_string())?;
                    None
                }
                Backend::Builtin(h) => Some(h.clone()),
            },
            None => None,
        }
    };
    if let Some(h) = builtin_handle {
        h.input(&data);
    }
    Ok(())
}

#[tauri::command]
fn set_language(lang: String) {
    builtin::set_lang(&lang);
}

#[tauri::command]
fn complete_terminal(
    state: State<'_, PtyState>,
    id: String,
    line: String,
) -> Result<Completion, String> {
    let handle = {
        let sessions = state.sessions.lock().map_err(|e| e.to_string())?;
        match sessions.get(&id) {
            Some(Session {
                backend: Backend::Builtin(h),
            }) => Some(h.clone()),
            _ => None,
        }
    };
    match handle {
        Some(h) => {
            let (line, options, prompt) = h.complete(&line);
            Ok(Completion {
                line,
                options,
                prompt,
            })
        }
        None => Ok(Completion {
            line,
            options: Vec::new(),
            prompt: String::new(),
        }),
    }
}

#[tauri::command]
fn resize_terminal(
    state: State<'_, PtyState>,
    id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    let sessions = state.sessions.lock().map_err(|e| e.to_string())?;
    if let Some(session) = sessions.get(&id) {
        if let Backend::Pty { pair, .. } = &session.backend {
            pair.master
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[tauri::command]
fn close_terminal(state: State<'_, PtyState>, id: String) -> Result<(), String> {
    let mut sessions = state.sessions.lock().map_err(|e| e.to_string())?;
    sessions.remove(&id);
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(PtyState {
            sessions: Arc::new(Mutex::new(HashMap::new())),
        })
        .invoke_handler(tauri::generate_handler![
            create_terminal,
            write_terminal,
            resize_terminal,
            close_terminal,
            complete_terminal,
            set_language
        ])
        .run(tauri::generate_context!())
        .expect("błąd podczas uruchamiania aplikacji Tauri");
}