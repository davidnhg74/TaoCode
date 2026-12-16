//! Tao Code desktop app: a thin shell over `taocode-core`.
//!
//! Everything that decides anything — the agent loop, the tools, the
//! permission rules, the cost arithmetic — is in the core crate, which the CLI
//! drives too. This crate does three things and no more: map core types to
//! shapes the webview can read (`dto`), hold the bookkeeping that lets a click
//! answer a synchronous prompt (`state`), and run a turn on its own thread
//! (`session`).
//!
//! That split is why the GUI and the CLI cannot disagree about whether `bash`
//! needs approval: neither of them is where that is decided.
//!
//! ## The key
//!
//! The API key is stored in the macOS Keychain under the same entry the CLI
//! uses, so `tao auth login` and the Settings pane are two doors to one place.
//! It never crosses the IPC boundary outward: no command returns it, and
//! [`dto::GuiSettings`] has no field that could carry it — only `hasKey` and a
//! redacted hint. The webview cannot read the key even if it is compromised.

mod dto;
mod session;
mod state;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tauri::ipc::Channel;
use tauri::{Manager, State};

use dto::{GuiDecision, GuiEvent, GuiSettings, ModelRow, ResumedSession, SessionRow};
use session::Session;
use state::AppState;
use taocode_core::config::Settings;
use taocode_core::{DEFAULT_MODEL, secrets};

/// Shared slot holding the live conversation. See `session.rs`.
type SessionSlot = Arc<std::sync::Mutex<Option<Session>>>;

/// Errors cross IPC as strings. The core's messages are already written for a
/// person to read — including the actionable hints on a 401 or a 402 — so
/// they are passed through rather than re-worded.
type CmdResult<T> = std::result::Result<T, String>;

fn to_msg(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Reads the current state: where it will send, which model, whether a key
/// exists, and what the chosen project contributes.
fn load_settings(state: &AppState, slot: &SessionSlot) -> GuiSettings {
    let workspace = state.workspace_path();

    // A malformed settings file is an error in the core, because it holds
    // permission rules and silently resetting them would hand back authority
    // the user never granted. Here there is nowhere to report it mid-read, so
    // fall back to defaults and let `settings_set` surface the real error.
    let settings = workspace
        .as_deref()
        .map(Settings::load)
        .transpose()
        .unwrap_or_default()
        .unwrap_or_default();

    let (key_source, key_hint) = match secrets::resolve_with_notice(|| {
        eprintln!("waiting for the macOS keychain: a permission dialog is probably open");
    }) {
        Ok(k) => {
            let src = match k.source {
                secrets::KeySource::Environment => "CHUTES_API_KEY environment variable",
                secrets::KeySource::Keychain => "macOS Keychain",
            };
            (Some(src.to_string()), Some(k.redacted()))
        }
        Err(_) => (None, None),
    };

    let instructions = workspace
        .as_deref()
        .and_then(taocode_core::config::find_instructions)
        .map(|i| i.source.display().to_string());

    let saved_rules = slot
        .lock()
        .expect("session lock poisoned")
        .as_ref()
        .map(Session::saved_rules)
        .unwrap_or_else(|| {
            ["bash", "edit_file", "write_file"]
                .iter()
                .map(|t| settings.permissions.for_tool(t).len())
                .sum()
        });

    GuiSettings {
        base_url: settings
            .base_url
            .clone()
            .unwrap_or_else(|| taocode_core::client::DEFAULT_BASE_URL.to_string()),
        model: settings
            .model
            .clone()
            .unwrap_or_else(|| DEFAULT_MODEL.to_string()),
        has_key: key_source.is_some(),
        key_source,
        key_hint,
        spend_cap_usd: settings.spend_cap_usd,
        max_turns: settings
            .max_turns
            .unwrap_or(taocode_core::agent::DEFAULT_MAX_TURNS),
        workspace: workspace.map(|p| p.display().to_string()),
        instructions,
        saved_rules,
        bypass_permissions: state.bypass.load(Ordering::SeqCst),
        plan_mode: state.plan.load(Ordering::SeqCst),
        build: format!(
            "{} · {} · {}",
            env!("CARGO_PKG_VERSION"),
            env!("TAO_BUILD_COMMIT"),
            env!("TAO_BUILD_DATE"),
        ),
    }
}

#[tauri::command]
fn settings_get(state: State<'_, Arc<AppState>>, slot: State<'_, SessionSlot>) -> GuiSettings {
    load_settings(&state, &slot)
}

/// Saves the model, cap and turn limit into the project's `.tao/settings.json`.
///
/// Refuses without a project, because there would be nowhere to write and
/// writing to a global location would silently change every other project.
#[tauri::command]
fn settings_set(
    state: State<'_, Arc<AppState>>,
    slot: State<'_, SessionSlot>,
    model: Option<String>,
    spend_cap_usd: Option<f64>,
    max_turns: Option<u32>,
) -> CmdResult<GuiSettings> {
    let root = state
        .workspace_path()
        .ok_or("choose a project folder first — settings are saved inside it, in .tao/")?;

    // A model change rebuilds the agent, because prices and the catalogue entry
    // are fixed when it is constructed. That cannot happen under a running
    // turn. The cap and the turn limit are read per turn, so they still go
    // through: refusing them would be a restriction with no cause.
    if model.is_some() && state.running.load(Ordering::SeqCst) {
        return Err("stop the running turn before changing the model".into());
    }

    let mut settings = Settings::load(&root).map_err(to_msg)?;
    if let Some(m) = model.as_deref() {
        let m = m.trim();
        if m.is_empty() {
            return Err("a model id is needed".into());
        }
        settings.model = Some(m.to_string());
    }
    // An explicit 0 means "no ceiling". That is a different statement from
    // "unspecified", so it is honoured rather than treated as unset.
    settings.spend_cap_usd = match spend_cap_usd {
        Some(c) if c <= 0.0 => None,
        Some(c) => Some(c),
        None => settings.spend_cap_usd,
    };
    if let Some(n) = max_turns {
        if n == 0 {
            return Err("a turn limit of 0 would stop before doing anything".into());
        }
        settings.max_turns = Some(n);
    }
    settings.save(&root).map_err(to_msg)?;

    // The model or the cap changed, so the live conversation's prices and
    // ceiling are stale. Drop it; the next message starts a fresh session.
    *slot.lock().expect("session lock poisoned") = None;
    Ok(load_settings(&state, &slot))
}

/// Stores the user's own Chutes API key, after checking it works.
///
/// The check is a real call to `/v1/models`. Storing an unverified key means
/// the user finds out it is wrong at the end of their first request, by which
/// point they are looking at an error instead of the field they just filled in.
#[tauri::command]
async fn key_set(
    state: State<'_, Arc<AppState>>,
    slot: State<'_, SessionSlot>,
    key: String,
) -> CmdResult<GuiSettings> {
    let cleaned = secrets::validate_shape(&key).map_err(to_msg)?;

    let base_url = state
        .workspace_path()
        .and_then(|r| Settings::load(&r).ok())
        .and_then(|s| s.base_url)
        .unwrap_or_else(|| taocode_core::client::DEFAULT_BASE_URL.to_string());

    let client = taocode_core::ChutesClient::new(&base_url, cleaned.clone()).map_err(to_msg)?;
    client
        .catalog()
        .await
        .map_err(|e| format!("that key did not work: {e}"))?;

    secrets::store(&cleaned).map_err(to_msg)?;
    *slot.lock().expect("session lock poisoned") = None;
    Ok(load_settings(&state, &slot))
}

#[tauri::command]
fn key_clear(
    state: State<'_, Arc<AppState>>,
    slot: State<'_, SessionSlot>,
) -> CmdResult<GuiSettings> {
    secrets::forget().map_err(to_msg)?;
    *slot.lock().expect("session lock poisoned") = None;
    Ok(load_settings(&state, &slot))
}

/// The model picker's rows, with live prices from the API.
#[tauri::command]
async fn models_list(state: State<'_, Arc<AppState>>) -> CmdResult<Vec<ModelRow>> {
    let key = secrets::resolve_with_notice(|| {
        eprintln!("waiting for the macOS keychain: a permission dialog is probably open");
    })
    .map_err(to_msg)?;
    let base_url = state
        .workspace_path()
        .and_then(|r| Settings::load(&r).ok())
        .and_then(|s| s.base_url)
        .unwrap_or_else(|| taocode_core::client::DEFAULT_BASE_URL.to_string());
    let client = taocode_core::ChutesClient::new(&base_url, key.expose())
        .map_err(to_msg)?
        .with_key_source(key.source);
    let catalog = client.catalog().await.map_err(to_msg)?;
    let checks = taocode_core::verify::VerifyStore::load();
    Ok(catalog
        .for_picker()
        .into_iter()
        .map(|m| {
            let rec = checks.get(&m.id).cloned();
            ModelRow::from_info(m, rec.as_ref())
        })
        .collect())
}

/// Runs the tool-calling check against one model and remembers the result.
///
/// Two real requests, so it costs the user a fraction of a cent and the UI
/// says so before it runs. Every model in the catalogue *advertises* tool
/// support, which is why advertising is not enough to go on.
#[tauri::command]
async fn model_verify(state: State<'_, Arc<AppState>>, id: String) -> CmdResult<ModelRow> {
    let key = secrets::resolve_with_notice(|| {
        eprintln!("waiting for the macOS keychain: a permission dialog is probably open");
    })
    .map_err(to_msg)?;
    let base_url = state
        .workspace_path()
        .and_then(|r| Settings::load(&r).ok())
        .and_then(|s| s.base_url)
        .unwrap_or_else(|| taocode_core::client::DEFAULT_BASE_URL.to_string());
    let client = taocode_core::ChutesClient::new(&base_url, key.expose())
        .map_err(to_msg)?
        .with_key_source(key.source);

    let catalog = client.catalog().await.map_err(to_msg)?;
    let info = catalog.resolve(Some(&id)).map_err(to_msg)?;

    let (record, _) = taocode_core::verify::verify(&client, &info.id)
        .await
        .map_err(to_msg)?;

    let mut store = taocode_core::verify::VerifyStore::load();
    store.record(&info.id, record.clone());
    // A failure to write the cache is not a failure of the check: report what
    // was measured either way.
    let _ = store.save();

    Ok(ModelRow::from_info(info, Some(&record)))
}

/// Chooses the project the agent acts on.
#[tauri::command]
fn workspace_set(
    state: State<'_, Arc<AppState>>,
    slot: State<'_, SessionSlot>,
    path: String,
) -> CmdResult<GuiSettings> {
    let p = PathBuf::from(&path);
    if !p.is_dir() {
        return Err(format!("{path} is not a folder"));
    }
    // Resolve through the core so the app and the agent agree on what the root
    // is, symlinks included.
    let ws = taocode_core::Workspace::new(&p).map_err(|e| e.0)?;
    state.set_workspace(ws.root().to_path_buf());
    crate::state::GuiState {
        last_workspace: Some(ws.root().to_path_buf()),
    }
    .save();
    *slot.lock().expect("session lock poisoned") = None;
    Ok(load_settings(&state, &slot))
}

/// Starts a turn. Events arrive on `on_event` until a `finished` or `failed`.
#[tauri::command]
async fn send(
    state: State<'_, Arc<AppState>>,
    slot: State<'_, SessionSlot>,
    prompt: String,
    model: Option<String>,
    on_event: Channel<GuiEvent>,
) -> CmdResult<()> {
    if prompt.trim().is_empty() {
        return Err("nothing to send".into());
    }
    let root = state
        .workspace_path()
        .ok_or("choose a project folder first — the agent needs to know what it is working on")?;

    if !state.try_start() {
        return Err("a turn is already running".into());
    }

    // From here on every early return must release the run lock, or the app
    // refuses every later message.
    let bypass = state.bypass.load(Ordering::SeqCst);
    let existing = slot.lock().expect("session lock poisoned").take();
    let session = match existing {
        Some(s) if !s.is_stale(&root, model.as_deref(), bypass) => s,
        _ => {
            match Session::build(
                &root,
                model.as_deref(),
                state.cancel.clone(),
                bypass,
                std::sync::Arc::clone(&state.plan),
                None,
            )
            .await
            {
                Ok(s) => {
                    // Said once, when the session is built. Silence about a server
                    // that was blocked or failed would leave the user wondering
                    // why the agent cannot do what they expected.
                    for note in &s.mcp_notes {
                        let _ = on_event.send(GuiEvent::notice(note));
                    }
                    s
                }
                Err(e) => {
                    state.finish();
                    return Err(to_msg(e));
                }
            }
        }
    };

    session::spawn_turn(
        Arc::clone(&state),
        Arc::clone(&slot),
        session,
        prompt,
        on_event,
    );
    Ok(())
}

/// Answers a permission prompt. `false` means the prompt was already settled.
#[tauri::command]
fn permission_respond(state: State<'_, Arc<AppState>>, id: u64, decision: GuiDecision) -> bool {
    state.pending.answer(id, decision.into())
}

/// Stops the running turn at the next boundary.
///
/// Not instant, and says so in the UI: a request already in flight finishes,
/// because its tokens are already being paid for. Outstanding prompts are
/// denied immediately so nothing stays parked.
#[tauri::command]
fn cancel(state: State<'_, Arc<AppState>>) {
    state.cancel.store(true, Ordering::SeqCst);
    state.pending.deny_all();
}

/// Starts a new conversation, keeping the project and the settings.
#[tauri::command]
fn session_reset(
    state: State<'_, Arc<AppState>>,
    slot: State<'_, SessionSlot>,
) -> CmdResult<GuiSettings> {
    if state.running.load(Ordering::SeqCst) {
        return Err("stop the running turn first".into());
    }
    *slot.lock().expect("session lock poisoned") = None;
    Ok(load_settings(&state, &slot))
}

/// What the session has spent so far, for the meter.
#[tauri::command]
fn session_cost(slot: State<'_, SessionSlot>) -> f64 {
    slot.lock()
        .expect("session lock poisoned")
        .as_ref()
        .map(Session::cost_usd)
        .unwrap_or(0.0)
}

/// Writes text the user asked to keep, to a path they chose themselves.
///
/// The path comes from the native save dialog, which is the consent step: the
/// user picked the location and confirmed any overwrite in the system's own
/// UI, not in ours.
///
/// This is deliberately not treated as a security boundary. A frontend able to
/// call this with an arbitrary path is a frontend that could already call
/// `send` and have the agent run a shell command, so a path allowlist here
/// would guard nothing while making legitimate saves fail. What it does guard
/// against is accident: an empty path, and a payload large enough that writing
/// it was clearly not what anyone meant.
#[tauri::command]
fn save_text(path: String, contents: String) -> CmdResult<()> {
    const MAX_BYTES: usize = 32 * 1024 * 1024;

    if path.trim().is_empty() {
        return Err("no file was chosen".into());
    }
    if contents.len() > MAX_BYTES {
        return Err(format!(
            "that is {} MB, which is larger than this will write",
            contents.len() / (1024 * 1024)
        ));
    }
    std::fs::write(&path, contents).map_err(|e| format!("could not write {path}: {e}"))
}

/// Turns every permission prompt off, or back on, for this session.
///
/// This is the app's only safety mechanism, so the rules around it are:
///
/// * It is **not** written to `.tao/settings.json` and does not survive a
///   relaunch. A mode that disables the prompts should not be something a
///   user switched on last month and has forgotten about.
/// * It cannot be changed while a turn is running, because the policy is
///   fixed when the agent is built and flipping it mid-turn would mean the
///   setting on screen did not match the one in force.
/// * Changing it marks the session stale, so the next message rebuilds the
///   agent with the policy the user actually chose.
#[tauri::command]
fn set_bypass(
    state: State<'_, Arc<AppState>>,
    slot: State<'_, SessionSlot>,
    on: bool,
) -> CmdResult<GuiSettings> {
    if state.running.load(Ordering::SeqCst) {
        return Err("stop the running turn before changing this".into());
    }
    state.bypass.store(on, Ordering::SeqCst);
    Ok(load_settings(&state, &slot))
}

/// Every saved conversation in this project, newest first.
#[tauri::command]
fn sessions_list(state: State<'_, Arc<AppState>>) -> Vec<SessionRow> {
    let Some(root) = state.workspace_path() else {
        return Vec::new();
    };
    taocode_core::session::list(&root)
        .into_iter()
        .map(SessionRow::from_summary)
        .collect()
}

/// Reopens a saved conversation and makes it the live session.
///
/// The system prompt is **not** restored from the file. It is rebuilt from the
/// project's current `TAO.md` and this build's rules, so a project whose
/// instructions changed — or a Tao Code that gained a safety rule — does not
/// keep running under the old ones.
#[tauri::command]
async fn session_resume(
    state: State<'_, Arc<AppState>>,
    slot: State<'_, SessionSlot>,
    id: String,
) -> CmdResult<ResumedSession> {
    if state.running.load(Ordering::SeqCst) {
        return Err("stop the running turn first".into());
    }
    let root = state
        .workspace_path()
        .ok_or("choose a project folder first")?;

    let record = taocode_core::session::SessionRecord::load(&root, &id).map_err(to_msg)?;
    let entries = dto::entries_from_messages(&record.messages);
    let bypass = state.bypass.load(Ordering::SeqCst);

    let session = Session::build(
        &root,
        None,
        state.cancel.clone(),
        bypass,
        std::sync::Arc::clone(&state.plan),
        Some(record),
    )
    .await
    .map_err(to_msg)?;
    let cost_usd = session.cost_usd();
    *slot.lock().expect("session lock poisoned") = Some(session);

    Ok(ResumedSession {
        settings: load_settings(&state, &slot),
        entries,
        cost_usd,
    })
}

/// Deletes one saved conversation.
///
/// Sessions hold excerpts of whatever the agent read — source, configuration,
/// command output — so this is the only way to get that content off disk.
/// Deleting the one that is currently open also clears it from the window,
/// otherwise the next message would write the file straight back.
#[tauri::command]
fn session_delete(
    state: State<'_, Arc<AppState>>,
    slot: State<'_, SessionSlot>,
    id: String,
) -> CmdResult<Vec<SessionRow>> {
    if state.running.load(Ordering::SeqCst) {
        return Err("stop the running turn first".into());
    }
    let root = state
        .workspace_path()
        .ok_or("choose a project folder first")?;

    taocode_core::session::delete(&root, &id).map_err(to_msg)?;

    let mut guard = slot.lock().expect("session lock poisoned");
    if guard.as_ref().is_some_and(|s| s.record.id == id) {
        *guard = None;
    }
    drop(guard);

    Ok(taocode_core::session::list(&root)
        .into_iter()
        .map(SessionRow::from_summary)
        .collect())
}

/// Turns plan mode on or off.
///
/// Unlike the bypass, this takes effect immediately and mid-turn: the flag is
/// shared with the live session's permission policy. Turning it **on** during
/// a running turn is therefore allowed and is the useful direction — it stops
/// an agent that is about to change something. The system prompt catches up
/// when the session is rebuilt before the next message.
#[tauri::command]
fn set_plan(
    state: State<'_, Arc<AppState>>,
    slot: State<'_, SessionSlot>,
    on: bool,
) -> CmdResult<GuiSettings> {
    state.plan.store(on, Ordering::SeqCst);
    Ok(load_settings(&state, &slot))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let state = AppState::default();
            // Reopen the last project, when it is still there. Without this
            // the composer is disabled at every launch until the user picks
            // a folder again, which is a dead text box and no explanation.
            if let Some(ws) = crate::state::GuiState::load()
                .usable_workspace()
                .and_then(|p| taocode_core::Workspace::new(&p).ok())
            {
                state.set_workspace(ws.root().to_path_buf());
            }
            app.manage(Arc::new(state));
            app.manage::<SessionSlot>(Arc::new(std::sync::Mutex::new(None)));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            settings_get,
            settings_set,
            key_set,
            key_clear,
            models_list,
            model_verify,
            workspace_set,
            send,
            permission_respond,
            cancel,
            session_reset,
            session_cost,
            save_text,
            set_bypass,
            set_plan,
            sessions_list,
            session_resume,
            session_delete,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Tao Code");
}
