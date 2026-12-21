//! The IPC layer: what the window can ask for.
//!
//! Every function marked `#[tauri::command]` is one call the webview can make, and that
//! is all this file is. The project model, the proxy, the repeater and the MCP tool
//! surface are in `ngintip_core` and are shared with the CLI; nothing with behaviour of
//! its own belongs here, because anything written here is unreachable from a terminal.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use http::Uri;
use serde::Serialize;
use tauri::{Emitter, Manager, State};
use tokio::net::TcpListener;

use ngintip_core::{
    brand,
    config::{self, Config, ProxyAuth}, har,
    intercept::{Decision, FilterRule, InterceptFilter, PendingItem},
    logs::{log_level, truncate_chars},
    net::{self, bind_proxy, exposure_of, interface_addrs, Exposure, NetInterface},
    opener::{check_openable_url, hand_to_system_opener}, proxy, raw,
    repeater::{
        flow_variants, repeater_send, send_and_record_ext,
        send_with_fallback, RepeaterResponse,
    },
    rules::Rule,
    scope,
    session::{
        persist_extensions, saved_rules, stale_listener_ids, CmdResult,
        ExtensionPolicy, ProjectInfo, SaveResult, EXTENSIONS_ENABLED_KEY, EXTENSIONS_KEY,
        EXTENSION_LOGS_KEY, LISTENERS_KEY, PYTHON_PATH_KEY, RULES_KEY, SCOPE_KEY, VENV_PATH_KEY,
    },
    store::{self, FlowSummary},
    upstream::UpstreamProxy,
};

use crate::AppState;

pub struct Running {
    id: String,
    port: u16,
    addr: SocketAddr,
    task: tauri::async_runtime::JoinHandle<()>,
}

/// One listener's state for the UI: its saved config plus whether it is live.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListenerStatus {
    id: String,
    host: String,
    /// The port actually bound while running (may differ from the configured one if
    /// that was busy); the configured port otherwise.
    port: u16,
    enabled: bool,
    running: bool,
    /// How far this address reaches, so the UI can warn only where it is warranted.
    exposure: Exposure,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowDetail {
    summary: FlowSummary,
    request_raw: String,
    response_raw: String,
    /// The viewer capped the request/response body; the full body can be
    /// fetched with `flow_body`.
    request_truncated_view: bool,
    response_truncated_view: bool,
    /// Capture stopped at `body::CAPTURE_LIMIT`, so these bytes are all there are:
    /// no renderer and no later fetch can produce the rest. Distinct from the two
    /// above, where the whole body is on disk and only the VIEW was cut, and the
    /// distinction is the point: one is a display choice, the other is missing
    /// evidence, and only the second must stop a replay from looking complete.
    request_stored_partial: bool,
    response_stored_partial: bool,
    /// True when the response is an image; the preview loads on demand via
    /// `flow_image` so opening a flow never base64-encodes an image it won't show.
    response_is_image: bool,
    /// True when the body looks binary, so the UI offers a hex Pretty view (loaded on
    /// demand via `flow_hex`). The Raw view always shows the body as-is.
    request_is_binary: bool,
    response_is_binary: bool,
    /// Earlier request/response versions (Original / Extension), when captured.
    variants: store::FlowVariants,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaInfo {
    path: String,
    pem: String,
}

/// Every configured listener merged with its live state, for the UI. Locks config
/// then server (keep that order everywhere to avoid deadlock); holds neither across
/// an await.
fn status_list(state: &AppState) -> Vec<ListenerStatus> {
    // Read the interfaces once per call, outside the locks: a VPN may have come up or
    // gone away since these listeners were started, and the warning has to follow that.
    let nics = interface_addrs();
    let config = state.config.lock().unwrap();
    let running = state.server.lock().unwrap();
    config
        .listeners
        .iter()
        .map(|l| {
            let live = running.iter().find(|r| r.id == l.id);
            ListenerStatus {
                id: l.id.clone(),
                host: l.host.clone(),
                port: live.map(|r| r.port).unwrap_or(l.port),
                enabled: l.enabled,
                running: live.is_some(),
                exposure: exposure_of(&l.host, &nics),
            }
        })
        .collect()
}

/// Stop and forget one listener by id (no-op if it isn't running).
async fn stop_one(state: &AppState, id: &str) {
    let found = {
        let mut running = state.server.lock().unwrap();
        running.iter().position(|r| r.id == id).map(|i| running.remove(i))
    };
    if let Some(r) = found {
        state.ctx.remove_listener(&r.addr);
        r.task.abort();
        // Wait so the socket is released before any re-bind on the same port.
        let _ = r.task.await;
    }
}

/// Stop and forget every running listener.
async fn stop_all(state: &AppState) {
    let running: Vec<Running> = std::mem::take(&mut state.server.lock().unwrap());
    for r in running {
        state.ctx.remove_listener(&r.addr);
        r.task.abort();
        let _ = r.task.await;
    }
}

/// Bind + spawn one listener and record it under `id` (restarting it if already up).
/// Does not touch config; the caller persists. Holds no lock across the bind await.
async fn start_one(state: &AppState, id: &str, host: &str, port: u16) -> Result<(), String> {
    stop_one(state, id).await;
    let (listener, bound) = bind_proxy(host, port).await?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    state.ctx.add_listener(addr);
    let task = tauri::async_runtime::spawn(proxy::serve(listener, state.ctx.clone()));
    if bound != port {
        state.ctx.log_info("proxy", format!("port {port} busy; using {host}:{bound} instead (another proxy?)"));
    }
    state.ctx.log_info("proxy", format!("listener started on {host}:{bound}"));
    state.server.lock().unwrap().push(Running {
        id: id.to_string(),
        port: bound,
        addr,
        task,
    });
    Ok(())
}

/// Write the live listener set into the open project. Clones out of the config lock
/// first: the store takes its own lock, and holding both invites a deadlock.
fn persist_listeners(state: &AppState) {
    let listeners = state.config.lock().unwrap().listeners.clone();
    if let Ok(v) = serde_json::to_value(&listeners) {
        let _ = state.ctx.store.put_setting(LISTENERS_KEY, &v);
    }
}

#[tauri::command]
pub fn list_listeners(state: State<AppState>) -> Vec<ListenerStatus> {
    status_list(&state)
}

/// Bind every enabled listener that is not already up, logging the ones that fail
/// instead of aborting: one unavailable port must not keep the others down.
async fn start_enabled(state: &AppState) {
    let pending: Vec<(String, String, u16)> = {
        let config = state.config.lock().unwrap();
        let running = state.server.lock().unwrap();
        config
            .listeners
            .iter()
            .filter(|l| l.enabled && !running.iter().any(|r| r.id == l.id))
            .map(|l| (l.id.clone(), l.host.clone(), l.port))
            .collect()
    };
    for (id, host, port) in pending {
        if let Err(e) = start_one(state, &id, &host, port).await {
            state.ctx.log_error("proxy", format!("listener {host}:{port} failed to start: {e}"));
        }
    }
}

/// Start every enabled listener not already running. Called once on load so the
/// configured listeners come up; idempotent, so it is safe to call again.
#[tauri::command]
pub async fn start_listeners(state: State<'_, AppState>) -> CmdResult<Vec<ListenerStatus>> {
    start_enabled(&state).await;
    Ok(status_list(&state))
}

/// Make the running listeners match the open project's saved set. Called after a project
/// is created, opened, or reopened at startup.
///
/// A project saved before listeners became per-project has no saved set; it inherits the
/// current one, once, and keeps it from then on. A project that does have one wins over
/// whatever the previous project left running.
#[tauri::command]
pub async fn sync_listeners(state: State<'_, AppState>) -> CmdResult<Vec<ListenerStatus>> {
    let saved: Option<Vec<config::Listener>> = state
        .ctx
        .store
        .get_setting(LISTENERS_KEY)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok());

    let wanted = match saved {
        Some(list) => list,
        None => {
            // First time for this project: adopt what is live and remember it.
            persist_listeners(&state);
            return start_listeners(state).await;
        }
    };

    // Drop anything running that this project does not ask to have up, so the previous
    // project's listeners never linger on ports this one did not choose.
    let stale = {
        let running = state.server.lock().unwrap();
        let ids: Vec<String> = running.iter().map(|r| r.id.clone()).collect();
        stale_listener_ids(&ids, &wanted)
    };
    for id in stale {
        stop_one(&state, &id).await;
    }

    {
        let mut config = state.config.lock().unwrap();
        config.listeners = wanted;
        config::save(&state.config_path, &config).map_err(|e| e.to_string())?;
    }
    start_enabled(&state).await;
    Ok(status_list(&state))
}

/// Stop every running listener (the global Stop). Their saved config is untouched.
#[tauri::command]
pub async fn stop_listeners(state: State<'_, AppState>) -> CmdResult<Vec<ListenerStatus>> {
    stop_all(&state).await;
    state.ctx.log_info("proxy", "all listeners stopped");
    Ok(status_list(&state))
}

/// Add a listener, persist it, and start it. Rolls the entry back on a bind failure.
#[tauri::command]
pub async fn add_listener(state: State<'_, AppState>, host: String, port: u16) -> CmdResult<Vec<ListenerStatus>> {
    let id = {
        let mut config = state.config.lock().unwrap();
        let id = format!("l{}-{}", ngintip_core::store::now_ms(), config.listeners.len());
        config.listeners.push(config::Listener { id: id.clone(), host: host.clone(), port, enabled: true });
        config::save(&state.config_path, &config).map_err(|e| e.to_string())?;
        id
    };
    if let Err(e) = start_one(&state, &id, &host, port).await {
        let mut config = state.config.lock().unwrap();
        config.listeners.retain(|l| l.id != id);
        let _ = config::save(&state.config_path, &config);
        return Err(e);
    }
    persist_listeners(&state);
    Ok(status_list(&state))
}

/// Stop and delete a listener.
#[tauri::command]
pub async fn remove_listener(state: State<'_, AppState>, id: String) -> CmdResult<Vec<ListenerStatus>> {
    stop_one(&state, &id).await;
    {
        let mut config = state.config.lock().unwrap();
        config.listeners.retain(|l| l.id != id);
        config::save(&state.config_path, &config).map_err(|e| e.to_string())?;
    }
    persist_listeners(&state);
    Ok(status_list(&state))
}

/// Enable (start) or disable (stop) one listener without deleting it.
#[tauri::command]
pub async fn set_listener_enabled(state: State<'_, AppState>, id: String, enabled: bool) -> CmdResult<Vec<ListenerStatus>> {
    let target = {
        let mut config = state.config.lock().unwrap();
        let Some(l) = config.listeners.iter_mut().find(|l| l.id == id) else {
            return Err("listener not found".into());
        };
        l.enabled = enabled;
        let hp = (l.host.clone(), l.port);
        config::save(&state.config_path, &config).map_err(|e| e.to_string())?;
        hp
    };
    if enabled {
        if let Err(e) = start_one(&state, &id, &target.0, target.1).await {
            let mut config = state.config.lock().unwrap();
            if let Some(l) = config.listeners.iter_mut().find(|l| l.id == id) {
                l.enabled = false;
            }
            let _ = config::save(&state.config_path, &config);
            return Err(e);
        }
    } else {
        stop_one(&state, &id).await;
    }
    persist_listeners(&state);
    Ok(status_list(&state))
}

/// Edit a listener's host/port. Rebinds on the new address when it was running.
#[tauri::command]
pub async fn update_listener(state: State<'_, AppState>, id: String, host: String, port: u16) -> CmdResult<Vec<ListenerStatus>> {
    let was_running = {
        let mut config = state.config.lock().unwrap();
        let Some(l) = config.listeners.iter_mut().find(|l| l.id == id) else {
            return Err("listener not found".into());
        };
        l.host = host.clone();
        l.port = port;
        config::save(&state.config_path, &config).map_err(|e| e.to_string())?;
        state.server.lock().unwrap().iter().any(|r| r.id == id)
    };
    if was_running {
        start_one(&state, &id, &host, port).await?;
    }
    persist_listeners(&state);
    Ok(status_list(&state))
}

/// The open project's Organizer (collections of saved requests).
#[tauri::command]
pub fn organizer_state(state: State<AppState>) -> CmdResult<ngintip_core::organizer::Organizer> {
    ngintip_core::organizer::load(&state.ctx.store)
}

/// Apply one Organizer edit. The backend owns the Organizer so the UI and the MCP server
/// can't overwrite each other; the result carries the new state for the UI to show.
#[tauri::command]
pub fn organizer_op(state: State<AppState>, action: ngintip_core::organizer::Op) -> CmdResult<ngintip_core::organizer::Applied> {
    ngintip_core::organizer::apply(&state.ctx.store, action)
}

/// Replace the hostname -> IP overrides (direct connections). Persisted + applied live.
#[tauri::command]
pub fn set_host_overrides(state: State<AppState>, overrides: Vec<config::HostOverride>) -> CmdResult<()> {
    let mut config = state.config.lock().unwrap();
    config.host_overrides = overrides;
    config::save(&state.config_path, &config).map_err(|e| e.to_string())?;
    state.ctx.set_host_overrides(&config.host_overrides);
    Ok(())
}

#[tauri::command]
pub fn list_flows(state: State<AppState>) -> CmdResult<Vec<FlowSummary>> {
    state.ctx.store.summaries().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_flow(state: State<AppState>, id: u64) -> CmdResult<Option<FlowDetail>> {
    let flow = state.ctx.store.get(id).map_err(|e| e.to_string())?;
    Ok(flow.map(|f| {
        let variants = flow_variants(&state.ctx, &f);
        FlowDetail {
            request_raw: raw::request_text(&f),
            response_raw: raw::response_text(&f),
            request_truncated_view: raw::view_truncated(&f.req_headers, &f.req_body),
            response_truncated_view: raw::view_truncated(&f.res_headers, &f.res_body),
            request_stored_partial: f.req_truncated,
            response_stored_partial: f.res_truncated,
            response_is_image: raw::is_image(&f.res_headers, &f.res_body),
            request_is_binary: raw::body_is_binary(&f.req_headers, &f.req_body),
            response_is_binary: raw::body_is_binary(&f.res_headers, &f.res_body),
            variants,
            summary: f.summary,
        }
    }))
}

/// Hex dump of a flow's request or response body, for the Pretty (hex) view. Fetched
/// on demand so the Raw view stays as-is and opening a flow never builds a hex dump.
#[tauri::command]
pub fn flow_hex(state: State<AppState>, id: u64, side: String) -> CmdResult<Option<String>> {
    let flow = state.ctx.store.get(id).map_err(|e| e.to_string())?;
    Ok(flow.map(|f| {
        if side == "request" {
            raw::hex_view(&f.req_headers, &f.req_body)
        } else {
            raw::hex_view(&f.res_headers, &f.res_body)
        }
    }))
}

/// Base64 `data:` URL for an image response, fetched only when the Preview tab is
/// opened (so listing/opening flows never encodes images eagerly).
#[tauri::command]
pub fn flow_image(state: State<AppState>, id: u64) -> CmdResult<Option<String>> {
    let flow = state.ctx.store.get(id).map_err(|e| e.to_string())?;
    Ok(flow.and_then(|f| raw::image_data_url(&f.res_headers, &f.res_body)))
}

/// Messages of a WebSocket flow (status 101), oldest first.
/// Full request or response text (no view cap) for the viewer's Show all.
///
/// This is the message as a person READS it: the notes the viewer appends when bytes
/// are missing are part of it on purpose, because that is how the pane says the body
/// goes on. Anything that ACTS on the message instead - replay, export, a saved record
/// - wants [`flow_message`], where those notes would become payload.
#[tauri::command]
pub fn flow_body(state: State<AppState>, id: u64, side: String) -> CmdResult<Option<String>> {
    let flow = state.ctx.store.get(id).map_err(|e| e.to_string())?;
    Ok(flow.map(|f| if side == "request" { raw::request_text_full(&f) } else { raw::response_text_full(&f) }))
}

/// Full request or response as BYTES to act on: uncapped, and without the viewer's
/// truncation notes.
///
/// `get_flow` serves the 256 KB view, which is right for a pane that must open
/// instantly and wrong for every caller that replays, exports or saves the message:
/// those would send a fraction of the body with "[truncated: ...]" glued to the end of
/// it, and auto Content-Length would make that succeed quietly. Same renderer the
/// extension pipeline uses, so "the real payload" has one definition.
#[tauri::command]
pub fn flow_message(state: State<AppState>, id: u64, side: String) -> CmdResult<Option<String>> {
    let flow = state.ctx.store.get(id).map_err(|e| e.to_string())?;
    Ok(flow.map(|f| {
        if side == "request" {
            raw::request_text_for_processing(&f)
        } else {
            raw::response_text_for_processing(&f)
        }
    }))
}

#[tauri::command]
pub fn ws_messages(state: State<AppState>, flow_id: u64) -> CmdResult<Vec<store::WsMessage>> {
    state.ctx.store.ws_messages(flow_id).map_err(|e| e.to_string())
}

/// Save the user's note and highlight colour for a flow.
#[tauri::command]
pub fn set_flow_meta(state: State<AppState>, id: u64, note: String, color: String) -> CmdResult<()> {
    state
        .ctx
        .store
        .set_meta(id, note.trim(), &color)
        .map_err(|e| e.to_string())
}

/// Set the highlight colour on many flows at once, leaving their notes alone.
///
/// `async` for the same reason as `delete_flows`, and it exists at all because the window
/// used to send one `set_flow_meta` per selected flow: select-all on a 39K project meant
/// 39,662 commands in flight, each taking the store mutex on the IPC thread, on top of
/// an O(selection x history) lookup in the frontend to find each note. One command, one
/// transaction per chunk, notes untouched.
#[tauri::command]
pub async fn set_flow_colors(state: State<'_, AppState>, ids: Vec<u64>, color: String) -> CmdResult<usize> {
    let ctx = state.ctx.clone();
    let gen = ctx.store.generation();
    let total = ids.len();
    let done = tauri::async_runtime::spawn_blocking(move || ctx.store.set_color(&ids, &color, gen))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    if done < total {
        state.ctx.log_warn(
            "history",
            format!("highlighted {done} of {total} request(s); the project changed before the rest were updated"),
        );
    }
    Ok(done)
}

/// Delete flows by id.
///
/// `async` on purpose: a non-async command compiles to `ExecutionContext::Blocking` and
/// runs on the IPC dispatch thread, so deleting a large selection froze the whole window.
/// On Windows that reads as a crash, because an app that stops pumping messages for a few
/// seconds gets the "(Not Responding)" title from the OS. Same reason `save_project` does
/// its snapshot off-thread.
#[tauri::command]
pub async fn delete_flows(state: State<'_, AppState>, ids: Vec<u64>) -> CmdResult<usize> {
    let ctx = state.ctx.clone();
    // Captured before the work starts: if the operator opens another project while this
    // runs, the remaining ids must not be deleted out of THAT project. The deleting is
    // chunked, so without this there are dozens of windows in which that can happen, and
    // a slow-but-responsive delete is exactly when someone clicks elsewhere.
    let gen = ctx.store.generation();
    let total = ids.len();
    let done = tauri::async_runtime::spawn_blocking(move || ctx.store.delete(&ids, gen))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    if done < total {
        state.ctx.log_warn(
            "history",
            format!("deleted {done} of {total} selected request(s); the project changed before the rest were removed"),
        );
    }
    Ok(done)
}

/// Reseed the flow-id counter to the current max id (compacts numbering after a delete).
#[tauri::command]
pub fn reset_flow_ids(state: State<AppState>) -> CmdResult<()> {
    state.ctx.store.reset_ids().map_err(|e| e.to_string())
}

/// IDs of flows whose headers, (decoded) bodies or WebSocket messages contain
/// `query`, case-insensitive.
#[tauri::command]
pub async fn search_flows(state: State<'_, AppState>, query: String) -> CmdResult<Vec<u64>> {
    let ctx = state.ctx.clone();
    tauri::async_runtime::spawn_blocking(move || ctx.store.search(&query))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Project setting used only by the UI (e.g. Repeater tabs), as JSON.
#[tauri::command]
pub fn get_setting(state: State<AppState>, key: String) -> CmdResult<Option<serde_json::Value>> {
    state.ctx.store.get_setting(&key).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn set_setting(state: State<AppState>, key: String, value: serde_json::Value) -> CmdResult<()> {
    state.ctx.store.put_setting(&key, &value).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_scope(state: State<AppState>) -> Vec<String> {
    state.ctx.scope.get()
}

/// Replace the scope; returns the normalized patterns actually saved.
#[tauri::command]
pub fn set_scope(state: State<AppState>, patterns: Vec<String>) -> CmdResult<Vec<String>> {
    let patterns = scope::normalize(patterns);
    state
        .ctx
        .store
        .put_list(SCOPE_KEY, &patterns)
        .map_err(|e| e.to_string())?;
    state.ctx.scope.set(patterns.clone());
    Ok(patterns)
}

/// Try a rule set against a pasted sample without saving or affecting traffic.
#[tauri::command]
pub fn test_rules(rules: Vec<Rule>, sample: String, response: bool) -> CmdResult<String> {
    let engine = ngintip_core::rules::Rules::default();
    engine.set(&rules)?;
    engine.apply_to_raw(&sample, response)
}

#[tauri::command]
pub fn get_rules(state: State<AppState>) -> Vec<Rule> {
    saved_rules(&state.ctx)
}

/// Validate, activate and save Match & Replace rules for this project.
#[tauri::command]
pub fn set_rules(state: State<AppState>, rules: Vec<Rule>) -> CmdResult<()> {
    state.ctx.rules.set(&rules)?;
    let value = serde_json::to_value(&rules).map_err(|e| e.to_string())?;
    state.ctx.store.put_setting(RULES_KEY, &value).map_err(|e| e.to_string())
}

/// Addresses the proxy can listen on: all interfaces, loopback, then each IPv4 NIC.
#[tauri::command]
pub fn list_interfaces() -> Vec<NetInterface> {
    net::list_interfaces()
}

#[tauri::command]
pub async fn clear_flows(state: State<'_, AppState>) -> CmdResult<()> {
    let ctx = state.ctx.clone();
    // Off the IPC thread for the same reason as `delete_flows`: on a large History this
    // is seconds of SQLite work, and doing it inline freezes the window. And guarded for
    // the same reason too: making it async is what lets `open_project` interleave, so
    // without the generation this could empty the History of the project just opened.
    let gen = ctx.store.generation();
    tauri::async_runtime::spawn_blocking(move || ctx.store.clear(gen))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn project_info(state: State<AppState>) -> ProjectInfo {
    state.session.info()
}

/// Whether a file or folder exists (the New project dialog asks before replacing one).
#[tauri::command]
pub fn path_exists(path: String) -> bool {
    !path.is_empty() && Path::new(&path).exists()
}

/// Recent log lines shown in the Logs view.
#[tauri::command]
pub fn logs(state: State<AppState>) -> Vec<proxy::LogEntry> {
    state.ctx.logs()
}

#[tauri::command]
pub fn clear_logs(state: State<AppState>) {
    state.ctx.clear_logs();
}

/// Delete specific log lines by id.
#[tauri::command]
pub fn delete_logs(state: State<AppState>, ids: Vec<u64>) -> CmdResult<()> {
    state.ctx.store.delete_logs(&ids).map_err(|e| e.to_string())
}

/// Record a log line raised by the UI, so something the frontend discovers (the startup
/// update check, for one) lands in the Logs view and is saved with the project like
/// every other log line. The level has to be one of the four the UI filters on, or the
/// entry would be invisible there; source and message are capped so a loop in the
/// frontend cannot grow the log table without bound.
#[tauri::command]
pub fn app_log(state: State<AppState>, level: String, source: String, message: String) -> CmdResult<()> {
    let level = log_level(&level).ok_or_else(|| format!("unknown log level {level:?}"))?;
    let source = truncate_chars(source.trim(), 32);
    let message = truncate_chars(message.trim(), 4096);
    if source.is_empty() || message.is_empty() {
        return Err("source and message are required".into());
    }
    state.ctx.log(level, &source, message);
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InterceptStatus {
    enabled: bool,
    responses: bool,
    pending: Vec<PendingItem>,
}

#[tauri::command]
pub fn intercept_status(state: State<AppState>) -> InterceptStatus {
    InterceptStatus {
        enabled: state.ctx.intercept.is_enabled(),
        responses: state.ctx.intercept.holds_responses(),
        pending: state.ctx.intercept.pending(),
    }
}

#[tauri::command]
pub fn set_intercept(state: State<AppState>, enabled: bool) {
    state.ctx.intercept.set_enabled(enabled);
}

/// Also hold every in-scope response (not only ones asked for per request).
#[tauri::command]
pub fn set_intercept_responses(state: State<AppState>, enabled: bool) {
    state.ctx.intercept.set_responses(enabled);
}

/// Forward a held message; `raw` is the edited text, or null to send it unchanged.
/// `hold_response` (requests only) holds the response to this request as well.
#[tauri::command]
pub fn intercept_forward(state: State<AppState>, key: u64, raw: Option<String>, hold_response: bool) -> bool {
    state.ctx.intercept.resolve(key, Decision::Forward { raw, hold_response })
}

#[tauri::command]
pub fn intercept_drop(state: State<AppState>, key: u64) -> bool {
    state.ctx.intercept.resolve(key, Decision::Drop)
}

/// Replace the advanced intercept filter (which in-scope messages get held).
#[tauri::command]
pub fn set_intercept_filter(state: State<AppState>, rules: Vec<FilterRule>) {
    state.ctx.intercept.set_filter(InterceptFilter { rules });
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WsInterceptStatus {
    enabled: bool,
    pending: Vec<ngintip_core::ws::WsPendingItem>,
}

#[tauri::command]
pub fn ws_intercept_status(state: State<AppState>) -> WsInterceptStatus {
    WsInterceptStatus {
        enabled: state.ctx.ws_intercept.is_enabled(),
        pending: state.ctx.ws_intercept.pending(),
    }
}

/// Toggle WebSocket intercept. Applies to connections opened while it is on.
#[tauri::command]
pub fn set_ws_intercept(state: State<AppState>, enabled: bool) {
    state.ctx.ws_intercept.set_enabled(enabled);
}

/// Forward a held WebSocket message; `text` is the edited payload (sent as UTF-8), or
/// null to send it unchanged.
#[tauri::command]
pub fn ws_intercept_forward(state: State<AppState>, key: u64, text: Option<String>) -> bool {
    let data = text.map(|t| t.into_bytes());
    state.ctx.ws_intercept.resolve(key, ngintip_core::ws::WsDecision::Forward { data })
}

#[tauri::command]
pub fn ws_intercept_drop(state: State<AppState>, key: u64) -> bool {
    state.ctx.ws_intercept.resolve(key, ngintip_core::ws::WsDecision::Drop)
}

/// Process/system resource usage for the Settings > Usage panel.
#[tauri::command]
pub fn usage_stats(state: State<AppState>) -> ngintip_core::usage::UsageStats {
    state.usage.lock().unwrap().snapshot()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CrashInfo {
    dir: Option<String>,
    count: usize,
    latest: Option<String>,
}

/// Where crash dumps live, how many there are, and the newest one's name.
#[tauri::command]
pub fn crash_info() -> CrashInfo {
    let s = ngintip_core::crash::summary();
    CrashInfo { dir: s.dir, count: s.count, latest: s.latest }
}

/// Allow the extensions this project asked for: start them as saved.
#[tauri::command]
pub fn approve_extensions(state: State<AppState>) -> ngintip_core::extensions::ExtensionsStatus {
    state.ctx.extensions.approve_held();
    state.ctx.extensions.status()
}

/// Refuse them: untick every extension and write that back into the project, so the
/// decision survives a reopen rather than being asked again on the same file.
#[tauri::command]
pub fn decline_extensions(state: State<AppState>) -> ngintip_core::extensions::ExtensionsStatus {
    let specs = state.ctx.extensions.decline_held();
    if !specs.is_empty() {
        // Straight to the setting rather than through `persist_extensions`: that refreshes
        // each body from its live file, and the only thing being changed here is a flag.
        // The stored list is the one being rewritten, so the bodies are carried over as
        // they are.
        if let Ok(v) = serde_json::to_value(&specs) {
            let _ = state.ctx.store.put_setting(EXTENSIONS_KEY, &v);
        }
    }
    state.ctx.extensions.status()
}

#[tauri::command]
pub fn extensions_status(state: State<AppState>) -> ngintip_core::extensions::ExtensionsStatus {
    state.ctx.extensions.status()
}

#[tauri::command]
pub fn detect_python() -> Option<String> {
    ngintip_core::extensions::detect_python()
}

#[tauri::command]
pub fn set_python_path(state: State<AppState>, path: String) -> CmdResult<ngintip_core::extensions::ExtensionsStatus> {
    let path = path.trim().to_string();
    // Per-project now: save into the open project's settings (travels in the .ngintip),
    // not into the global config.
    state
        .ctx
        .store
        .put_setting(PYTHON_PATH_KEY, &serde_json::json!(path))
        .map_err(|e| format!("Failed to save settings: {e:#}"))?;
    state.ctx.extensions.set_python((!path.is_empty()).then_some(path));
    Ok(state.ctx.extensions.status())
}

#[tauri::command]
pub fn set_extensions(
    state: State<AppState>,
    extensions: Vec<ngintip_core::extensions::ExtensionSpec>,
) -> CmdResult<ngintip_core::extensions::ExtensionsStatus> {
    // Extensions belong to the project now, so they are saved into the project's
    // settings (and travel in the .ngintip), not into the global config.
    persist_extensions(&state.ctx, extensions)?;
    Ok(state.ctx.extensions.status())
}

#[tauri::command]
pub fn set_extensions_enabled(state: State<AppState>, enabled: bool) -> CmdResult<ngintip_core::extensions::ExtensionsStatus> {
    state
        .ctx
        .store
        .put_setting(EXTENSIONS_ENABLED_KEY, &serde_json::json!(enabled))
        .map_err(|e| format!("Failed to save settings: {e:#}"))?;
    state.ctx.extensions.set_enabled(enabled);
    Ok(state.ctx.extensions.status())
}

/// Create the per-project venv and pip-install every extension's requirements.
/// Runs off the main thread (venv + pip can take a while).
#[tauri::command]
pub async fn setup_extension_venv(state: State<'_, AppState>) -> CmdResult<String> {
    let ctx = state.ctx.clone();
    tauri::async_runtime::spawn_blocking(move || ctx.extensions.setup_venv())
        .await
        .map_err(|e| e.to_string())?
}

/// Set (or clear, with "") a custom venv directory; persisted and applied.
#[tauri::command]
pub fn set_extension_venv_path(state: State<AppState>, path: String) -> CmdResult<ngintip_core::extensions::ExtensionsStatus> {
    let path = path.trim().to_string();
    // Per-project now: save into the open project's settings, not the global config.
    state
        .ctx
        .store
        .put_setting(VENV_PATH_KEY, &serde_json::json!(path))
        .map_err(|e| format!("Failed to save settings: {e:#}"))?;
    state.ctx.extensions.set_venv_path((!path.is_empty()).then(|| PathBuf::from(path)));
    Ok(state.ctx.extensions.status())
}

/// Install one or more pip packages into the venv (space/comma separated). Off-thread.
#[tauri::command]
pub async fn install_extension_package(state: State<'_, AppState>, packages: String) -> CmdResult<String> {
    let ctx = state.ctx.clone();
    let pkgs: Vec<String> = packages.split([' ', ',', '\n']).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    tauri::async_runtime::spawn_blocking(move || ctx.extensions.install_packages(pkgs))
        .await
        .map_err(|e| e.to_string())?
}

/// Packages installed in the venv (`pip freeze`). Off-thread.
#[tauri::command]
pub async fn extension_packages(state: State<'_, AppState>) -> CmdResult<Vec<String>> {
    let ctx = state.ctx.clone();
    tauri::async_runtime::spawn_blocking(move || ctx.extensions.installed_packages())
        .await
        .map_err(|e| e.to_string())
}

/// Starter extension script (the documented template) for "New from template".
#[tauri::command]
pub fn extension_template() -> String {
    include_str!("../../examples/template_extension.py").to_string()
}

#[tauri::command]
pub fn extension_logs(state: State<AppState>) -> Vec<String> {
    state.ctx.extensions.logs()
}

/// Dry-run one extension on a sample request/response and return the transformed
/// message plus whatever it printed. Runs off the main thread.
#[tauri::command]
pub async fn test_extension(
    state: State<'_, AppState>,
    id: String,
    phase: String,
    raw: String,
) -> CmdResult<ngintip_core::extensions::TestResult> {
    let ctx = state.ctx.clone();
    let ph = if phase == "response" { ngintip_core::extensions::Phase::Response } else { ngintip_core::extensions::Phase::Request };
    tauri::async_runtime::spawn_blocking(move || ctx.extensions.test(&id, ph, raw.as_bytes()))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn clear_extension_logs(state: State<AppState>) {
    state.ctx.extensions.clear_logs();
    // Keep the cleared console cleared when the project is next saved/reopened.
    let _ = state.ctx.store.put_setting(EXTENSION_LOGS_KEY, &serde_json::json!(Vec::<String>::new()));
}

/// Export the whole project history as a HAR file. Returns the entry count.
#[tauri::command]
pub async fn export_har(state: State<'_, AppState>, path: String) -> CmdResult<usize> {
    let flows = state.ctx.store.all().map_err(|e| e.to_string())?;
    let ws = state.ctx.store.all_ws().map_err(|e| e.to_string())?;
    let har = har::build(&flows, &ws);
    let json = serde_json::to_vec_pretty(&har).map_err(|e| e.to_string())?;
    tokio::fs::write(&path, json)
        .await
        .map_err(|e| format!("Failed to write {path}: {e}"))?;
    Ok(flows.len())
}

/// Write raw bytes (base64) to a path. Used by the Repeater capture editor to
/// save an annotated PNG the webview produced.
#[tauri::command]
pub fn save_binary(path: String, data: String) -> CmdResult<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let bytes = STANDARD.decode(data.as_bytes()).map_err(|e| format!("invalid image data: {e}"))?;
    std::fs::write(&path, bytes).map_err(|e| format!("Failed to write {path}: {e}"))
}

/// The window's answer to a `render-flow` event: the PNG it drew (base64), or why it
/// could not. See render.rs; the MCP tool `history_image` is what is waiting.
///
/// An id nobody is waiting on is not an error: the caller may have timed out, in which
/// case the drawing was simply wasted. Saying so lets the window stop retrying rather
/// than treat it as a failure to report.
/// Open a WebSocket from the Repeater. Recorded as a flow, so the rest of the app sees
/// it without knowing the Repeater exists; see wsrepeater.rs for why that is the design.
#[tauri::command]
pub async fn ws_repeater_open(state: State<'_, AppState>, url: String) -> CmdResult<ngintip_core::wsrepeater::Opened> {
    let ctx = state.ctx.clone();
    let sockets = ctx.ws_repeater.clone();
    sockets.open(&ctx, &url).await.map_err(|e| format!("{e:#}"))
}

/// Send one frame into an open socket. `kind` is text, binary, ping or pong.
#[tauri::command]
pub fn ws_repeater_send(state: State<AppState>, conn_id: u64, kind: String, text: Option<String>, base64: Option<String>) -> CmdResult<u64> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let payload = match (&text, &base64) {
        (_, Some(b64)) => STANDARD.decode(b64).map_err(|e| format!("bad base64 payload: {e}"))?,
        (Some(t), None) => t.as_bytes().to_vec(),
        (None, None) => Vec::new(),
    };
    let ctx = state.ctx.clone();
    ctx.ws_repeater.clone().send(&ctx, conn_id, &kind, &payload).map_err(|e| format!("{e:#}"))
}

/// Close a socket with a code (1000 = normal) and an optional reason.
#[tauri::command]
pub fn ws_repeater_close(state: State<AppState>, conn_id: u64, code: Option<u16>, reason: Option<String>) -> CmdResult<()> {
    let ctx = state.ctx.clone();
    ctx.ws_repeater
        .clone()
        .close(&ctx, conn_id, code.unwrap_or(1000), reason.as_deref().unwrap_or(""))
        .map_err(|e| format!("{e:#}"))
}

/// The sockets still open, as `[connId, flowId]`, so a reopened view can find its tabs.
#[tauri::command]
pub fn ws_repeater_open_list(state: State<AppState>) -> CmdResult<Vec<(u64, u64)>> {
    Ok(state.ctx.ws_repeater.list())
}

#[tauri::command]
pub fn render_result(state: State<AppState>, req_id: u64, data: Option<String>, error: Option<String>) -> CmdResult<bool> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let answer = match (data, error) {
        (Some(d), _) => STANDARD
            .decode(d.as_bytes())
            .map_err(|e| format!("the window sent image data that is not base64: {e}")),
        (None, Some(e)) => Err(e),
        (None, None) => Err("the window returned neither an image nor a reason".to_string()),
    };
    Ok(state.ctx.render.finish(req_id, answer))
}

/// Put an image on the system clipboard from raw RGBA canvas pixels (base64). The
/// webview's async clipboard image API is unreliable, so the capture editor sends
/// `canvas.getImageData()` here and we copy it natively via arboard.
#[tauri::command]
pub fn copy_image(width: usize, height: usize, data: String) -> CmdResult<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let bytes = STANDARD.decode(data.as_bytes()).map_err(|e| format!("invalid image data: {e}"))?;
    let expected = width.checked_mul(height).and_then(|n| n.checked_mul(4));
    if expected != Some(bytes.len()) || width == 0 || height == 0 {
        return Err(format!("image data does not match {width}x{height} RGBA"));
    }
    let img = arboard::ImageData { width, height, bytes: bytes.into() };
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_image(img))
        .map_err(|e| format!("clipboard: {e}"))
}

/// Export the whole history as a Burp Suite items XML file. Returns the count.
#[tauri::command]
pub async fn export_burp(state: State<'_, AppState>, path: String) -> CmdResult<usize> {
    let flows = state.ctx.store.all().map_err(|e| e.to_string())?;
    let xml = ngintip_core::burp::build(&flows);
    tokio::fs::write(&path, xml)
        .await
        .map_err(|e| format!("Failed to write {path}: {e}"))?;
    Ok(flows.len())
}

#[tauri::command]
pub fn get_config(state: State<AppState>) -> Config {
    state.config.lock().unwrap().clone()
}

pub struct McpRunning {
    port: u16,
    docs_path: String,
    task: tauri::async_runtime::JoinHandle<()>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStatus {
    running: bool,
    port: u16,
    docs_path: String,
}

/// Start the MCP server (127.0.0.1 only) on `port`, serving docs at `docs_path`.
pub async fn start_mcp(ctx: std::sync::Arc<proxy::Ctx>, port: u16, docs_path: String) -> Result<McpRunning, String> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("Failed to start MCP server on 127.0.0.1:{port}: {e}"))?;
    let bound = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    let docs = if docs_path.trim().is_empty() { "/docs".to_string() } else { docs_path };
    let task = tauri::async_runtime::spawn(ngintip_core::mcp::serve(listener, ctx.clone(), docs.clone()));
    ctx.log_info("mcp", format!("MCP server on http://127.0.0.1:{bound}/mcp (docs {docs})"));
    Ok(McpRunning { port: bound, docs_path: docs, task })
}

async fn stop_mcp(state: &AppState) {
    let running = state.mcp.lock().unwrap().take();
    if let Some(r) = running {
        r.task.abort();
        let _ = r.task.await;
    }
}

/// Enable/disable the MCP server; persists the choice, port and docs path.
#[tauri::command]
pub async fn set_mcp(state: State<'_, AppState>, enabled: bool, port: u16, docs_path: String) -> CmdResult<McpStatus> {
    stop_mcp(&state).await;
    let want = if port == 0 { 8082 } else { port };
    let docs = if docs_path.trim().is_empty() { "/docs".to_string() } else { docs_path };
    let mut running = false;
    let mut bound = want;
    let mut docs_out = docs.clone();
    if enabled {
        let r = start_mcp(state.ctx.clone(), want, docs.clone()).await?;
        bound = r.port;
        docs_out = r.docs_path.clone();
        *state.mcp.lock().unwrap() = Some(r);
        running = true;
    }
    let mut config = state.config.lock().unwrap();
    let mut next = config.clone();
    next.mcp = enabled;
    next.mcp_port = bound;
    next.mcp_docs_path = docs_out.clone();
    config::save(&state.config_path, &next).map_err(|e| format!("Failed to save settings: {e:#}"))?;
    *config = next;
    Ok(McpStatus { running, port: bound, docs_path: docs_out })
}

#[tauri::command]
pub fn mcp_status(state: State<AppState>) -> McpStatus {
    if let Some(r) = state.mcp.lock().unwrap().as_ref() {
        return McpStatus { running: true, port: r.port, docs_path: r.docs_path.clone() };
    }
    let c = state.config.lock().unwrap();
    McpStatus {
        running: false,
        port: if c.mcp_port == 0 { 8082 } else { c.mcp_port },
        docs_path: if c.mcp_docs_path.is_empty() { "/docs".into() } else { c.mcp_docs_path.clone() },
    }
}

/// Seconds to wait for a response before giving up on it; 0 = wait as long as it takes.
///
/// Not saved here. How patient to be is a judgement about the system under test, so it
/// belongs to the open project (settings key `giveUp`) and the window applies it on
/// every project load. This only moves the live value, which is what the proxy reads.
#[tauri::command]
pub fn set_give_up_after(state: State<AppState>, seconds: u64) -> CmdResult<()> {
    let seconds = seconds.min(86_400);
    state.ctx.set_give_up_after(seconds);
    // Phrased as the setting it is, not as something that just happened. This runs on
    // every project load, and "response wait: giving up after 180s" in a startup log
    // reads as a request that was dropped a moment ago. The event itself has its own
    // wording, on the flow row: see `proxy::gave_up`.
    state.ctx.log_info(
        "proxy",
        match seconds {
            0 => "response deadline: none (a request waits as long as it takes)".to_string(),
            n => format!("response deadline: {n}s"),
        },
    );
    Ok(())
}

/// Toggle invisible proxying (non-proxy-aware clients routed by SNI/Host).
#[tauri::command]
pub fn set_invisible(state: State<AppState>, enabled: bool) -> CmdResult<()> {
    let mut config = state.config.lock().unwrap();
    let mut next = config.clone();
    next.invisible = enabled;
    config::save(&state.config_path, &next).map_err(|e| format!("Failed to save settings: {e:#}"))?;
    state.ctx.set_invisible(enabled);
    *config = next;
    state.ctx.log_info("proxy", format!("invisible proxy {}", if enabled { "enabled" } else { "disabled" }));
    Ok(())
}

/// Persist the fixed tokio worker-thread count (0 = auto / one per core). Read at startup,
/// so it takes effect on the next app launch, not immediately.
#[tauri::command]
pub fn set_threads(state: State<AppState>, threads: u16) -> CmdResult<()> {
    let mut config = state.config.lock().unwrap();
    let mut next = config.clone();
    next.threads = threads;
    config::save(&state.config_path, &next).map_err(|e| format!("Failed to save settings: {e:#}"))?;
    *config = next;
    Ok(())
}

/// Set (or clear, with "") the upstream proxy. Returns the saved URL.
#[tauri::command]
pub fn set_upstream(state: State<AppState>, url: String) -> CmdResult<String> {
    let url = url.trim().to_string();
    let proxy = UpstreamProxy::parse(&url).map_err(|e| e.to_string())?;
    if let Some(p) = &proxy {
        let own: Uri = format!("http://{}/", format_host_port(&p.host, p.port))
            .parse()
            .map_err(|e| format!("{e}"))?;
        if state.ctx.is_self(&own) {
            return Err(format!("Upstream proxy cannot point at {}'s own listener", brand::NAME));
        }
    }
    let mut config = state.config.lock().unwrap();
    let mut next = config.clone();
    next.upstream = url.clone();
    config::save(&state.config_path, &next).map_err(|e| format!("Failed to save settings: {e:#}"))?;
    state.ctx.set_upstream(proxy).map_err(|e| e.to_string())?;
    *config = next;
    Ok(url)
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

/// Turn proxy authentication on/off; applies to new requests immediately.
#[tauri::command]
pub fn set_auth(state: State<AppState>, auth: ProxyAuth) -> CmdResult<()> {
    auth.validate()?;
    let mut config = state.config.lock().unwrap();
    let mut next = config.clone();
    next.auth = auth;
    config::save(&state.config_path, &next).map_err(|e| format!("Failed to save settings: {e:#}"))?;
    state.ctx.set_auth(next.auth.credentials());
    *config = next;
    Ok(())
}

/// Write the current CA to `path`. `.pem` gets PEM text; `.der`/`.crt`/`.cer`
/// get DER bytes (what Android and Windows import). Format follows the extension.
#[tauri::command]
pub fn export_ca(state: State<AppState>, path: String) -> CmdResult<()> {
    let lower = path.to_ascii_lowercase();
    let bytes = if lower.ends_with(".pem") {
        state.ctx.ca.pem().into_bytes()
    } else {
        state.ctx.ca.der()
    };
    std::fs::write(&path, bytes).map_err(|e| format!("Failed to write {path}: {e}"))
}

/// Open an http(s) URL in the system default browser. Used for the proxy's CA
/// download page, the update link, and any link a reader clicks in an Organizer note.
///
/// GHSA-8gjv-9rx3-7232: on Windows this ran `cmd /C start "" <url>`. cmd.exe parses
/// its own command line, so an `&` in the URL ended the `start` command and began a
/// second one. A note containing `https://a&calc.exe` opened the browser and ran the
/// calculator when the reader clicked it, which on a shared project file is remote
/// code execution against whoever opens it.
///
/// `&` is a legal URL character, it is what separates query parameters, so no amount
/// of validating the URL would have fixed that. The shell is what had to go. Every
/// platform now hands the URL to the system opener as one opaque argument with no
/// interpreter in between, and `check_openable_url` is a second line rather than the
/// fix.
#[tauri::command]
pub fn open_url(url: String) -> CmdResult<()> {
    check_openable_url(&url)?;
    hand_to_system_opener(&url)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStatus {
    /// Configured browser binary path (empty = not set).
    path: String,
    /// Whether that path (resolving a macOS .app to its executable) exists.
    exists: bool,
    /// Extra launch flags.
    flags: String,
    /// Whether an in-app download is supported on this OS/arch.
    can_download: bool,
}

fn browser_status_of(config: &Config) -> BrowserStatus {
    let path = config.browser_path.clone();
    let exists = !path.is_empty() && ngintip_core::browser::resolve_binary(&path).exists();
    BrowserStatus { path, exists, flags: config.browser_flags.clone(), can_download: ngintip_core::browser::cft_platform().is_some() }
}

#[tauri::command]
pub fn browser_status(state: State<AppState>) -> BrowserStatus {
    browser_status_of(&state.config.lock().unwrap())
}

/// Set (or clear) the browser binary path and launch flags.
#[tauri::command]
pub fn set_browser(state: State<AppState>, path: String, flags: String) -> CmdResult<BrowserStatus> {
    let mut config = state.config.lock().unwrap();
    let mut next = config.clone();
    next.browser_path = path.trim().to_string();
    next.browser_flags = flags.trim().to_string();
    config::save(&state.config_path, &next).map_err(|e| format!("Failed to save settings: {e:#}"))?;
    *config = next;
    Ok(browser_status_of(&config))
}

/// Look for an installed Chrome/Chromium/Edge/Brave; if found, save it.
#[tauri::command]
pub fn detect_browser(state: State<AppState>) -> CmdResult<BrowserStatus> {
    let found = ngintip_core::browser::detect();
    let mut config = state.config.lock().unwrap();
    if let Some(path) = found {
        let mut next = config.clone();
        next.browser_path = path;
        config::save(&state.config_path, &next).map_err(|e| format!("Failed to save settings: {e:#}"))?;
        *config = next;
    }
    Ok(browser_status_of(&config))
}

/// Download the latest Chrome for Testing into the app data dir and set it as the
/// browser. Emits `browser-download` progress events while it runs.
#[tauri::command]
pub async fn download_browser(app: tauri::AppHandle, state: State<'_, AppState>) -> CmdResult<BrowserStatus> {
    let dir = state
        .config_path
        .parent()
        .map(|p| p.join("browser"))
        .unwrap_or_else(|| std::env::temp_dir().join(format!("{}-browser", brand::ID)));
    state.ctx.log_info("browser", format!("downloading Chrome for Testing to {}", dir.display()));

    let app2 = app.clone();
    let last = std::sync::atomic::AtomicU64::new(u64::MAX);
    let path = ngintip_core::browser::download(&dir, |downloaded, total| {
        let pct = total.map(|t| if t > 0 { downloaded * 100 / t } else { 0 });
        let key = pct.unwrap_or(downloaded / (512 * 1024));
        if last.swap(key, std::sync::atomic::Ordering::Relaxed) != key {
            let _ = app2.emit("browser-download", serde_json::json!({ "downloaded": downloaded, "total": total, "pct": pct }));
        }
    })
    .await
    .map_err(|e| {
        let _ = app.emit("browser-download", serde_json::json!({ "error": e }));
        format!("Download failed: {e}")
    })?;

    let mut config = state.config.lock().unwrap();
    let mut next = config.clone();
    next.browser_path = path.clone();
    config::save(&state.config_path, &next).map_err(|e| format!("Failed to save settings: {e:#}"))?;
    *config = next;
    state.ctx.log_info("browser", format!("browser ready at {path}"));
    let _ = app.emit("browser-download", serde_json::json!({ "done": true, "path": path }));
    Ok(browser_status_of(&config))
}

/// Close any browser this app launched (used by "Close Project" and on app exit).
#[tauri::command]
pub fn close_launched_browsers(state: State<AppState>) {
    state.kill_browsers();
}

/// Whether a browser this app launched is still running (reaps exited ones). Lets the
/// UI show "Browser opened" while it's up and revert once it's closed.
#[tauri::command]
pub fn browser_running(state: State<AppState>) -> bool {
    if let Ok(mut list) = state.session.browsers.lock() {
        list.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        !list.is_empty()
    } else {
        false
    }
}

/// Where this project's PERSISTENT browser profiles live: `<project dir>/ngintip_browser/`
/// when the project has been saved, otherwise under the app data dir. The folder for one
/// profile is `<project name>_<profile>` (e.g. `myproject_default`, `myproject_work`), so
/// cookies/history are kept per project and per profile. Names are sanitised to safe dir
/// components.
fn browser_profile_dir(state: &AppState, name: &str) -> PathBuf {
    let doc = state.session.document.lock().unwrap().clone();
    let fallback = state.config_path.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let (base, stem) = match doc {
        Some(p) => (
            p.parent().map(|d| d.to_path_buf()).unwrap_or_else(|| fallback.clone()),
            p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "untitled".into()),
        ),
        None => (fallback, "untitled".to_string()),
    };
    base.join(format!("{}_browser", brand::ID))
        .join(format!("{}_{}", ngintip_core::extensions::sanitize_name(&stem), ngintip_core::extensions::sanitize_name(name)))
}

/// Launch the configured browser wired to `proxy`. `profile` picks a PERSISTENT per-project
/// profile (cookies/history saved next to the `.ngintip`); None = a throwaway profile.
#[tauri::command]
pub fn launch_browser(
    state: State<AppState>,
    proxy: String,
    url: Option<String>,
    cdp_port: Option<u16>,
    profile: Option<String>,
) -> CmdResult<()> {
    let (path, mut flags) = {
        let c = state.config.lock().unwrap();
        (c.browser_path.clone(), c.browser_flags.clone())
    };
    // CDP (Chrome DevTools Protocol): expose the debugging endpoint on 127.0.0.1 only.
    // Opt-in per project (see the Browser settings), so it's off unless asked.
    if let Some(port) = cdp_port {
        flags.push_str(&format!(" --remote-debugging-port={port} --remote-debugging-address=127.0.0.1"));
    }
    let profile_dir = profile.as_deref().map(|name| browser_profile_dir(&state, name));
    let child = ngintip_core::browser::launch(&path, &proxy, flags.trim(), url.as_deref(), profile_dir.as_deref())?;
    // Track it so it's closed when the app quits; drop handles for ones that already
    // exited so the list can't grow without bound.
    {
        let mut list = state.session.browsers.lock().unwrap();
        list.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        list.push(child);
    }
    state.ctx.log_info("browser", format!("launched {path} via {proxy}"));
    Ok(())
}

/// Throw away the current root CA and generate a fresh one. Returns the new CA.
/// Browsers must re-trust it.
#[tauri::command]
pub fn regenerate_ca(state: State<AppState>) -> CmdResult<CaInfo> {
    state.ctx.ca.regenerate().map_err(|e| format!("Failed to regenerate CA: {e:#}"))?;
    state.ctx.log_info("ca", "root CA regenerated; re-trust it on clients");
    Ok(ca_info(state))
}

#[tauri::command]
pub fn ca_info(state: State<AppState>) -> CaInfo {
    CaInfo {
        path: state.ctx.ca.path.display().to_string(),
        pem: state.ctx.ca.pem(),
    }
}

/// Repeater: send a hand-edited raw request to `target` (e.g. https://example.com).
/// With `tab`, the send is recorded in that tab's history (also when it fails
/// on the network; a request that doesn't parse isn't recorded).
#[tauri::command]
/// `bypass_ext` is the tab's raw mode: skip extensions entirely for this send, so the
/// request leaves exactly as typed and the response comes back exactly as it arrived.
pub async fn send_raw(
    state: State<'_, AppState>,
    target: String,
    raw: String,
    tab: Option<u64>,
    bypass_ext: Option<bool>,
) -> CmdResult<RepeaterResponse> {
    let auto_length = state.config.lock().unwrap().auto_content_length;
    let Some(tab) = tab else {
        return repeater_send(&state.ctx, &target, &raw, auto_length).await;
    };
    let ext = if bypass_ext.unwrap_or(false) { None } else { Some(ngintip_core::extensions::Surface::Repeater) };
    // Register a cancel channel for this tab; `cancel_send` fires it to abort a slow
    // send (dropping the send future cancels the in-flight upstream request).
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    state.sends.lock().unwrap().insert(tab, tx);
    let result = tokio::select! {
        r = send_and_record_ext(&state.ctx, tab, &target, &raw, auto_length, ext) => r,
        _ = rx => Err("Cancelled".to_string()),
    };
    state.sends.lock().unwrap().remove(&tab);
    result
}

/// Cancel the in-flight Repeater send for `tab` (if any). Returns whether one was
/// cancelled.
#[tauri::command]
pub fn cancel_send(state: State<AppState>, tab: u64) -> bool {
    if let Some(tx) = state.sends.lock().unwrap().remove(&tab) {
        let _ = tx.send(());
        true
    } else {
        false
    }
}

/// Toggle auto-adding / recomputing Content-Length on Repeater & Intruder sends.
#[tauri::command]
pub fn set_auto_content_length(state: State<AppState>, enabled: bool) -> CmdResult<()> {
    let mut config = state.config.lock().unwrap();
    config.auto_content_length = enabled;
    config::save(&state.config_path, &config).map_err(|e| e.to_string())
}

/// A tab's sends, oldest first (responses left out; see `repeater_entry`).
#[tauri::command]
pub fn repeater_history(state: State<AppState>, tab: u64) -> CmdResult<Vec<store::RepeaterEntry>> {
    state.ctx.store.repeater_history(tab).map_err(|e| e.to_string())
}

/// One history entry including its response.
#[tauri::command]
pub fn repeater_entry(state: State<AppState>, id: u64) -> CmdResult<Option<store::RepeaterEntry>> {
    state.ctx.store.repeater_entry(id).map_err(|e| e.to_string())
}

/// Store an attack's results with the project. Replaces the tab's previous run.
#[tauri::command]
pub async fn intruder_save_results(state: State<'_, AppState>, tab: u64, rows: Vec<store::IntruderRow>) -> CmdResult<()> {
    let ctx = state.ctx.clone();
    // Off the IPC thread: a large run is thousands of rows with their bodies.
    tauri::async_runtime::spawn_blocking(move || ctx.store.intruder_save(tab, &rows))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// An attack's rows without their request/response text, for the results table.
#[tauri::command]
pub fn intruder_results(state: State<AppState>, tab: u64) -> CmdResult<Vec<store::IntruderRow>> {
    state.ctx.store.intruder_results(tab).map_err(|e| e.to_string())
}

/// One row in full, fetched when the operator opens it.
#[tauri::command]
pub fn intruder_result(state: State<AppState>, tab: u64, n: u64) -> CmdResult<Option<store::IntruderRow>> {
    state.ctx.store.intruder_result(tab, n).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn clear_intruder_results(state: State<AppState>, tab: u64) -> CmdResult<()> {
    state.ctx.store.clear_intruder_results(tab).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn clear_repeater_history(state: State<AppState>, tab: u64) -> CmdResult<()> {
    state.ctx.store.clear_repeater_history(tab).map_err(|e| e.to_string())
}

/// One Intruder attack request: no Repeater history, but intruder-scope extensions
/// apply (so an encrypt/transform extension affects every attack request). The sent
/// (transformed) request comes back as `request_final` and the arrived response as
/// `response_original`, so a saved result can keep Wire / Original / Extension views.
#[tauri::command]
/// `bypass_ext` is the tab's raw mode: skip extensions entirely for this attack, which
/// also removes the per-request Python round trip from a bulk run.
pub async fn intruder_send(
    state: State<'_, AppState>,
    target: String,
    raw: String,
    bypass_ext: Option<bool>,
) -> CmdResult<RepeaterResponse> {
    let auto_length = state.config.lock().unwrap().auto_content_length;
    let ext = if bypass_ext.unwrap_or(false) { None } else { Some(ngintip_core::extensions::Surface::Intruder) };
    send_with_fallback(&state.ctx, &target, &raw, auto_length, ext).await
}

// --- Project -----------------------------------------------------------------
//
// Five commands, and between them not one line of project logic: opening, saving and
// swapping a project is `ngintip_core::Session`, because a terminal does all of it too.
// What is left here is translating the window's request and handing back what the window
// shows.

/// Start a fresh, empty project (no document until the user saves).
#[tauri::command]
pub fn blank_project(state: State<AppState>) -> CmdResult<ProjectInfo> {
    state.session.blank(ExtensionPolicy::Hold)
}

/// Open a project file (compressed `.ngintip` or a legacy plain SQLite one).
///
/// `async` on purpose: a non-async command compiles to `ExecutionContext::Blocking` and
/// runs on the thread that dispatches IPC, which on macOS is the main thread, so
/// expanding a 1.6 GB project there froze the whole window. The engine does the file work
/// on the blocking pool; this signature is what lets it.
#[tauri::command]
pub async fn open_project(state: State<'_, AppState>, path: String) -> CmdResult<ProjectInfo> {
    // `Hold`, not `Allow`: whatever Python this project carries waits for the consent
    // prompt. This is the one that matters most, because the project being opened is
    // the one most likely to have come from somebody else.
    state.session.open_project(&path, ExtensionPolicy::Hold).await
}

/// Save (compress) the current project to a chosen `.ngintip` path.
#[tauri::command]
pub async fn save_project_as(state: State<'_, AppState>, path: String) -> CmdResult<SaveResult> {
    state.session.save_as(Path::new(&path)).await
}

/// Save (compress) the current project to its existing document path.
#[tauri::command]
pub async fn save_project(state: State<'_, AppState>, force: Option<bool>) -> CmdResult<SaveResult> {
    state.session.save(force.unwrap_or(false)).await
}

/// Folder offered for a new project when none was used before: `~/Documents/Ngintip`
/// (home if there is no Documents). Created on the first save, not here.
///
/// Stays in the window layer: it is a suggestion for a file dialog, and Tauri's path
/// resolver is the thing that knows where Documents is on each platform. A terminal is
/// given a path, so it needs no default to offer.
#[tauri::command]
pub fn default_project_dir(app: tauri::AppHandle) -> CmdResult<String> {
    let base = app.path().document_dir().or_else(|_| app.path().home_dir()).map_err(|e| e.to_string())?;
    Ok(base.join(brand::NAME).display().to_string())
}
