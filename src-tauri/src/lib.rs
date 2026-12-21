// The MCP tool catalogue is one `json!` literal per tool inside one array, and that
// macro expands recursively; the default limit of 128 is reached once the catalogue
// passes about thirty tools. Compile-time only, no runtime effect.
#![recursion_limit = "256"]

mod commands;

use std::sync::{Arc, Mutex};

use tauri::{Emitter, Manager};

use ngintip_core::{brand, browser, config, crash, proxy, session, upstream, usage, ExtensionPolicy, Session};

pub struct AppState {
    /// The open project: working copy, document path, launched browsers. Shared with
    /// the CLI, which is why the project swap is not reimplemented here.
    pub session: Arc<Session>,
    /// The same `Arc` as [`Session::ctx`], not a second context: two names for one
    /// object, kept as a field because the command layer reaches for it on nearly every
    /// call and `state.session.ctx` on each of them reads worse than it informs.
    pub ctx: Arc<proxy::Ctx>,
    /// Running listeners (several can be up at once), each independently stoppable.
    pub server: Mutex<Vec<commands::Running>>,
    /// App-wide settings and the file they're saved to.
    pub config: Mutex<config::Config>,
    pub config_path: std::path::PathBuf,
    /// Running MCP server (lets an LLM drive Ngintip), if enabled.
    pub mcp: Mutex<Option<commands::McpRunning>>,
    /// Process/system resource stats for the Usage panel.
    pub usage: Mutex<usage::Usage>,
    /// In-flight Repeater sends, by tab id, so a slow send can be cancelled. Sending
    /// on the channel (or dropping it) cancels the awaiting send in `send_raw`.
    pub sends: Mutex<std::collections::HashMap<u64, tokio::sync::oneshot::Sender<()>>>,
}

impl AppState {
    /// Kill every browser this app launched (called on window close / app exit).
    /// The browsers belong to the open project, so the session owns them.
    pub fn kill_browsers(&self) {
        self.session.kill_browsers();
    }
}

/// Proxy events go straight to the webview.
///
/// A newtype because the trait belongs to the engine and `AppHandle` belongs to Tauri:
/// implementing one for the other across two foreign crates is what the orphan rule
/// forbids. The CLI has its own implementation of the same trait.
struct WindowEvents(tauri::AppHandle);

impl proxy::Events for WindowEvents {
    fn emit_json(&self, event: &str, payload: serde_json::Value) {
        let _ = self.0.emit(event, payload);
    }
}

/// Native application menu (top bar on macOS). File items emit a `menu` event
/// that the webview turns into the matching action.
fn build_menu(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};

    let h = app.handle().clone();
    let sep = || PredefinedMenuItem::separator(&h);

    let app_menu = SubmenuBuilder::new(&h, brand::NAME)
        .item(&PredefinedMenuItem::about(&h, Some(&format!("About {}", brand::NAME)), None)?)
        .item(&sep()?)
        .item(&PredefinedMenuItem::services(&h, None)?)
        .item(&sep()?)
        .item(&PredefinedMenuItem::hide(&h, None)?)
        .item(&PredefinedMenuItem::hide_others(&h, None)?)
        .item(&sep()?)
        .item(&PredefinedMenuItem::quit(&h, None)?)
        .build()?;

    // No "Close Window" item on purpose: its Cmd+W accelerator made an accidental
    // keypress quit the whole app (one window) and lose the session. The window still
    // closes from its red traffic-light button, and Cmd+Q still quits. "Close Project"
    // (Shift+Cmd+W, in the Project menu) is the deliberate way to drop the open project.
    let file_menu = SubmenuBuilder::new(&h, "File")
        .item(&MenuItemBuilder::with_id("new", "New Project\u{2026}").accelerator("CmdOrCtrl+N").build(&h)?)
        .item(&MenuItemBuilder::with_id("open", "Open Project\u{2026}").accelerator("CmdOrCtrl+O").build(&h)?)
        .item(&sep()?)
        .item(&MenuItemBuilder::with_id("export_har", "Export HAR\u{2026}").build(&h)?)
        .item(&MenuItemBuilder::with_id("export_burp", "Export Burp XML\u{2026}").build(&h)?)
        .build()?;

    // Project: save the whole project. `.ngintip` files are compressed on save.
    let project_menu = SubmenuBuilder::new(&h, "Project")
        .item(&MenuItemBuilder::with_id("save", "Save Project").accelerator("CmdOrCtrl+S").build(&h)?)
        .item(&MenuItemBuilder::with_id("save_as", "Save Project As\u{2026}").accelerator("Shift+CmdOrCtrl+S").build(&h)?)
        .item(&sep()?)
        .item(&MenuItemBuilder::with_id("close_project", "Close Project").accelerator("Shift+CmdOrCtrl+W").build(&h)?)
        .build()?;

    // So Cmd+C/V and friends work in the webview on macOS.
    let edit_menu = SubmenuBuilder::new(&h, "Edit")
        .item(&PredefinedMenuItem::undo(&h, None)?)
        .item(&PredefinedMenuItem::redo(&h, None)?)
        .item(&sep()?)
        .item(&PredefinedMenuItem::cut(&h, None)?)
        .item(&PredefinedMenuItem::copy(&h, None)?)
        .item(&PredefinedMenuItem::paste(&h, None)?)
        .item(&PredefinedMenuItem::select_all(&h, None)?)
        .build()?;

    let menu = MenuBuilder::new(&h).item(&app_menu).item(&file_menu).item(&project_menu).item(&edit_menu).build()?;
    app.set_menu(menu)?;
    Ok(())
}

/// Read the saved worker-thread override from config.json BEFORE the async runtime is
/// built (Tauri only exposes the data dir later, inside setup), which is why this asks
/// the engine for the directory instead of Tauri. Returns None (= auto, one worker per
/// CPU core) when unset, zero, or unreadable.
fn configured_worker_threads() -> Option<usize> {
    let path = session::default_data_dir()?.join("config.json");
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let n = json.get("threads").and_then(|v| v.as_u64()).unwrap_or(0);
    (n > 0).then_some(n as usize)
}

pub fn run() {
    // One process-wide crypto provider for every rustls config, from the engine so both
    // front ends install the same one.
    ngintip_core::install_crypto_provider();

    // Worker-thread count for the proxy/MCP runtime. Default (unset / 0) = Tauri's default
    // of one worker per CPU core; a value saved in config.json overrides it (read here
    // because the runtime is fixed at process start, so changes need a relaunch). Blocking
    // work (project Save, etc.) uses tokio's separate on-demand blocking pool, unaffected.
    if let Some(n) = configured_worker_threads() {
        if let Ok(rt) = tokio::runtime::Builder::new_multi_thread().worker_threads(n).enable_all().build() {
            tauri::async_runtime::set(rt.handle().clone());
            std::mem::forget(rt); // Tauri keeps only the handle; the runtime must outlive the process.
        }
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        // Closing the window (its X) should also close any browser this app launched.
        // On macOS a window close does not emit RunEvent::Exit (the app can stay
        // alive), so the browser must be killed here, not only on full app exit.
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed) {
                eprintln!("[browser] window {event:?} -> closing launched browsers");
                if let Some(state) = window.app_handle().try_state::<AppState>() {
                    state.kill_browsers();
                }
            }
        })
        .setup(|app| {
            // Clean up browsers orphaned by PAST instances that are no longer running,
            // without touching browsers of other live Ngintip instances (multi-instance).
            browser::cleanup_orphan_browsers();

            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;

            // Write a crash dump for any panic on any thread.
            crash::install(&data_dir);

            // CA, working copy, proxy context, scope and rules: all of it is the engine's
            // job, and the window's job is to hand it somewhere to send events.
            let session = Session::open(&data_dir, Box::new(WindowEvents(app.handle().clone())), session::Startup::Resume)?;
            let ctx = session.ctx.clone();

            let config_path = data_dir.join("config.json");
            let mut config = config::load(&config_path);
            ctx.set_auth(config.auth.credentials());
            ctx.set_invisible(config.invisible);
            match upstream::UpstreamProxy::parse(&config.upstream) {
                Ok(proxy) => ctx.set_upstream(proxy)?,
                Err(e) => eprintln!("[config] upstream proxy ignored: {e:#}"),
            }
            ctx.set_host_overrides(&config.host_overrides);

            // Extensions are fully per-project: the script list, master on/off,
            // interpreter, custom venv and debug console all live in the project. Migrate
            // any old global config (extensions, interpreter, venv) into the open project
            // once, then load that project's set.
            //
            // `Hold` is not a default picked for safety theatre: an extension is Python
            // the project file carried in, so nothing starts until the consent prompt in
            // the window is answered. The CLI holds too, and has to be told otherwise.
            session::migrate_config_extensions(&ctx, &config_path, &mut config);
            session.adopt_extensions(ExtensionPolicy::Hold);

            app.manage(AppState {
                session,
                ctx,
                server: Mutex::new(Vec::new()),
                config: Mutex::new(config),
                config_path,
                mcp: Mutex::new(None),
                usage: Mutex::new(usage::Usage::new()),
                sends: Mutex::new(std::collections::HashMap::new()),
            });

            // The MCP server is NOT started here: it is opt-in per project, so the UI
            // starts it once the open project turns out to have it enabled (a new
            // project never does). See #syncMcp in src/lib/store.svelte.js.

            build_menu(app)?;
            app.on_menu_event(|app, event| {
                let id = event.id().0.as_str();
                if matches!(id, "new" | "open" | "save" | "save_as" | "close_project" | "export_har" | "export_burp") {
                    // The action (dialogs, commands) runs in the webview.
                    let _ = app.emit("menu", id);
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_listeners,
            commands::start_listeners,
            commands::sync_listeners,
            commands::stop_listeners,
            commands::add_listener,
            commands::remove_listener,
            commands::set_listener_enabled,
            commands::update_listener,
            commands::set_host_overrides,
            commands::organizer_state,
            commands::organizer_op,
            commands::list_flows,
            commands::get_flow,
            commands::flow_image,
            commands::flow_hex,
            commands::ws_messages,
            commands::flow_body,
            commands::flow_message,
            commands::clear_flows,
            commands::set_flow_meta,
            commands::set_flow_colors,
            commands::delete_flows,
            commands::reset_flow_ids,
            commands::search_flows,
            commands::get_setting,
            commands::set_setting,
            commands::get_scope,
            commands::set_scope,
            commands::get_rules,
            commands::test_rules,
            commands::set_rules,
            commands::list_interfaces,
            commands::ca_info,
            commands::regenerate_ca,
            commands::export_ca,
            commands::open_url,
            commands::logs,
            commands::clear_logs,
            commands::delete_logs,
            commands::app_log,
            commands::get_config,
            commands::set_auth,
            commands::set_invisible,
            commands::set_give_up_after,
            commands::render_result,
            commands::ws_repeater_open,
            commands::ws_repeater_send,
            commands::ws_repeater_close,
            commands::ws_repeater_open_list,
            commands::set_threads,
            commands::set_mcp,
            commands::mcp_status,
            commands::browser_status,
            commands::set_browser,
            commands::detect_browser,
            commands::download_browser,
            commands::launch_browser,
            commands::close_launched_browsers,
            commands::browser_running,
            commands::cancel_send,
            commands::set_auto_content_length,
            commands::set_upstream,
            commands::send_raw,
            commands::intruder_send,
            commands::repeater_history,
            commands::repeater_entry,
            commands::clear_repeater_history,
            commands::intruder_save_results,
            commands::intruder_results,
            commands::intruder_result,
            commands::clear_intruder_results,
            commands::project_info,
            commands::open_project,
            commands::blank_project,
            commands::export_har,
            commands::export_burp,
            commands::save_binary,
            commands::copy_image,
            commands::save_project_as,
            commands::default_project_dir,
            commands::path_exists,
            commands::save_project,
            commands::intercept_status,
            commands::set_intercept,
            commands::set_intercept_responses,
            commands::intercept_forward,
            commands::intercept_drop,
            commands::set_intercept_filter,
            commands::ws_intercept_status,
            commands::set_ws_intercept,
            commands::ws_intercept_forward,
            commands::ws_intercept_drop,
            commands::usage_stats,
            commands::crash_info,
            commands::extensions_status,
            commands::detect_python,
            commands::set_python_path,
            commands::set_extensions,
            commands::set_extensions_enabled,
            commands::approve_extensions,
            commands::decline_extensions,
            commands::setup_extension_venv,
            commands::set_extension_venv_path,
            commands::install_extension_package,
            commands::extension_packages,
            commands::extension_template,
            commands::extension_logs,
            commands::clear_extension_logs,
            commands::test_extension,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|handle, event| {
            // Close any browser this app launched on window close or app quit, so it
            // never lingers. Window events are handled here too (not only in
            // on_window_event) as belt-and-suspenders across platforms.
            let close = match &event {
                tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit => true,
                tauri::RunEvent::WindowEvent { event, .. } => {
                    matches!(event, tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed)
                }
                _ => false,
            };
            if close {
                if let Some(state) = handle.try_state::<AppState>() {
                    state.kill_browsers();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    /// The app and the engine must be the same version.
    ///
    /// `src-tauri` keeps a literal version because Tauri reads it to name the bundles,
    /// while the engine inherits the workspace's. Nothing in cargo makes them agree, and
    /// the engine is what stamps HAR exports, Burp XML, the browser user agent and crash
    /// reports, so an app at 0.6.0 over an engine at 0.5.0 would export files claiming a
    /// version that was never released.
    #[test]
    fn the_app_and_the_engine_are_the_same_version() {
        assert_eq!(
            env!("CARGO_PKG_VERSION"),
            ngintip_core::VERSION,
            "src-tauri/Cargo.toml and [workspace.package] in the root Cargo.toml disagree",
        );
    }

    /// Tauri's npm packages and its Rust crates must be on the same major/minor, and the
    /// bundler refuses to start when they are not.
    ///
    /// This is here because the workspace split cost a release build. Moving the engine
    /// out deleted `src-tauri/Cargo.lock`, the fresh resolve picked up `tauri` 2.13.1
    /// where 0.5.0 had shipped 2.11.6, `package-lock.json` still pinned
    /// `@tauri-apps/api` at 2.11.1, and all three bundle jobs died on the version check.
    /// Nothing else sees it: `cargo test`, `cargo build` and `npm test` are all perfectly
    /// happy with a mismatch, so the first thing that notices is a tag, and by then it
    /// has already cost half an hour of CI and produced no draft.
    ///
    /// Major/minor rather than exact, because that is the rule Tauri actually enforces
    /// and because an exact match would block a patch release on either side.
    #[test]
    fn the_tauri_crates_and_their_npm_packages_are_on_the_same_minor() {
        // Read rather than pinned in a manifest: `=2.11.6` would also refuse 2.11.7.
        let lock = include_str!("../../Cargo.lock");
        let node = include_str!("../../package-lock.json");

        // Cargo.lock holds `name = "x"` followed by `version = "y"`; good enough without
        // pulling a TOML parser into the app's dev-dependencies for one test.
        let crate_version = |want: &str| -> String {
            let mut found = false;
            for line in lock.lines() {
                if let Some(rest) = line.strip_prefix("name = \"") {
                    found = rest.trim_end_matches('"') == want;
                } else if found {
                    if let Some(rest) = line.strip_prefix("version = \"") {
                        return rest.trim_end_matches('"').to_string();
                    }
                }
            }
            panic!("{want} is not in Cargo.lock");
        };
        let npm_version = |want: &str| -> String {
            let v: serde_json::Value = serde_json::from_str(node).expect("package-lock.json is not JSON");
            v["packages"][format!("node_modules/{want}")]["version"]
                .as_str()
                .unwrap_or_else(|| panic!("{want} is not in package-lock.json"))
                .to_string()
        };
        let minor = |v: &str| v.split('.').take(2).collect::<Vec<_>>().join(".");

        for (krate, package) in [("tauri", "@tauri-apps/api"), ("tauri-plugin-dialog", "@tauri-apps/plugin-dialog")] {
            let (rust, js) = (crate_version(krate), npm_version(package));
            assert_eq!(
                minor(&rust),
                minor(&js),
                "{krate} is {rust} and {package} is {js}. `npm run tauri build` refuses this. \
                 Either bring the npm side up (`npm i {package}@^{}`) or hold the crate down \
                 (`cargo update -p {krate} --precise <version>`), and remember the rest of the \
                 tauri family moves with it: pinning one at a time, in dependency order, is how \
                 it actually goes.",
                minor(&rust),
            );
        }
    }
}
