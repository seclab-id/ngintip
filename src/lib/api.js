// Thin wrappers over the Rust commands in src-tauri/src/commands.rs.
import { invoke } from '@tauri-apps/api/core';

// Proxy listeners: several can run at once. Each status is { id, host, port, enabled, running }.
export const listListeners = () => invoke('list_listeners');
export const startListeners = () => invoke('start_listeners');
// Make the running listeners match the open project's saved set (listeners are per project).
export const syncListeners = () => invoke('sync_listeners');
export const stopListeners = () => invoke('stop_listeners');
export const addListener = (host, port) => invoke('add_listener', { host, port });
export const removeListener = (id) => invoke('remove_listener', { id });
export const setListenerEnabled = (id, enabled) => invoke('set_listener_enabled', { id, enabled });
export const updateListener = (id, host, port) => invoke('update_listener', { id, host, port });
// Hostname -> IP overrides for direct connections (app-scoped hosts file).
export const setHostOverrides = (overrides) => invoke('set_host_overrides', { overrides });
// Organizer: the backend owns it, so UI and MCP edits can't overwrite each other.
// `action` is one edit, e.g. { op: 'save', collection, item } (see organizer.rs Op).
export const organizerState = () => invoke('organizer_state');
export const organizerOp = (action) => invoke('organizer_op', { action });
export const listFlows = () => invoke('list_flows');
export const getLogs = () => invoke('logs');
export const clearLogs = () => invoke('clear_logs');
export const deleteLogs = (ids) => invoke('delete_logs', { ids });
// Record a UI-side event in the same Logs view as the proxy's own lines.
export const appLog = (level, source, message) => invoke('app_log', { level, source, message });
export const getFlow = (id) => invoke('get_flow', { id });
export const flowImage = (id) => invoke('flow_image', { id });
export const flowHex = (id, side) => invoke('flow_hex', { id, side });
export const wsMessages = (flowId) => invoke('ws_messages', { flowId });
// Repeater sockets: open one, push frames into it, close it. Frames arrive on the same
// 'ws' event the proxy uses, because a Repeater socket is recorded as an ordinary flow.
export const wsRepeaterOpen = (url) => invoke('ws_repeater_open', { url });
export const wsRepeaterSend = (connId, kind, text = null, base64 = null) => invoke('ws_repeater_send', { connId, kind, text, base64 });
export const wsRepeaterClose = (connId, code = 1000, reason = '') => invoke('ws_repeater_close', { connId, code, reason });
export const wsRepeaterOpenList = () => invoke('ws_repeater_open_list');
// The message as the viewer shows it with "Show all" (truncation notes included).
export const flowBody = (id, side) => invoke('flow_body', { id, side });
// The message as bytes to act on: uncapped and with no truncation notes, for replay,
// export and saved records. See the two commands' doc comments for why both exist.
export const flowMessage = (id, side) => invoke('flow_message', { id, side });
export const clearFlows = () => invoke('clear_flows');
export const caInfo = () => invoke('ca_info');
export const regenerateCa = () => invoke('regenerate_ca');
export const exportCa = (path) => invoke('export_ca', { path });
export const openUrl = (url) => invoke('open_url', { url });
// With `tab`, the send is recorded in that tab's history (see repeaterHistory).
// `bypassExt` is the tab's raw mode: skip extensions entirely for this send.
export const sendRaw = (target, raw, tab = null, bypassExt = false) => invoke('send_raw', { target, raw, tab, bypassExt });
// One Intruder attack request: no Repeater history, but intruder-scope extensions apply
// (request_final / response_original come back so Wire/Original views survive a save).
export const intruderSend = (target, raw, bypassExt = false) => invoke('intruder_send', { target, raw, bypassExt });
export const cancelSend = (tab) => invoke('cancel_send', { tab });
export const repeaterHistory = (tab) => invoke('repeater_history', { tab });
export const repeaterEntry = (id) => invoke('repeater_entry', { id });
export const clearRepeaterHistory = (tab) => invoke('clear_repeater_history', { tab });
export const projectInfo = () => invoke('project_info');
export const openProject = (path) => invoke('open_project', { path });
export const blankProject = () => invoke('blank_project');
export const exportHar = (path) => invoke('export_har', { path });
export const exportBurp = (path) => invoke('export_burp', { path });
export const saveBinary = (path, data) => invoke('save_binary', { path, data });
export const copyImage = (width, height, data) => invoke('copy_image', { width, height, data });
// The window's answer to MCP's `history_image`: the PNG it drew, or why it could not.
// See src/lib/flowimage.js and src-tauri/src/render.rs.
export const renderResult = (reqId, data, error) => invoke('render_result', { reqId, data, error });
// Intruder results, kept with the project. The list omits request/response text; one
// row is fetched in full when it is opened (same split as repeater history).
export const intruderSaveResults = (tab, rows) => invoke('intruder_save_results', { tab, rows });
export const intruderResults = (tab) => invoke('intruder_results', { tab });
export const intruderResult = (tab, n) => invoke('intruder_result', { tab, n });
export const clearIntruderResults = (tab) => invoke('clear_intruder_results', { tab });

export const saveProjectAs = (path) => invoke('save_project_as', { path });
// `force` overwrites a document that changed on disk since this window last wrote or
// opened it; without it the backend refuses (see STALE_DOC in store.svelte.js).
export const saveProject = (force = false) => invoke('save_project', { force });
export const defaultProjectDir = () => invoke('default_project_dir');
export const pathExists = (path) => invoke('path_exists', { path });
export const interceptStatus = () => invoke('intercept_status');
export const setIntercept = (enabled) => invoke('set_intercept', { enabled });
export const interceptForward = (key, raw = null, holdResponse = false) =>
  invoke('intercept_forward', { key, raw, holdResponse });
export const interceptDrop = (key) => invoke('intercept_drop', { key });
export const setInterceptResponses = (enabled) => invoke('set_intercept_responses', { enabled });
export const setInterceptFilter = (rules) => invoke('set_intercept_filter', { rules });
export const wsInterceptStatus = () => invoke('ws_intercept_status');
export const setWsIntercept = (enabled) => invoke('set_ws_intercept', { enabled });
export const wsInterceptForward = (key, text = null) => invoke('ws_intercept_forward', { key, text });
export const wsInterceptDrop = (key) => invoke('ws_intercept_drop', { key });
export const setFlowMeta = (id, note, color) => invoke('set_flow_meta', { id, note, color });
export const setFlowColors = (ids, color) => invoke('set_flow_colors', { ids, color });
export const listInterfaces = () => invoke('list_interfaces');
export const deleteFlows = (ids) => invoke('delete_flows', { ids });
export const resetFlowIds = () => invoke('reset_flow_ids');
export const getScope = () => invoke('get_scope');
export const setScope = (patterns) => invoke('set_scope', { patterns });
export const searchFlows = (query) => invoke('search_flows', { query });
export const getConfig = () => invoke('get_config');
export const setAuth = (auth) => invoke('set_auth', { auth });
export const setUpstream = (url) => invoke('set_upstream', { url });
export const setMcp = (enabled, port, docsPath) => invoke('set_mcp', { enabled, port, docsPath });
export const mcpStatus = () => invoke('mcp_status');

export const browserStatus = () => invoke('browser_status');
export const setBrowser = (path, flags) => invoke('set_browser', { path, flags });
export const detectBrowser = () => invoke('detect_browser');
export const downloadBrowser = () => invoke('download_browser');
export const launchBrowser = (proxy, url, cdpPort = null, profile = null) => invoke('launch_browser', { proxy, url, cdpPort, profile });
export const closeLaunchedBrowsers = () => invoke('close_launched_browsers');
export const browserRunning = () => invoke('browser_running');
export const setInvisible = (enabled) => invoke('set_invisible', { enabled });
export const setGiveUpAfter = (seconds) => invoke('set_give_up_after', { seconds });
export const setThreads = (threads) => invoke('set_threads', { threads });
export const setAutoContentLength = (enabled) => invoke('set_auto_content_length', { enabled });
export const getSetting = (key) => invoke('get_setting', { key });
export const setSetting = (key, value) => invoke('set_setting', { key, value });
export const getRules = () => invoke('get_rules');
export const setRules = (rules) => invoke('set_rules', { rules });
export const testRules = (rules, sample, response) => invoke('test_rules', { rules, sample, response });
export const usageStats = () => invoke('usage_stats');
export const crashInfo = () => invoke('crash_info');
export const extensionsStatus = () => invoke('extensions_status');
export const detectPython = () => invoke('detect_python');
export const setPythonPath = (path) => invoke('set_python_path', { path });
export const setExtensions = (extensions) => invoke('set_extensions', { extensions });
export const setExtensionsEnabled = (enabled) => invoke('set_extensions_enabled', { enabled });
// A project's extensions are loaded but held; these answer the consent prompt.
export const approveExtensions = () => invoke('approve_extensions');
export const declineExtensions = () => invoke('decline_extensions');
export const setupExtensionVenv = () => invoke('setup_extension_venv');
export const setExtensionVenvPath = (path) => invoke('set_extension_venv_path', { path });
export const installExtensionPackage = (packages) => invoke('install_extension_package', { packages });
export const extensionPackages = () => invoke('extension_packages');
export const extensionTemplate = () => invoke('extension_template');
export const testExtension = (id, phase, raw) => invoke('test_extension', { id, phase, raw });
export const extensionLogs = () => invoke('extension_logs');
export const clearExtensionLogs = () => invoke('clear_extension_logs');
